//! Repairs raw speech-recognition output into written text.
//!
//! Punctuation, capitalization, filler removal, spoken numbers and dates
//! rendered in written form, and self-corrections resolved to whatever the
//! speaker landed on. Text in, text out: this stage never sees audio.
//!
//! The model is "S1-mini" by "Superwhisper", 596M parameters, Apache 2.0
//! plus a clause requiring it to keep that name and capitalization wherever
//! it is used. llama.cpp reports 751632384 because the tied embedding is
//! stored materialized and counted twice.
//!
//! # The model card describes intent, not measured behaviour
//!
//! Every behavioural claim in it that has been tested here has failed to
//! reproduce: omitting the empty think block returns a `<think>` fragment
//! rather than nothing, `formal` is not `semi-formal` plus expanded
//! contractions, and the card's own three-item `lists` example comes back
//! as prose. The input FORMAT it documents is exact and worth following to
//! the byte; its statements about what the model will do are not. Run the
//! claim before building on it.

mod lookup;
mod prompt;

pub use prompt::{Context, Structure, Styling};

/// The architectures this stage's generator can run: llama.cpp's causal text
/// models.
///
/// **A guard, not a preference.** An encoder or encoder-decoder gguf loads
/// and then aborts the process mid-decode (`ggml_abort` on a cross-attention
/// input a causal decode never sets), and an abort cannot be caught, so the
/// check is by name and it happens before the load. The cleanup feed reads
/// this same list to decide what it offers, so a candidate and the file the
/// load accepts cannot disagree.
pub const CAUSAL_ARCHS: [&str; 9] =
    ["qwen2", "qwen3", "llama", "gemma", "gemma2", "gemma3", "mistral", "phi2", "phi3"];

use std::io::{Read as _, Seek as _};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use llama_cpp_2::context::params::LlamaContextParams;
use llama_cpp_2::llama_backend::LlamaBackend;
use llama_cpp_2::llama_batch::LlamaBatch;
use llama_cpp_2::model::LlamaModel;
use llama_cpp_2::model::params::LlamaModelParams;
use llama_cpp_2::{LogOptions, send_logs_to_tracing};

/// Everything the normalizer can fail with.
#[derive(Debug, thiserror::Error)]
pub enum NormalizeError {
    /// llama.cpp's global backend refused to start. It is a process
    /// singleton, so the usual cause is another library in the same
    /// process having initialized it first.
    #[error("llama backend could not start: {0}")]
    Backend(String),

    /// The weights could not be opened. [`crate::prepare`] checks size and
    /// hash before anything reaches here, so a failure at this point is
    /// usually a path that names no file.
    #[error("could not load {}: {source}", path.display())]
    Load {
        path: PathBuf,
        #[source]
        source: llama_cpp_2::LlamaModelLoadError,
    },

    /// The file is not a model this stage runs, refused BEFORE the load.
    ///
    /// **The check has to happen here, because the alternative is a process
    /// abort.** llama.cpp loads an encoder-decoder gguf without complaint and
    /// then asserts inside the first decode on the cross-attention input a
    /// causal decode never sets - `llm_graph_input_attn_cross::set_input`,
    /// measured on a t5 build - and a ggml assert aborts rather than
    /// returning, so nothing can catch it after the load. The architecture is
    /// read out of the file's own header first, and a file that declares none
    /// is refused on the same grounds: an undeclared arch is a promise nobody
    /// can make.
    #[error(
        "{} is {arch}, and the normalizer runs {} only",
        path.display(),
        CAUSAL_ARCHS.join(", ")
    )]
    NotCausal { path: PathBuf, arch: String },

    /// A context could not be created for the loaded weights.
    #[error("could not create an inference context: {0}")]
    Context(#[from] llama_cpp_2::LlamaContextLoadError),

    /// The batch would not hold the tokens offered to it.
    #[error("could not fill the decode batch: {0}")]
    Batch(#[from] llama_cpp_2::llama_batch::BatchAddError),

    /// llama.cpp rejected a decode step.
    #[error("decode failed: {0}")]
    Decode(#[from] llama_cpp_2::DecodeError),

    /// Rejected draft tokens could not be dropped from the KV cache.
    /// Continuing would attend over tokens that were never emitted.
    #[error("could not roll back the kv cache: {0}")]
    KvCache(#[from] llama_cpp_2::context::kv_cache::KvCacheConversionError),
}

/// llama.cpp's backend is global to the process and may be initialized
/// exactly once.
///
/// Log routing must precede the backend starting, or ggml's Metal
/// device-init block has already reached stderr. Ordering here is documented
/// rather than enforced: swapping the two lines below still compiles.
///
/// `LlamaBackend::void_logs` is not an alternative. It binds llama's sink
/// only, leaving ggml's untouched.
fn backend() -> Result<&'static LlamaBackend, NormalizeError> {
    static BACKEND: OnceLock<Result<LlamaBackend, String>> = OnceLock::new();

    BACKEND
        .get_or_init(|| {
            send_logs_to_tracing(LogOptions::default());
            LlamaBackend::init().map_err(|e| e.to_string())
        })
        .as_ref()
        .map_err(|e| NormalizeError::Backend(e.clone()))
}

/// Offload everything; llama.cpp clamps this to the layers that exist and
/// silently does nothing without an accelerated backend compiled in.
const GPU_LAYERS: u32 = 999;

/// Per-call settings. [`Default`] is what ships, so a caller that does not
/// care constructs it without naming an axis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NormalizeOptions {
    /// The register to rewrite into.
    pub styling: prompt::Styling,
    /// Whether the model may return a bulleted list.
    pub structure: prompt::Structure,
    /// Destination conventions. `Email` returns multi-line text.
    pub context: prompt::Context,
    /// Draft length for speculative decoding. Decoder tuning rather than a
    /// user-facing choice, and `0` turns speculation off. The optimum is a
    /// property of the text: speculation drafts from the input, so it pays
    /// most when the output barely changes.
    pub k: usize,
    /// Match width for finding a draft. `0` turns speculation off.
    pub ngram: usize,
}

impl Default for NormalizeOptions {
    fn default() -> Self {
        Self {
            styling: prompt::Styling::default(),
            structure: prompt::Structure::default(),
            context: prompt::Context::default(),
            k: lookup::K,
            ngram: lookup::NGRAM,
        }
    }
}

/// Target size of one normalization chunk, in transcript tokens.
///
/// Measured against the recorded 8:07 take (2026-12-08, take-1796748573749,
/// a 1,554-token join): prefixes of 1,200, 1,250, 1,300, 1,350 and 1,400
/// tokens normalized cleanly; the first repetition signature appeared at
/// 1,450 tokens (budget hit, 8,802 bytes out of 6,147 in, sentences repeated
/// up to ten times) and the whole join hit the budget at 1,554. The onset is
/// content-dependent rather than a clean threshold (a 1,500-token prefix
/// happened to normalize clean), so 400 keeps a 3.6x margin under the
/// earliest failure rather than sitting near it.
/// The default ceiling, also the documented `[dictate] chunk_tokens`
/// default in the book and the settings catalogue.
pub const CHUNK_TOKENS: usize = 400;

/// Why one chunk's normalization was rejected in favour of its raw text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FallbackReason {
    /// Generation stopped at its token budget, so the output is cut.
    Budget,
    /// The output loops: a sentence, or a 100-character span, three or
    /// more times; or output longer than three times the chunk.
    Repetition,
    /// The output holds less than half the chunk's bytes.
    ///
    /// A deliberate floor, not a measured threshold. It catches gross
    /// loss - a chunk collapsing to a fraction of itself - and sits well
    /// below legitimate shrinkage: filler removal, false starts, spoken
    /// numbers written as digits and lists condensed can all shorten the
    /// text, and a chunk near half the size is not proved lossy. Measured
    /// 2026-12-08: the single pass that kept 18 of 28 points stayed above
    /// this line, so it is not a detector for that class; chunking is what
    /// prevents it. An empty output is its own case: a filler-sized chunk
    /// contributes nothing, and a substantive one (more than about three
    /// spoken words) falls back as [`FallbackReason::Empty`].
    Ratio,
    /// The output is empty for a chunk too long to be filler, so its words
    /// were lost rather than removed.
    Empty,
}

impl FallbackReason {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Budget => "budget",
            Self::Repetition => "repetition",
            Self::Ratio => "ratio",
            Self::Empty => "empty",
        }
    }
}

/// What one chunked normalization pass came to.
pub(crate) struct NormalizedText {
    /// The rewritten text, or the raw text of any chunk that fell back.
    pub(crate) text: String,
    /// How many chunks the join was cut into. One for a short take, where
    /// a clean pass returns the same bytes the single pass produced before
    /// chunking existed.
    pub(crate) chunks: usize,
    /// Why each fallen-back chunk fell back, in chunk order.
    pub(crate) fallbacks: Vec<FallbackReason>,
}

/// The one generation result, with the fact the caller needs: whether the
/// budget stopped it.
pub(crate) struct Generated {
    pub(crate) text: String,
    pub(crate) hit_budget: bool,
}

/// A loaded normalizer. Holds the weights; cheap to call repeatedly.
pub struct Normalizer {
    model: LlamaModel,
}

impl std::fmt::Debug for Normalizer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Normalizer").field("params", &self.model.n_params()).finish()
    }
}

impl Normalizer {
    /// Load weights from a GGUF file.
    ///
    /// The architecture is checked against [`CAUSAL_ARCHS`] BEFORE the load -
    /// see [`NormalizeError::NotCausal`] for why that order is the whole
    /// point of the check.
    pub fn load(path: &Path) -> Result<Self, NormalizeError> {
        let arch = architecture(path);
        if !arch.as_deref().is_some_and(|arch| CAUSAL_ARCHS.contains(&arch)) {
            return Err(NormalizeError::NotCausal {
                path: path.to_path_buf(),
                arch: match arch {
                    Some(arch) => format!("a {arch} model"),
                    None => "an architecture this file does not declare".to_owned(),
                },
            });
        }
        let backend = backend()?;
        let params = LlamaModelParams::default().with_n_gpu_layers(GPU_LAYERS);
        let model = LlamaModel::load_from_file(backend, path, &params)
            .map_err(|source| NormalizeError::Load { path: path.to_path_buf(), source })?;
        tracing::debug!(
            event_name = "normalizer_loaded",
            path = %path.display(),
            params = model.n_params(),
            "loaded normalizer"
        );
        Ok(Self { model })
    }

    /// Rewrite one raw transcript as written text, at the shipped defaults.
    ///
    /// Long input is rewritten in the same bounded chunks the engine uses.
    /// A short input is one chunk: a clean one comes back byte-identical to
    /// the unbounded pass, while one whose rewrite is rejected falls back
    /// to its raw text. This call returns the text only, not the fallback
    /// accounting; the engine records that. An empty result is a valid
    /// answer, not a failure: a short input that is nothing but filler
    /// normalizes to nothing.
    pub fn normalize(&self, text: &str) -> Result<String, NormalizeError> {
        self.normalize_with(text, NormalizeOptions::default())
    }

    /// As [`Normalizer::normalize`], with the register and decoder settings
    /// chosen per call, the same bounded pass and the same fallback
    /// behaviour. Nothing here is cached against them, so they cost a
    /// string format and can change on every call.
    pub fn normalize_with(
        &self,
        text: &str,
        opts: NormalizeOptions,
    ) -> Result<String, NormalizeError> {
        self.normalize_chunked(text, opts, CHUNK_TOKENS, None, &|| false).map(|text| text.text)
    }

    /// Rewrite a whole take join in bounded chunks.
    ///
    /// The model degenerates into a repetition loop when handed a long join
    /// in one pass, consuming its output budget and landing a corrupt,
    /// mid-sentence transcript. So the join is cut into chunks of at most
    /// the configured `chunk_tokens` - at sentence boundaries, at word
    /// boundaries for an over-ceiling sentence, and at character boundaries
    /// for a span with no word boundary at all - and each chunk is
    /// normalized on its own. A chunk that is cut at its budget, loops, or
    /// keeps less than half its bytes falls back to that chunk's raw text.
    /// A generation error still returns the whole take's raw text, which
    /// the caller reports as a failed pass; the chunking is not a way past
    /// a broken model.
    ///
    /// A one-chunk join runs through the same guards. A clean one returns
    /// the generated text exactly as produced, so a clean short take stays
    /// byte-identical to the single pass that ran before chunking existed.
    /// `cancelled` is checked between chunks: it says the take was
    /// abandoned. A prejoined job's cancel token is installed on the
    /// session but never observed, because it runs no inference, so
    /// without this check an abandoned take would hold the worker through
    /// every remaining chunk.
    pub(crate) fn normalize_chunked(
        &self,
        text: &str,
        opts: NormalizeOptions,
        chunk_tokens: usize,
        take: Option<u128>,
        cancelled: &impl Fn() -> bool,
    ) -> Result<NormalizedText, NormalizeError> {
        let chunks = chunk_text(text, chunk_tokens, |chunk| self.token_count(chunk));
        // Defence in depth: if chunking ever answers one chunk for a join
        // over the ceiling, the guarded per-chunk path still runs rather
        // than the unbounded single pass.
        let under_ceiling = self.token_count(text) <= chunk_tokens;
        if under_ceiling && chunks.len() == 1 && !cancelled() {
            return rewrite_one(text, take, |raw| self.normalize_measured(raw, opts));
        }
        rewrite_chunks(&chunks, take, cancelled, |raw| self.normalize_measured(raw, opts))
    }

    /// How many tokens the model's vocabulary reads `text` as. The chunker
    /// measures chunks with the same tokenizer generation sees, so a chunk
    /// ceiling is not an estimate.
    fn token_count(&self, text: &str) -> usize {
        self.model.vocab().tokenize(text.as_bytes(), false, true).len()
    }

    /// Rewrite one chunk, keeping whether the output budget stopped it.
    fn normalize_measured(
        &self,
        text: &str,
        opts: NormalizeOptions,
    ) -> Result<Generated, NormalizeError> {
        self.run(&prompt::for_options(text, opts), text, opts)
    }

    /// `source` is what speculation drafts from, and is the transcript
    /// rather than the prompt wrapped around it.
    fn run(
        &self,
        prompt: &str,
        source: &str,
        opts: NormalizeOptions,
    ) -> Result<Generated, NormalizeError> {
        let mut session = self.session(prompt, opts.k)?;
        // Tokenized alone rather than sliced out of the prompt: generation
        // starts fresh, so the output's token boundaries match a standalone
        // tokenization and not an embedded one.
        let source = self.model.vocab().tokenize(source.as_bytes(), false, true);
        lookup::generate(&self.model, &mut session, &source, opts.ngram, opts.k)
    }

    /// Decode the prompt and hand back everything generation needs.
    fn session(&self, prompt: &str, k: usize) -> Result<Session<'_>, NormalizeError> {
        let tokens = self.model.vocab().tokenize(prompt.as_bytes(), false, true);
        let Plan { budget, n_ctx, batch_capacity } = plan(tokens.len(), k);

        let mut ctx = self.model.new_context(
            backend()?,
            LlamaContextParams::default().with_n_ctx(NonZeroU32::new(n_ctx)).with_n_batch(n_ctx),
        )?;

        let mut batch = LlamaBatch::new(batch_capacity, 1);
        let last = tokens.len().saturating_sub(1);
        for (i, token) in tokens.iter().enumerate() {
            batch.add(*token, i32::try_from(i).unwrap_or(i32::MAX), &[0], i == last)?;
        }
        ctx.decode(&mut batch)?;

        let start = i32::try_from(tokens.len()).unwrap_or(i32::MAX);
        Ok(Session { ctx, batch, start, budget })
    }
}

/// Decode one token's bytes through a decoder the whole generation reuses.
/// The decoder must persist across tokens: a piece can end mid-character,
/// and a fresh decoder would replace both halves.
fn decode_piece(decoder: &mut encoding_rs::Decoder, bytes: &[u8]) -> String {
    let mut piece = String::with_capacity(
        decoder.max_utf8_buffer_length(bytes.len()).unwrap_or(bytes.len().saturating_mul(3)),
    );
    let mut rest = bytes;
    loop {
        let (result, read, _) = decoder.decode_to_string(rest, &mut piece, false);
        if matches!(result, encoding_rs::CoderResult::InputEmpty) {
            return piece;
        }
        piece.reserve(rest.len().saturating_mul(3).max(8));
        rest = &rest[read..];
    }
}

/// How much room one call needs.
struct Plan {
    /// Generation stops here whatever the model does.
    budget: usize,
    /// Positions the context must hold.
    n_ctx: u32,
    /// Tokens one batch must hold.
    batch_capacity: usize,
}

/// The card's ceiling is 1.3x the input plus 32, taken over the whole prompt
/// rather than the transcript, so it sits looser than the figure it comes
/// from.
///
/// `n_ctx` covers the highest position ever written: the prompt, then at most
/// `budget` emitted tokens, then a whole `k`-token draft written speculatively
/// past the last accepted one. That highest index is
/// `n_prompt + budget + k - 1`, so the count needed is one more than that and
/// this leaves exactly one slot spare.
///
/// A batch holds either the whole prompt on the first decode or one confirmed
/// token plus a full draft on every later one, so it takes the larger.
fn plan(n_prompt: usize, k: usize) -> Plan {
    let budget = (n_prompt * 13) / 10 + 32;
    Plan {
        budget,
        n_ctx: u32::try_from(n_prompt + budget + k + 1).unwrap_or(u32::MAX),
        batch_capacity: n_prompt.max(k + 1),
    }
}

/// Cut `text` into contiguous chunks of at most `max_tokens`, splitting at
/// sentence boundaries, then at word boundaries for an over-ceiling
/// sentence, then at character boundaries for a span with no word boundary
/// at all (a space-free script, one giant word). Concatenating the chunks
/// gives `text` back byte for byte.
///
/// Short input is one chunk; the caller's one-chunk path returns a clean
/// rewrite unchanged. The boundary rules are `. `, `? ` and `! ` (a run of
/// terminators counts); a semicolon is not a sentence boundary.
fn chunk_text(text: &str, max_tokens: usize, count: impl Fn(&str) -> usize) -> Vec<&str> {
    if text.is_empty() || count(text) <= max_tokens {
        return vec![text];
    }
    let mut pieces: Vec<std::ops::Range<usize>> = Vec::new();
    for sentence in sentence_spans(text) {
        if count(&text[sentence.clone()]) <= max_tokens {
            pieces.push(sentence);
        } else {
            split_at_words(text, sentence, max_tokens, &count, &mut pieces);
        }
    }
    let mut chunks = Vec::new();
    let mut current: Option<std::ops::Range<usize>> = None;
    for piece in pieces {
        current = match current {
            None => Some(piece),
            Some(acc) => {
                let extended = acc.start..piece.end;
                if count(&text[extended.clone()]) <= max_tokens {
                    Some(extended)
                } else {
                    chunks.push(&text[acc]);
                    Some(piece)
                }
            }
        };
    }
    if let Some(acc) = current {
        chunks.push(&text[acc]);
    }
    chunks
}

/// A sentence's byte span, including the whitespace that follows it, so the
/// spans tile the whole text with no gap and no overlap.
fn sentence_spans(text: &str) -> Vec<std::ops::Range<usize>> {
    let mut spans = Vec::new();
    let mut start = 0;
    let mut iter = text.char_indices().peekable();
    while let Some((index, ch)) = iter.next() {
        if !matches!(ch, '.' | '?' | '!') {
            continue;
        }
        // The run of terminators ends the sentence together; "..." is one.
        let mut end = index + ch.len_utf8();
        while let Some(&(next, ch)) = iter.peek() {
            if matches!(ch, '.' | '?' | '!') {
                end = next + ch.len_utf8();
                iter.next();
            } else {
                break;
            }
        }
        let followed_by_space = text[end..].chars().next().is_some_and(char::is_whitespace);
        if end == text.len() || followed_by_space {
            // The following whitespace belongs to this span; the next span
            // starts at the next word.
            while let Some(&(next, ch)) = iter.peek() {
                if ch.is_whitespace() {
                    end = next + ch.len_utf8();
                    iter.next();
                } else {
                    break;
                }
            }
            spans.push(start..end);
            start = end;
        }
    }
    if start < text.len() {
        spans.push(start..text.len());
    }
    spans
}

/// Cut one over-ceiling sentence into contiguous word-boundary pieces. A
/// span with no word boundary at all, or a single word longer than the
/// ceiling, falls through to character boundaries: the alternative is a
/// chunk over the ceiling that runs unbounded.
fn split_at_words(
    text: &str,
    sentence: std::ops::Range<usize>,
    max_tokens: usize,
    count: &impl Fn(&str) -> usize,
    pieces: &mut Vec<std::ops::Range<usize>>,
) {
    let bounds = word_starts(text, sentence);
    let mut words: Vec<std::ops::Range<usize>> = Vec::new();
    for pair in bounds.windows(2) {
        let word = pair[0]..pair[1];
        if count(&text[word.clone()]) > max_tokens {
            split_at_chars(text, word, max_tokens, count, &mut words);
        } else {
            words.push(word);
        }
    }
    let mut current: Option<std::ops::Range<usize>> = None;
    for word in words {
        current = match current {
            None => Some(word),
            Some(acc) => {
                let extended = acc.start..word.end;
                if count(&text[extended.clone()]) <= max_tokens {
                    Some(extended)
                } else {
                    pieces.push(acc);
                    Some(word)
                }
            }
        };
    }
    if let Some(acc) = current {
        pieces.push(acc);
    }
}

/// Cut a span with no usable word boundary at character boundaries, each
/// piece within the ceiling. A character that alone exceeds it (one token
/// budget, a character that tokenizes to several) is taken alone, because
/// no split can shrink it.
fn split_at_chars(
    text: &str,
    span: std::ops::Range<usize>,
    max_tokens: usize,
    count: &impl Fn(&str) -> usize,
    pieces: &mut Vec<std::ops::Range<usize>>,
) {
    let mut bounds: Vec<usize> =
        text[span.clone()].char_indices().map(|(offset, _)| span.start + offset).collect();
    bounds.push(span.end);
    let mut start = 0;
    while start + 1 < bounds.len() {
        // Token counts grow with a prefix, so the furthest boundary within
        // the ceiling can be found by binary search rather than by
        // re-counting every character boundary.
        let mut low = start + 1;
        let mut high = bounds.len();
        while low < high {
            let mid = low.midpoint(high);
            if count(&text[bounds[start]..bounds[mid]]) <= max_tokens {
                low = mid + 1;
            } else {
                high = mid;
            }
        }
        let take = (low - 1).max(start + 1);
        pieces.push(bounds[start]..bounds[take]);
        start = take;
    }
}

/// Byte offsets where each word in `span` starts, plus the span's end, so
/// consecutive pairs are contiguous pieces covering the span.
fn word_starts(text: &str, span: std::ops::Range<usize>) -> Vec<usize> {
    let mut bounds = vec![span.start];
    let mut in_word = false;
    let mut after_space = false;
    for (offset, ch) in text[span.clone()].char_indices() {
        if ch.is_whitespace() {
            in_word = false;
            after_space = true;
        } else {
            if !in_word && after_space {
                bounds.push(span.start + offset);
            }
            in_word = true;
            after_space = false;
        }
    }
    bounds.push(span.end);
    bounds
}

/// Why a chunk's generated text cannot be used, if it cannot.
fn degenerate_reason(raw: &str, generated: &Generated) -> Option<FallbackReason> {
    if generated.hit_budget {
        return Some(FallbackReason::Budget);
    }
    let out = generated.text.trim();
    if out.len() > raw.len().saturating_mul(3) {
        return Some(FallbackReason::Repetition);
    }
    if repeats_three_times(out) {
        return Some(FallbackReason::Repetition);
    }
    if out.len().saturating_mul(2) < raw.len() {
        return Some(FallbackReason::Ratio);
    }
    None
}

/// The span width the repetition check uses, in characters.
const REPEAT_SPAN_CHARS: usize = 100;

/// Whether `text` loops: any sentence, or any 100-character span, appears
/// three or more times.
fn repeats_three_times(text: &str) -> bool {
    use std::collections::HashMap;
    let mut sentences: HashMap<&str, usize> = HashMap::new();
    for span in sentence_spans(text) {
        let sentence = text[span].trim();
        if sentence.is_empty() {
            continue;
        }
        let count = sentences.entry(sentence).or_default();
        *count += 1;
        if *count >= 3 {
            return true;
        }
    }
    let mut bounds: Vec<usize> = text.char_indices().map(|(index, _)| index).collect();
    bounds.push(text.len());
    if bounds.len() > REPEAT_SPAN_CHARS {
        let mut windows: HashMap<&str, usize> = HashMap::new();
        for start in 0..(bounds.len() - REPEAT_SPAN_CHARS) {
            let window = &text[bounds[start]..bounds[start + REPEAT_SPAN_CHARS]];
            let count = windows.entry(window).or_default();
            *count += 1;
            if *count >= 3 {
                return true;
            }
        }
    }
    false
}

/// Rewrite a one-chunk join under the same guards as any other chunk.
///
/// A clean pass returns the generated text EXACTLY as produced, so a short
/// take stays byte-identical to the single pass that ran before chunking
/// existed. A rejected one keeps the chunk's trimmed raw text and records
/// why.
fn rewrite_one(
    chunk: &str,
    take: Option<u128>,
    rewrite: impl Fn(&str) -> Result<Generated, NormalizeError>,
) -> Result<NormalizedText, NormalizeError> {
    let generated = rewrite(chunk)?;
    let raw = chunk.trim();
    if generated.text.trim().is_empty() {
        // Filler only: an empty answer is a valid normalization, not a lost
        // chunk, and it stays byte-identical to the old single pass.
        if is_filler_sized(raw) {
            return Ok(NormalizedText { text: generated.text, chunks: 1, fallbacks: Vec::new() });
        }
        // A chunk with real words in it cannot normalize to nothing
        // without losing them.
        warn_fallback(take, 0, 1, raw, &generated, FallbackReason::Empty);
        return Ok(NormalizedText {
            text: raw.to_owned(),
            chunks: 1,
            fallbacks: vec![FallbackReason::Empty],
        });
    }
    if let Some(reason) = degenerate_reason(raw, &generated) {
        warn_fallback(take, 0, 1, raw, &generated, reason);
        return Ok(NormalizedText { text: raw.to_owned(), chunks: 1, fallbacks: vec![reason] });
    }
    Ok(NormalizedText { text: generated.text, chunks: 1, fallbacks: Vec::new() })
}

/// Rewrite `chunks` in order and assemble the result.
///
/// `rewrite` is the per-chunk generation, injected so the fallback and
/// assembly rules are testable without the weights. A chunk whose output is
/// cut at its budget, loops, or keeps less than half its bytes keeps that
/// chunk's raw text and records why; the other chunks keep their rewritten
/// text, joined with one space.
fn rewrite_chunks(
    chunks: &[&str],
    take: Option<u128>,
    cancelled: &impl Fn() -> bool,
    rewrite: impl Fn(&str) -> Result<Generated, NormalizeError>,
) -> Result<NormalizedText, NormalizeError> {
    let mut pieces = Vec::with_capacity(chunks.len());
    let mut fallbacks = Vec::new();
    for (index, chunk) in chunks.iter().enumerate() {
        // Checked between chunks, not only by the generation: a prejoined
        // job runs no cancellable inference, so this is the only place an
        // abandoned take stops.
        if cancelled() {
            break;
        }
        let raw = chunk.trim();
        if raw.is_empty() {
            continue;
        }
        let generated = rewrite(raw)?;
        // An empty answer is a valid normalization of a chunk that held
        // nothing but "um" and "uh": it contributes no word and no
        // fallback. A longer chunk normalizing to nothing lost its words,
        // so it falls back like any other degeneracy.
        if generated.text.trim().is_empty() {
            if is_filler_sized(raw) {
                continue;
            }
            warn_fallback(take, index, chunks.len(), raw, &generated, FallbackReason::Empty);
            fallbacks.push(FallbackReason::Empty);
            pieces.push(raw.to_owned());
            continue;
        }
        if let Some(reason) = degenerate_reason(raw, &generated) {
            warn_fallback(take, index, chunks.len(), raw, &generated, reason);
            fallbacks.push(reason);
            pieces.push(raw.to_owned());
        } else {
            pieces.push(generated.text.trim().to_owned());
        }
    }
    Ok(NormalizedText { text: pieces.join(" "), chunks: chunks.len(), fallbacks })
}

/// Most words a chunk may hold and still count as filler. About three
/// spoken words: "um uh" or "you know" is filler removal when it
/// normalizes to nothing, while a longer chunk that loses its words does not.
const FILLER_WORDS: usize = 3;

fn is_filler_sized(raw: &str) -> bool {
    raw.split_whitespace().count() <= FILLER_WORDS
}

/// One line per fallen-back chunk: which take, what happened, to which
/// chunk, and how many bytes each side. `take` is the take's requested
/// stamp; `claim_take_dir` may advance the directory name by a millisecond
/// when that name is already taken (#3294), and a public
/// [`Normalizer::normalize`] call has no diagnostics record at all and
/// logs take 0.
///
/// It is a `WARN` about forge's own cleanup stage, not the session's
/// agent work: the rewrite could not trust this chunk and kept the
/// speaker's raw words, which degrades a stage forge runs rather than
/// reporting anything the caller did.
fn warn_fallback(
    take: Option<u128>,
    chunk: usize,
    chunks: usize,
    raw: &str,
    generated: &Generated,
    reason: FallbackReason,
) {
    tracing::warn!(
        event_name = "normalization_chunk_fell_back",
        take = take.unwrap_or(0),
        chunk,
        chunks,
        reason = reason.as_str(),
        bytes_in = raw.len(),
        bytes_out = generated.text.len(),
        "normalization chunk degenerated; using its raw text"
    );
}

/// A decoded prompt, ready to generate from.
struct Session<'a> {
    ctx: llama_cpp_2::context::LlamaContext<'a>,
    batch: LlamaBatch<'a>,
    start: i32,
    budget: usize,
}

/// The architecture a gguf declares, read from the file's own header.
///
/// **Read BEFORE the load, and that order is the point.** llama.cpp loads an
/// encoder-decoder gguf without complaint and asserts inside the first
/// decode, and a ggml assert aborts the process - so the file has to be
/// refused while refusing is still possible. `None` when the header is not a
/// GGUF one, is malformed, or declares nothing, which the caller refuses on
/// the same grounds as an architecture it cannot run.
fn architecture(path: &Path) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut head = [0_u8; 24];
    file.read_exact(&mut head).ok()?;
    if &head[0..4] != b"GGUF" {
        return None;
    }
    let pairs = u64::from_le_bytes(head[16..24].try_into().ok()?);
    // A header's own count is a claim like any other: the loop ends at the
    // count, at the first malformed read, and at the file's end.
    for _ in 0..pairs.min(4096) {
        let key = read_string(&mut file)?;
        let kind = read_u32(&mut file)?;
        if key == "general.architecture" {
            return (kind == GGUF_STRING).then(|| read_string(&mut file)).flatten();
        }
        skip_value(&mut file, kind, 0)?;
    }
    None
}

/// The format's own type tag for a string value.
const GGUF_STRING: u32 = 8;

fn read_u32(file: &mut std::fs::File) -> Option<u32> {
    let mut bytes = [0_u8; 4];
    file.read_exact(&mut bytes).ok()?;
    Some(u32::from_le_bytes(bytes))
}

fn read_u64(file: &mut std::fs::File) -> Option<u64> {
    let mut bytes = [0_u8; 8];
    file.read_exact(&mut bytes).ok()?;
    Some(u64::from_le_bytes(bytes))
}

/// One length-prefixed utf-8 value, bounded so a corrupt length cannot ask
/// for an allocation nobody has.
fn read_string(file: &mut std::fs::File) -> Option<String> {
    let length = usize::try_from(read_u64(file)?).ok()?;
    if length > 1 << 20 {
        return None;
    }
    let mut bytes = vec![0_u8; length];
    file.read_exact(&mut bytes).ok()?;
    String::from_utf8(bytes).ok()
}

/// Step over one metadata value, by the format's own type table. Anything
/// the table does not name ends the walk, which the caller answers with the
/// same refusal as a malformed header.
fn skip_value(file: &mut std::fs::File, kind: u32, depth: u32) -> Option<()> {
    if depth > 4 {
        return None;
    }
    let width = match kind {
        0 | 1 | 7 => 1_u64,
        2..=3 => 2,
        4..=6 => 4,
        10..=12 => 8,
        GGUF_STRING => {
            read_string(file)?;
            return Some(());
        }
        9 => {
            let element = read_u32(file)?;
            let count = read_u64(file)?;
            if count > 1 << 24 {
                return None;
            }
            let element_width = match element {
                0 | 1 | 7 => Some(1_u64),
                2..=3 => Some(2),
                4..=6 => Some(4),
                10..=12 => Some(8),
                _ => None,
            };
            match element_width {
                Some(element_width) => {
                    let bytes = i64::try_from(count.checked_mul(element_width)?).ok()?;
                    file.seek(std::io::SeekFrom::Current(bytes)).ok()?;
                }
                None => {
                    for _ in 0..count {
                        skip_value(file, element, depth + 1)?;
                    }
                }
            }
            return Some(());
        }
        _ => return None,
    };
    file.seek(std::io::SeekFrom::Current(i64::try_from(width).ok()?)).ok()?;
    Some(())
}

#[cfg(test)]
mod tests_architecture {
    use super::*;

    /// A gguf header carrying one metadata pair, built by the format's own
    /// table: magic, version, no tensors, one pair, then the pair.
    fn header(key: &str, kind: u32, value: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"GGUF");
        bytes.extend_from_slice(&3_u32.to_le_bytes());
        bytes.extend_from_slice(&0_u64.to_le_bytes());
        bytes.extend_from_slice(&1_u64.to_le_bytes());
        bytes.extend_from_slice(&(key.len() as u64).to_le_bytes());
        bytes.extend_from_slice(key.as_bytes());
        bytes.extend_from_slice(&kind.to_le_bytes());
        bytes.extend_from_slice(value);
        bytes
    }

    /// A string value as the format writes one.
    fn string(text: &str) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&(text.len() as u64).to_le_bytes());
        bytes.extend_from_slice(text.as_bytes());
        bytes
    }

    /// **The architecture is read before anything loads**, because the
    /// failure it guards against is a process abort inside the decode: a t5
    /// build loads happily and dies on the first cross-attention input.
    #[test]
    fn the_architecture_is_read_from_the_header_and_everything_else_is_refused() {
        let dir = tempfile::tempdir().unwrap();

        let t5 = dir.path().join("t5.gguf");
        std::fs::write(&t5, header("general.architecture", GGUF_STRING, &string("t5"))).unwrap();
        assert_eq!(architecture(&t5).as_deref(), Some("t5"));

        let qwen = dir.path().join("qwen.gguf");
        std::fs::write(&qwen, header("general.architecture", GGUF_STRING, &string("qwen3")))
            .unwrap();
        assert_eq!(architecture(&qwen).as_deref(), Some("qwen3"));

        // A file that is not a gguf, a header truncated mid-pair, and a
        // pair that is not the architecture: all read as no declaration.
        let other = dir.path().join("weights");
        std::fs::write(&other, b"weights").unwrap();
        assert_eq!(architecture(&other), None);

        let truncated = dir.path().join("truncated.gguf");
        let full = header("general.architecture", GGUF_STRING, &string("qwen3"));
        std::fs::write(&truncated, &full[..20]).unwrap();
        assert_eq!(architecture(&truncated), None);

        let unrelated = dir.path().join("unrelated.gguf");
        std::fs::write(&unrelated, header("general.name", GGUF_STRING, &string("x"))).unwrap();
        assert_eq!(architecture(&unrelated), None);
    }

    /// **The load refuses a non-causal architecture by name, and it is the
    /// load's own refusal that keeps the process alive.** A t5 file loads
    /// happily and aborts inside ggml's cross-attention - an abort nothing
    /// can catch - so the guard is the header read in front of the loader,
    /// and deleting it would leave this the only test that notices.
    #[test]
    fn the_load_refuses_a_non_causal_architecture_by_name() {
        let dir = tempfile::tempdir().unwrap();
        let t5 = dir.path().join("grammar-t5.gguf");
        std::fs::write(&t5, header("general.architecture", GGUF_STRING, &string("t5"))).unwrap();

        let refusal = Normalizer::load(&t5).expect_err("t5 is not a generator llama.cpp runs");
        assert!(matches!(refusal, NormalizeError::NotCausal { .. }), "got: {refusal:?}");
        assert!(
            refusal.to_string().contains("t5"),
            "the refusal names the architecture it read, got: {refusal}"
        );
    }
}

#[cfg(test)]
mod tests_plan {
    use super::*;

    /// One spare slot rather than none. Zero would work until the first
    /// full-length draft, and the failure would surface as a decode error
    /// deep in a run rather than at the call that sized it.
    #[test]
    fn a_context_holds_the_prompt_a_full_run_and_a_whole_rejected_draft() {
        for n_prompt in [1usize, 2, 69, 100, 512, 4096] {
            for k in [0usize, 1, 2, 64, 512] {
                let p = plan(n_prompt, k);
                // Highest position written: prompt, then budget emitted
                // tokens, then a whole draft past the last accepted one.
                let highest = n_prompt + p.budget + k - 1;
                assert_eq!(
                    u64::from(p.n_ctx),
                    highest as u64 + 2,
                    "n_prompt {n_prompt} k {k}: context must hold every position \
                     written plus exactly one spare"
                );
            }
        }
    }

    /// A batch is filled twice with different shapes: the whole prompt on the
    /// first decode, then one confirmed token plus a full draft on each later
    /// one. Sizing for either alone overflows on the other.
    #[test]
    fn a_batch_holds_the_prompt_and_the_widest_draft() {
        for n_prompt in [1usize, 69, 4096] {
            for k in [0usize, 64, 8192] {
                let c = plan(n_prompt, k).batch_capacity;
                let widest_generation_batch = k + 1;
                assert!(
                    c >= n_prompt,
                    "n_prompt {n_prompt} k {k}: batch too small for the prompt decode"
                );
                assert!(
                    c >= widest_generation_batch,
                    "n_prompt {n_prompt} k {k}: batch too small for a confirmed token \
                     plus a full draft"
                );
            }
        }
    }

    /// The book and the settings catalogue document 400 as the default
    /// chunk ceiling; a drift here must fail a test rather than surprise
    /// the reader.
    #[test]
    fn the_default_chunk_ceiling_is_the_documented_400() {
        assert_eq!(CHUNK_TOKENS, 400);
    }

    /// Output length tracks input length, so the ceiling has to scale with
    /// it rather than sitting at a constant.
    #[test]
    fn the_budget_grows_with_the_prompt() {
        assert!(
            plan(1000, 0).budget > plan(100, 0).budget,
            "a longer prompt must be allowed a longer output"
        );
    }
}

#[cfg(test)]
mod tests_chunking {
    use std::sync::{Arc, Mutex};

    use super::*;

    /// A model-free stand-in for the tokenizer: words are tokens here.
    fn words(text: &str) -> usize {
        text.split_whitespace().count()
    }

    /// One event's fields, as `(name, Debug-formatted value)`.
    type CapturedFields = Vec<(String, String)>;
    /// Captured events, as `(level, fields)`.
    type CapturedEvents = Vec<(tracing::Level, CapturedFields)>;

    #[derive(Clone, Default)]
    struct Logged(Arc<Mutex<CapturedEvents>>);

    struct CollectFields(CapturedFields);

    impl tracing::field::Visit for CollectFields {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            self.0.push((field.name().to_owned(), format!("{value:?}")));
        }
    }

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Logged {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _ctx: tracing_subscriber::layer::Context<'_, S>,
        ) {
            let mut visitor = CollectFields(Vec::new());
            event.record(&mut visitor);
            self.0.lock().expect("capture").push((*event.metadata().level(), visitor.0));
        }
    }

    /// Capture the events one call logs, with their fields.
    fn capture<R>(run: impl FnOnce() -> R) -> (R, CapturedEvents) {
        use tracing_subscriber::layer::SubscriberExt;
        let logged = Logged::default();
        let subscriber = tracing_subscriber::registry().with(logged.clone());
        let result = tracing::subscriber::with_default(subscriber, run);
        (result, std::mem::take(&mut *logged.0.lock().expect("capture")))
    }

    /// One captured field's value with tracing's Debug quoting removed.
    fn field<'a>(fields: &'a CapturedFields, name: &str) -> Option<&'a str> {
        fields.iter().find(|(key, _)| key == name).map(|(_, value)| value.trim_matches('"'))
    }

    /// The fallback branch itself: a rejected chunk keeps its raw text, the
    /// reason is recorded, and the WARN names the chunk, the reason and the
    /// byte counts. This is the branch the model tests never enter, so
    /// without an injected rewrite it has no coverage at all.
    #[test]
    fn a_fallback_keeps_the_raw_chunk_records_the_reason_and_warns() {
        let chunks = ["First is clean.", "Second loops forever."];
        let (result, events) = capture(|| {
            rewrite_chunks(&chunks, Some(42), &|| false, |raw| {
                Ok(if raw.starts_with("First") {
                    Generated { text: "First is clean.".to_owned(), hit_budget: false }
                } else {
                    Generated { text: "x ".repeat(raw.len() * 4), hit_budget: true }
                })
            })
            .expect("a fake rewrite cannot fail")
        });
        assert_eq!(
            result.text, "First is clean. Second loops forever.",
            "a fallen-back chunk keeps its complete raw text"
        );
        assert_eq!(result.fallbacks, [FallbackReason::Budget], "the reason is recorded");
        assert_eq!(result.chunks, 2);
        let (level, fields) = events
            .iter()
            .find(|(level, fields)| {
                *level == tracing::Level::WARN
                    && field(fields, "event_name") == Some("normalization_chunk_fell_back")
            })
            .expect("the fallback must warn");
        assert_eq!(*level, tracing::Level::WARN, "the line is a warning, not debug");
        assert_eq!(field(fields, "take"), Some("42"), "the line names the take it belongs to");
        assert_eq!(field(fields, "chunk"), Some("1"), "the failing chunk's index");
        assert_eq!(field(fields, "reason"), Some("budget"), "the fallback's reason");
        assert!(field(fields, "bytes_in").is_some(), "the line carries the input size");
        assert!(field(fields, "bytes_out").is_some(), "the line carries the output size");
    }

    /// A one-chunk join gets the same degeneracy guard as any other chunk:
    /// a short take that loops or is cut falls back to its whole raw text
    /// instead of landing the bad output silently.
    #[test]
    fn a_degenerate_one_chunk_join_falls_back_to_its_raw_text() {
        let chunk = "  A short take that looped.  ";
        let (result, events) = capture(|| {
            rewrite_one(chunk, Some(900), |_| {
                Ok(Generated { text: "loop ".repeat(chunk.len()), hit_budget: true })
            })
            .expect("a fake rewrite cannot fail")
        });
        assert_eq!(result.text, "A short take that looped.", "the raw chunk, trimmed");
        assert_eq!(result.fallbacks, [FallbackReason::Budget], "the reason is recorded");
        assert_eq!(result.chunks, 1);
        assert!(
            events.iter().any(|(level, fields)| {
                *level == tracing::Level::WARN
                    && field(fields, "event_name") == Some("normalization_chunk_fell_back")
                    && field(fields, "chunk") == Some("0")
                    && field(fields, "chunks") == Some("1")
            }),
            "a rejected one-chunk join must warn like any other chunk"
        );
    }

    /// A clean one-chunk pass returns the generation's text byte for byte,
    /// padding and all: trimming it would change short-take output.
    #[test]
    fn a_clean_one_chunk_join_is_returned_untrimmed() {
        let result = rewrite_one("  Clean short take.  ", None, |_| {
            Ok(Generated { text: " Padded answer. ".to_owned(), hit_budget: false })
        })
        .expect("a fake rewrite cannot fail");
        assert_eq!(result.text, " Padded answer. ", "a clean one-chunk pass is not trimmed");
        assert!(result.fallbacks.is_empty());
    }

    /// Abandoning a take stops the pass between chunks: a prejoined job
    /// runs no cancellable inference, so without the check every remaining
    /// chunk would still be generated for a take nobody will read.
    #[test]
    fn a_cancelled_take_stops_between_chunks() {
        let chunks = ["first chunk.", "second chunk.", "third chunk."];
        let checks = std::sync::atomic::AtomicUsize::new(0);
        let generations = std::sync::atomic::AtomicUsize::new(0);
        let result = rewrite_chunks(
            &chunks,
            None,
            &|| checks.fetch_add(1, std::sync::atomic::Ordering::SeqCst) >= 1,
            |raw| {
                generations.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(Generated { text: raw.to_owned(), hit_budget: false })
            },
        )
        .expect("a fake rewrite cannot fail");
        assert_eq!(
            generations.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "no chunk after the cancel may be generated"
        );
        assert_eq!(result.text, "first chunk.", "only the completed chunk is assembled");
    }

    /// A substantive chunk cannot normalize to nothing without losing its
    /// words, so an empty answer falls back to the raw text and records the
    /// distinct Empty reason.
    #[test]
    fn a_substantive_chunk_that_normalizes_to_nothing_falls_back() {
        let chunk = "The speaker said four or more real words.";
        let (result, events) = capture(|| {
            rewrite_one(chunk, Some(7), |_| {
                Ok(Generated { text: "   ".to_owned(), hit_budget: false })
            })
            .expect("a fake rewrite cannot fail")
        });
        assert_eq!(
            result.text, "The speaker said four or more real words.",
            "the raw words are kept rather than dropped"
        );
        assert_eq!(result.fallbacks, [FallbackReason::Empty], "an empty result has its own reason");
        assert!(
            events.iter().any(|(level, fields)| {
                *level == tracing::Level::WARN
                    && field(fields, "event_name") == Some("normalization_chunk_fell_back")
                    && field(fields, "reason") == Some("empty")
            }),
            "the empty fallback must warn with its reason"
        );
    }

    /// The same rule inside a multi-chunk pass: only a filler-sized chunk
    /// may vanish, so a substantive empty one keeps its raw words.
    #[test]
    fn a_substantive_empty_chunk_among_clean_ones_keeps_its_words() {
        let chunks = ["real words that vanish entirely now", "second chunk."];
        let result = rewrite_chunks(&chunks, Some(8), &|| false, |raw| {
            Ok(Generated {
                text: if raw.starts_with("real") { String::new() } else { raw.to_owned() },
                hit_budget: false,
            })
        })
        .expect("a fake rewrite cannot fail");
        assert_eq!(
            result.text, "real words that vanish entirely now second chunk.",
            "the substantive raw chunk lands beside the clean one"
        );
        assert_eq!(result.fallbacks, [FallbackReason::Empty], "the reason is recorded");
    }

    /// The warning carries the take stamp it was handed. The claim may
    /// advance a same-millisecond neighbour by one, which is the known
    /// divergence #3294 records, so the test does not equate the two.
    #[test]
    fn the_fallback_warning_names_the_take_it_was_handed() {
        let take = crate::diagnostics::take_stamp();
        let (result, events) = capture(|| {
            rewrite_one("A chunk that will fall back.", Some(take), |_| {
                Ok(Generated { text: "x ".repeat(200), hit_budget: true })
            })
            .expect("a fake rewrite cannot fail")
        });
        assert_eq!(result.fallbacks, [FallbackReason::Budget]);
        let logged = events
            .iter()
            .find(|(level, fields)| {
                *level == tracing::Level::WARN
                    && field(fields, "event_name") == Some("normalization_chunk_fell_back")
            })
            .and_then(|(_, fields)| field(fields, "take"))
            .expect("the warning carries a take");
        let logged: u128 = logged.parse().expect("the take is the numeric stamp");
        assert_eq!(logged, take, "the warning names the take it was handed");
    }

    /// A chunk of pure filler normalizes to nothing: that is a clean
    /// answer, not lost content, so it contributes no word and no fallback.
    #[test]
    fn an_empty_chunk_output_contributes_nothing_and_is_not_a_fallback() {
        let chunks = ["um uh", "A real sentence."];
        let result = rewrite_chunks(&chunks, None, &|| false, |raw| {
            Ok(Generated {
                text: if raw.starts_with("um") { "  ".to_owned() } else { raw.to_owned() },
                hit_budget: false,
            })
        })
        .expect("a fake rewrite cannot fail");
        assert_eq!(result.text, "A real sentence.", "the empty chunk leaves no word and no space");
        assert!(result.fallbacks.is_empty(), "filler is not content loss");
    }

    /// Clean chunks keep their own output, in chunk order, joined with
    /// exactly one space.
    #[test]
    fn clean_chunks_join_in_order_with_one_space() {
        let chunks = ["second half.", "first half."];
        let result = rewrite_chunks(&chunks, None, &|| false, |raw| {
            Ok(Generated { text: raw.to_uppercase(), hit_budget: false })
        })
        .expect("a fake rewrite cannot fail");
        assert_eq!(result.text, "SECOND HALF. FIRST HALF.", "order is chunk order");
        assert_eq!(result.chunks, 2);
        assert!(result.fallbacks.is_empty(), "a clean pass records no fallback");
    }

    /// A short join is one chunk, so the caller runs the one-chunk path.
    /// A clean one is byte-identical to the single pass that ran before
    /// chunking existed; a degenerate one falls back under the one-chunk
    /// guards instead.
    #[test]
    fn a_short_join_is_one_unchanged_chunk() {
        let text = "One sentence. Two sentences? A third!";
        assert_eq!(
            chunk_text(text, 100, words),
            vec![text],
            "input under the ceiling must stay one untouched chunk"
        );
    }

    /// Chunking must not lose a byte: concatenating the chunks gives the
    /// join back. A dropped or duplicated byte is text the speaker never
    /// gets.
    #[test]
    fn every_byte_survives_the_sentence_chunks() {
        let text = "Alpha one. Beta two! Gamma three? Delta four. Echo five.";
        let chunks = chunk_text(text, 4, words);
        assert!(chunks.len() > 1, "the input must actually be chunked, got {chunks:?}");
        assert_eq!(chunks.concat(), text, "chunks must tile the whole join");
        assert!(
            chunks.iter().all(|chunk| words(chunk) <= 4),
            "a sentence boundary must hold the ceiling, got {chunks:?}"
        );
    }

    /// A single sentence over the ceiling splits at word boundaries, not
    /// mid-word, and still tiles the input exactly.
    #[test]
    fn an_oversize_sentence_splits_at_word_boundaries() {
        let text = "one two three four five six seven eight nine ten eleven twelve";
        let chunks = chunk_text(text, 5, words);
        assert!(chunks.len() > 1, "an oversize sentence must split, got {chunks:?}");
        assert_eq!(chunks.concat(), text, "the split must tile the sentence");
        for chunk in &chunks {
            assert!(
                chunk.split_whitespace().count() <= 5 || chunk.split_whitespace().count() == 1,
                "a piece over the ceiling is only allowed when one word is itself over it, got {chunk:?}"
            );
        }
        // A mid-word split would also start on a non-whitespace character;
        // the real test is that the byte before each later piece is the
        // whitespace a word boundary follows.
        let mut offset = chunks[0].len();
        for chunk in chunks.iter().skip(1) {
            assert!(
                text[..offset].ends_with(char::is_whitespace),
                "every later piece must begin at a word boundary, got {chunk:?} after {offset}"
            );
            offset += chunk.len();
        }
    }

    /// A run of terminators ends one sentence; it is not several empty
    /// boundaries and not a mid-sentence split.
    #[test]
    fn a_run_of_terminators_is_one_sentence_boundary() {
        let text = "Wait... what? Yes!! Done.";
        let spans: Vec<&str> =
            sentence_spans(text).iter().map(|span| &text[span.clone()]).collect();
        assert_eq!(spans, ["Wait... ", "what? ", "Yes!! ", "Done."]);
    }

    /// Empty input is one empty chunk, not zero chunks: the caller's
    /// single-pass path is decided by the count.
    #[test]
    fn an_empty_join_is_one_empty_chunk() {
        assert_eq!(chunk_text("", 10, words), vec![""]);
    }

    /// A single word over the ceiling has no word boundary to split at, so
    /// it splits at character boundaries rather than arriving as one
    /// over-ceiling chunk that runs an unbounded pass.
    #[test]
    fn a_single_word_over_the_ceiling_splits_at_character_boundaries() {
        let text = "a".repeat(500);
        let chunks = chunk_text(&text, 50, |chunk| chunk.chars().count());
        assert!(chunks.len() > 1, "an over-ceiling word must not stay whole");
        assert_eq!(chunks.concat(), text, "the split must tile the word");
        assert!(
            chunks.iter().all(|chunk| chunk.chars().count() <= 50),
            "every character-boundary piece must hold the ceiling"
        );
    }

    /// A space-free join (CJK or Thai recognition, or one giant token) has
    /// no word boundary anywhere; it must still be cut to the ceiling
    /// instead of reaching the model whole.
    #[test]
    fn space_free_text_over_the_ceiling_still_chunks() {
        let text = "你好世界".repeat(100);
        let chunks = chunk_text(&text, 32, |chunk| chunk.chars().count());
        assert!(chunks.len() > 1, "a space-free join must not arrive as one chunk");
        assert_eq!(chunks.concat(), text, "the split must keep every byte");
        assert!(
            chunks.iter().all(|chunk| chunk.chars().count() <= 32),
            "no space is not an excuse to exceed the ceiling"
        );
    }

    /// An over-ceiling word between ordinary words splits at characters
    /// while the rest packs at word boundaries.
    #[test]
    fn an_oversize_word_among_words_splits_at_characters() {
        let text = format!("a short lead {} and a tail", "x".repeat(300));
        let chunks = chunk_text(&text, 40, |chunk| chunk.chars().count());
        assert!(chunks.len() > 1, "the oversize word must split, got {chunks:?}");
        assert_eq!(chunks.concat(), text, "the split must tile the whole text");
        assert!(
            chunks.iter().all(|chunk| chunk.chars().count() <= 40),
            "every piece must hold the ceiling, got {chunks:?}"
        );
    }

    /// A semicolon is not a sentence boundary; the terminators are.
    #[test]
    fn sentences_end_at_terminators_not_semicolons() {
        let text = "first clause; second clause. Next one! Third?";
        let spans: Vec<&str> =
            sentence_spans(text).iter().map(|span| &text[span.clone()]).collect();
        assert_eq!(spans.len(), 3, "three sentences, got {spans:?}");
        assert_eq!(spans[0], "first clause; second clause. ");
    }

    /// A sentence repeated three times is the repetition loop, and a
    /// fallback rather than corrupt text.
    #[test]
    fn a_sentence_repeated_three_times_is_degenerate() {
        let text = "The same sentence again. The same sentence again. The same sentence again.";
        assert!(repeats_three_times(text), "three identical sentences must read as a loop");
        assert!(
            !repeats_three_times(
                "First thought. A different second thought? And a third, varied one!"
            ),
            "varied prose must pass"
        );
    }

    /// The span rule catches a loop that never forms whole sentences.
    #[test]
    fn a_long_span_repeated_three_times_is_degenerate() {
        let span = "and then the same long clause keeps coming back around again because the model is stuck in a loop and cannot leave it";
        assert!(span.len() >= 100, "the fixture must be a 100+ character span, got {}", span.len());
        let text = format!("{span} {span} {span}");
        assert!(repeats_three_times(&text), "a 100-character span three times is a loop");
    }

    /// The three rejections are distinct causes and each maps to its own
    /// reason, so a fallback says which one happened.
    #[test]
    fn each_degeneracy_has_its_own_reason() {
        let raw = "one two three four five six seven eight nine ten";
        assert_eq!(
            degenerate_reason(raw, &Generated { text: "short".to_owned(), hit_budget: true }),
            Some(FallbackReason::Budget),
            "a budget stop is a cut, whatever the text looks like"
        );
        assert_eq!(
            degenerate_reason(
                raw,
                &Generated { text: "x ".repeat(raw.len() * 4), hit_budget: false }
            ),
            Some(FallbackReason::Repetition),
            "output over three times the chunk is a loop"
        );
        assert_eq!(
            degenerate_reason(raw, &Generated { text: "one two".to_owned(), hit_budget: false }),
            Some(FallbackReason::Ratio),
            "less than half the chunk's bytes is content lost"
        );
        assert_eq!(
            degenerate_reason(
                raw,
                &Generated {
                    text: "One, two, three, four, five, six, seven, eight, nine, ten.".to_owned(),
                    hit_budget: false,
                }
            ),
            None,
            "a clean rewrite is not degenerate"
        );
    }
}

/// Ignored by default because they need the 1.5 GB weights on disk, which
/// CI has no copy of. Fetch them with [`crate::prepare`], then
/// `cargo nextest run -p forge-dictate --run-ignored all`.
///
/// # What a green CI run does not tell you
///
/// Everything below needs the weights, so the KV rollback, the accept loop,
/// the end-of-turn guard and the sampling index are unenforced in CI, and
/// byte-identity holds of a local run rather than of the repository.
/// `tests_plan` is model-free and does hold, covering the sizing arithmetic
/// only.
///
/// The `budget` ceiling is unenforced even locally, because both paths stop
/// on an end-of-turn token first. It scales on the whole prompt while output
/// tracks only the transcript, so the scaffold alone holds the floor above
/// any run.
#[cfg(test)]
mod tests_against_the_model {
    use super::*;
    use crate::ModelSpec;
    use llama_cpp_2::sampling::LlamaSampler;

    const TRANSCRIPT: &str = "so um i was looking at the the gg uf loader and like i think it \
                              needs mmap no wait it doesnt need mmap it just needs the file to \
                              be like fully written before we read it";

    fn normalizer() -> Normalizer {
        let path = dirs::cache_dir()
            .map(|d| d.join("forge-dictate").join(ModelSpec::s1_mini_f16().file))
            .expect("a cache directory is required to locate the weights");
        Normalizer::load(&path).expect("weights must load; run prepare() first")
    }

    /// A varied, numbered transcript of about 1,600 tokens: long enough
    /// that the single pass loses content, and with a unique `point <n>`
    /// marker per point (each point is two sentences) so coverage is
    /// countable. Generated rather than recorded, so no personal transcript
    /// is committed, and checked free of its own repetition by the test
    /// that uses it.
    fn long_varied_transcript(points: usize) -> String {
        use std::fmt::Write as _;
        const NOUNS: [&str; 10] = [
            "router", "ledger", "compiler", "harness", "socket", "shard", "index", "cache",
            "queue", "worker",
        ];
        const VERBS: [&str; 5] = ["settles", "resolves", "drains", "rewrites", "schedules"];
        let mut out = String::new();
        for i in 0..points {
            let noun = NOUNS[i % NOUNS.len()];
            let verb = VERBS[(i / 3) % VERBS.len()];
            write!(
                out,
                "Point {i} covers the {noun} path through the {} component, which {verb} once the \
                 {} counter reaches {i} and the {} record lands. We keep the {noun} stable at \
                 {i} while the {} view reads it, then we {verb} the {noun} again when the {} plan \
                 changes. ",
                NOUNS[(i + 3) % NOUNS.len()],
                NOUNS[(i + 7) % NOUNS.len()],
                NOUNS[(i + 5) % NOUNS.len()],
                NOUNS[(i + 1) % NOUNS.len()],
                NOUNS[(i + 9) % NOUNS.len()],
            )
            .expect("writing to a String cannot fail");
        }
        out
    }

    /// How many `point <n>` markers survive in `text`.
    fn points_present(text: &str, markers: usize) -> usize {
        let lower = text.to_lowercase();
        (0..markers).filter(|i| lower.contains(&format!("point {i} "))).count()
    }

    /// **The failure this fix exists for, and the fix, in one run of the
    /// model.** The single pass over a ~1,600-token join silently drops whole
    /// points (measured 18 of 28 on 2026-12-08, with no budget hit and
    /// nothing flagged); the chunked pass keeps every one, in bounded
    /// chunks, with no fallback, no repetition and a finished final
    /// sentence. If the single pass ever keeps them all, this fixture has
    /// stopped reproducing the failure and the chunk ceiling needs
    /// re-measuring rather than this test being relaxed.
    #[test]
    #[ignore = "needs the S1-mini weights on disk"]
    fn a_long_join_is_chunked_before_the_single_pass_drops_points() {
        const POINTS: usize = 28;
        let n = normalizer();
        let text = long_varied_transcript(POINTS);
        assert!(
            !repeats_three_times(&text),
            "the fixture must not carry repetition of its own, or the output check proves nothing"
        );
        let single =
            n.normalize_measured(&text, NormalizeOptions::default()).expect("single pass").text;
        assert!(
            points_present(&single, POINTS) < POINTS,
            "the single pass is expected to drop points; it kept every one, so this fixture no \
             longer reproduces the failure"
        );

        let chunked = n
            .normalize_chunked(&text, NormalizeOptions::default(), CHUNK_TOKENS, None, &|| false)
            .expect("chunked pass");
        assert!(chunked.chunks > 1, "a ~1,600-token join must be chunked, got {}", chunked.chunks);
        assert!(
            chunked.fallbacks.is_empty(),
            "a varied join must not need fallbacks, got {:?}",
            chunked.fallbacks
        );
        assert_eq!(
            points_present(&chunked.text, POINTS),
            POINTS,
            "every point's marker must survive"
        );
        let lower = chunked.text.to_lowercase();
        let mut last = 0;
        for point in 0..POINTS {
            let marker = format!("point {point} ");
            let at = lower.find(&marker).unwrap_or_else(|| panic!("missing {marker:?}"));
            assert!(
                at >= last,
                "point {point} must stay after point {} in the output",
                point.saturating_sub(1)
            );
            last = at;
        }
        assert!(
            !repeats_three_times(&chunked.text),
            "the chunked output must not repeat a sentence or span three times"
        );
        assert!(
            !chunked.text.contains("  "),
            "chunks must join with exactly one space, got a doubled one"
        );
        let start = chunked.text.char_indices().rev().nth(39).map_or(0, |(index, _)| index);
        let tail = &chunked.text[start..];
        assert!(
            chunked.text.trim_end().ends_with(['.', '?', '!']),
            "the final sentence must be complete, got {tail:?}"
        );
    }

    /// The chunker measures with the model's tokenizer, not with words.
    /// The fixture is 20 long words: under a 25 ceiling a words-based
    /// counter returns one chunk, while the model's tokens split it, so
    /// this drives the production counter through the real chunker rather
    /// than only asserting the fixture is dense.
    #[test]
    #[ignore = "needs the S1-mini weights on disk"]
    fn the_chunker_counts_model_tokens_not_words() {
        let n = normalizer();
        let text = "supercalifragilisticexpialidocious ".repeat(20);
        let words = text.split_whitespace().count();
        assert!(
            n.token_count(&text) > words * 2,
            "the fixture must be token-dense: {} tokens for {words} words",
            n.token_count(&text)
        );
        let chunks = chunk_text(&text, 25, |chunk| n.token_count(chunk));
        assert!(
            chunks.len() > 1,
            "a model-token ceiling of 25 must split this fixture, got {} chunk(s)",
            chunks.len()
        );
        assert!(
            chunks.iter().all(|chunk| n.token_count(chunk) <= 25),
            "every chunk must hold the model-token ceiling"
        );
        assert_eq!(
            chunk_text(&text, 25, |chunk| chunk.split_whitespace().count()).len(),
            1,
            "a words-based counter under the same ceiling would have missed the split"
        );
    }

    /// A clean short take stays byte-identical: one chunk returns the
    /// single pass's output unchanged. A degenerate short take falls back
    /// under the one-chunk guards instead, which is the case next to this.
    #[test]
    #[ignore = "needs the S1-mini weights on disk"]
    fn a_short_input_is_byte_identical_under_the_chunked_pass() {
        let n = normalizer();
        // Compared against the raw generation rather than `normalize_with`,
        // which the old one-chunk path delegated to: this pins that the
        // guarded path neither trims nor otherwise edits a clean answer.
        let generated =
            n.normalize_measured(TRANSCRIPT, NormalizeOptions::default()).expect("pass");
        let chunked = n
            .normalize_chunked(TRANSCRIPT, NormalizeOptions::default(), CHUNK_TOKENS, None, &|| {
                false
            })
            .expect("chunked pass");
        assert_eq!(chunked.chunks, 1, "a short transcript must stay one chunk");
        assert_eq!(chunked.text, generated.text, "the short path must not change a byte");
        assert!(chunked.fallbacks.is_empty(), "a clean one-chunk pass records no fallback");
    }

    /// The oracle: one token per decode, no drafts, nothing to roll back.
    /// The loop is written out rather than reached for in the production
    /// module, because a reference sharing code with what it validates
    /// cannot detect a fault the two have in common.
    ///
    /// It does share [`Normalizer::session`], so what the gate covers is
    /// divergence in the generation loop and nothing else. Everything
    /// `session` decides is common to both sides and therefore invisible to
    /// the comparison: `budget`, `n_ctx`, batch capacity, which prompt
    /// position carries logits, and the tokenizer's `add_special = false`.
    fn greedy(n: &Normalizer, prompt: &str, k: usize) -> String {
        let mut s = n.session(prompt, k).expect("prompt decodes");
        let mut sampler = LlamaSampler::greedy();
        let vocab = n.model.vocab();
        let mut decoder = encoding_rs::UTF_8.new_decoder();
        let mut out = String::new();
        let mut current = sampler.sample(&s.ctx, s.batch.n_tokens() - 1);

        for pos in (s.start..).take(s.budget) {
            if vocab.is_eog(current) {
                break;
            }
            sampler.accept(current);
            out.push_str(&decode_piece(&mut decoder, &vocab.token_to_piece(current, false, None)));
            s.batch.clear();
            s.batch.add(current, pos, &[0], true).expect("batch has room for one token");
            s.ctx.decode(&mut s.batch).expect("decode");
            current = sampler.sample(&s.ctx, 0);
        }
        out
    }

    /// The correctness proof for the KV rollback. Greedy decoding is
    /// deterministic, so speculation is only a speed change: a single byte
    /// of difference means a drafted position outlived its rejection, and
    /// that is a bug in the rollback rather than a quality regression to
    /// tune away.
    ///
    /// The property is claimed for **every** `(ngram, k)`; the pairs below
    /// are the sampled witnesses, not the extent of the claim, and `k = 0`
    /// covers the degenerate no-speculation case. The first pair tracks the
    /// shipped constants so it cannot drift away from them.
    ///
    /// Compared against the oracle rather than against another `k`: two
    /// speculative runs share the drafting loop, so they would agree on a
    /// fault they both have.
    #[test]
    #[ignore = "needs the S1-mini weights on disk"]
    fn speculative_output_is_byte_identical_to_greedy() {
        let n = normalizer();
        for (ngram, k) in [(lookup::NGRAM, lookup::K), (1, 4), (3, 16), (2, 0)] {
            let opts = NormalizeOptions { k, ngram, ..Default::default() };
            let plain = greedy(
                &n,
                &prompt::build(TRANSCRIPT, opts.styling, opts.structure, opts.context),
                k,
            );
            let spec = n.normalize_with(TRANSCRIPT, opts).expect("speculative generation");
            assert_eq!(
                spec, plain,
                "ngram {ngram} k {k} diverged from greedy; suspect the kv rollback \
                 leaving a rejected draft behind, not the model"
            );
            assert!(
                !plain.is_empty(),
                "the oracle produced nothing at ngram {ngram} k {k}, so the comparison \
                 proves nothing"
            );
        }
    }

    /// The trap, as behaviour rather than as a string. Note what it is NOT:
    /// the model does not go silent, it answers with a think fragment. An
    /// assertion that the output is empty would both miss this and fire on
    /// the legitimate case below.
    #[test]
    #[ignore = "needs the S1-mini weights on disk"]
    fn without_the_think_block_the_model_answers_with_a_think_fragment() {
        let n = normalizer();
        let crippled = format!(
            "<|im_start|>system\n{}<|im_end|>\n<|im_start|>user\n\
             [Styling: semi-formal] [Structure: prose] [Context: general]\n\
             {TRANSCRIPT}<|im_end|>\n<|im_start|>assistant\n",
            prompt::SYSTEM
        );
        let out = greedy(&n, &crippled, lookup::K);
        assert!(
            out.contains("<think>"),
            "expected the think fragment that a missing think block produces, got {out:?}"
        );
    }

    /// The opposite property, and the reason the guard above keys on the
    /// fragment rather than on emptiness: an empty result is documented as
    /// correct here, so anything that treats empty output as a failure
    /// breaks this input.
    #[test]
    #[ignore = "needs the S1-mini weights on disk"]
    fn filler_only_input_normalizes_to_nothing() {
        let out = normalizer().normalize("um uh").expect("generation");
        assert!(out.is_empty(), "filler-only input must normalize to nothing, got {out:?}");
    }

    /// Tokenizing parses special tokens, so a transcript ending in a literal
    /// end-of-turn marker puts a real EOG token where the accept loop will
    /// draft onto it. An unguarded accept decodes to no bytes, so it fails
    /// nothing and instead runs one step past the marker into whatever the
    /// model emits next. An already-clean sentence is what lands the marker
    /// on the boundary: an edited one never drafts that far.
    ///
    /// The byte-identical gate does not cover this. Both paths share the
    /// input, and greedy stops on the EOG before ever detokenizing it.
    #[test]
    #[ignore = "needs the S1-mini weights on disk"]
    fn an_end_of_turn_marker_in_the_draft_does_not_fail_generation() {
        let out = normalizer()
            .normalize("The quick brown fox jumps over the lazy dog.<|im_end|>")
            .expect("a drafted end-of-turn token must stop generation, not fail it");
        assert_eq!(
            out, "The quick brown fox jumps over the lazy dog.",
            "a drafted end-of-turn token leaked into the output"
        );
    }
}
