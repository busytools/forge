//! Prompt-lookup speculative decoding.
//!
//! A normalized transcript is nearly its input, so the input is already a
//! good draft of the output. Guess the next `K` tokens by finding where the
//! text just emitted last appeared in the input, validate the whole guess
//! in one batched decode, keep the longest prefix the model agrees with,
//! and drop the KV entries behind the rest.
//!
//! Reading tokens is near-free next to generating them, so checking `K`
//! guesses costs about what generating one does and every correct guess is
//! free. Acceptance FALLS as `K` rises while wall-clock keeps improving,
//! because the longer accepted runs outweigh the wasted drafts: tune this
//! on wall-clock, never on the acceptance rate.

use llama_cpp_2::model::LlamaModel;
use llama_cpp_2::sampling::LlamaSampler;
use llama_cpp_2::token::LlamaToken;

use super::{Generated, NormalizeError, Session, decode_piece};

/// Match width. Two beats one decisively; three gains nothing.
pub const NGRAM: usize = 2;

/// Draft length, chosen on wall-clock. Acceptance FALLS as this rises while
/// wall-clock keeps improving, so it is not tuned on the acceptance rate.
pub const K: usize = 64;

/// The tokens following the most recent occurrence of `generated`'s last
/// `ngram` tokens within `source`, capped at `k`.
///
/// Most recent rather than first: the nearest match is the better predictor
/// when a phrase repeats.
pub fn draft<'a>(
    source: &'a [LlamaToken],
    generated: &[LlamaToken],
    ngram: usize,
    k: usize,
) -> &'a [LlamaToken] {
    if ngram == 0 || generated.len() < ngram || source.len() <= ngram {
        return &[];
    }
    let tail = &generated[generated.len() - ngram..];
    for start in (0..=source.len() - ngram).rev() {
        if &source[start..start + ngram] == tail {
            let from = start + ngram;
            let to = (from + k).min(source.len());
            if from < to {
                return &source[from..to];
            }
        }
    }
    &[]
}

/// Greedy generation, speculating from `source`.
///
/// `ctx` must already hold the decoded prompt, and `start` is the position
/// the next token occupies. The returned [`Generated::hit_budget`] says
/// whether the ceiling stopped generation, so the caller can tell a cut
/// output from a finished one rather than inferring it from a log line.
pub fn generate(
    model: &LlamaModel,
    session: &mut Session<'_>,
    source: &[LlamaToken],
    ngram: usize,
    k: usize,
) -> Result<Generated, NormalizeError> {
    let Session { ctx, batch, start, budget } = session;
    let (start, budget) = (*start, *budget);
    let mut sampler = LlamaSampler::greedy();
    let vocab = model.vocab();
    let mut decoder = encoding_rs::UTF_8.new_decoder();
    let mut out = String::new();
    let mut emitted: Vec<LlamaToken> = Vec::new();
    let mut pos = start;
    let mut current = sampler.sample(ctx, batch.n_tokens() - 1);

    while emitted.len() < budget {
        if vocab.is_eog(current) {
            break;
        }
        sampler.accept(current);
        out.push_str(&decode_piece(&mut decoder, &vocab.token_to_piece(current, false, None)));
        emitted.push(current);

        let guess = draft(source, &emitted, ngram, k);

        // The confirmed token plus the entire draft in one decode. Every
        // position asks for logits, so one pass validates every guess.
        batch.clear();
        batch.add(current, pos, &[0], true)?;
        for (i, token) in guess.iter().enumerate() {
            let offset = i32::try_from(i).unwrap_or(i32::MAX);
            batch.add(*token, pos + 1 + offset, &[0], true)?;
        }
        ctx.decode(batch)?;

        // Sampling at index i gives the token following position pos + i.
        let mut taken = 0usize;
        let mut next = sampler.sample(ctx, 0);
        // Tokenizing parses special tokens, so a transcript containing a
        // literal end-of-turn marker puts a real EOG token in the draft.
        // Accepting one decodes to no bytes and keeps the loop running, so
        // whatever the model emits next lands in the output.
        while taken < guess.len()
            && next == guess[taken]
            && !vocab.is_eog(next)
            && emitted.len() < budget
        {
            sampler.accept(next);
            out.push_str(&decode_piece(&mut decoder, &vocab.token_to_piece(next, false, None)));
            emitted.push(next);
            taken += 1;
            next = sampler.sample(ctx, i32::try_from(taken).unwrap_or(i32::MAX));
        }

        // Positions from pos+1+taken onwards hold drafts the model refused.
        // Leaving them attends over tokens that were never emitted, which
        // is the one error that makes this diverge from plain greedy.
        if taken < guess.len() {
            let first_stale = u32::try_from(pos + 1)
                .unwrap_or(u32::MAX)
                .saturating_add(u32::try_from(taken).unwrap_or(u32::MAX));
            ctx.kv_cache_seq_rm(0, Some(first_stale), None)?;
        }

        pos += 1 + i32::try_from(taken).unwrap_or(i32::MAX);
        current = next;
    }

    // Stopping here rather than on an end-of-generation token means the text
    // is cut off mid-sentence. The fact travels to the caller, which decides
    // what a cut chunk means for the take.
    Ok(Generated {
        text: out,
        hit_budget: stopped_at_budget(emitted.len(), budget, vocab.is_eog(current)),
    })
}

/// Whether the output budget, not the model, ended generation.
///
/// Reaching the ceiling together with an end-of-generation token is a
/// natural finish: the loop would have stopped there anyway. Only a
/// ceiling without that token cut the text.
fn stopped_at_budget(emitted: usize, budget: usize, next_is_eog: bool) -> bool {
    emitted >= budget && !next_is_eog
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(ids: &[i32]) -> Vec<LlamaToken> {
        ids.iter().copied().map(LlamaToken).collect()
    }

    /// A forward search would return the continuation of the FIRST match,
    /// which is the wrong one and the cheaper thing to write by accident.
    #[test]
    fn drafts_from_the_most_recent_match() {
        let source = tokens(&[1, 2, 99, 1, 2, 42, 43]);
        let generated = tokens(&[7, 1, 2]);
        assert_eq!(
            draft(&source, &generated, 2, 4),
            tokens(&[42, 43]).as_slice(),
            "draft did not continue from the last occurrence of the tail"
        );
    }

    #[test]
    fn draft_is_capped_at_k() {
        let source = tokens(&[1, 2, 3, 4, 5, 6]);
        let generated = tokens(&[1, 2]);
        assert_eq!(
            draft(&source, &generated, 2, 2),
            tokens(&[3, 4]).as_slice(),
            "draft exceeded k tokens"
        );
    }

    /// Nothing to speculate from is the common case on the first token, and
    /// it has to be empty rather than a panic on an underflowed range.
    #[test]
    fn no_draft_without_a_match() {
        let source = tokens(&[1, 2, 3]);
        assert!(
            draft(&source, &tokens(&[8, 9]), 2, 4).is_empty(),
            "drafted from a tail that does not occur in the source"
        );
        assert!(
            draft(&source, &tokens(&[1]), 2, 4).is_empty(),
            "drafted from fewer generated tokens than the ngram width"
        );
    }

    /// The ceiling and a natural finish are different outcomes even when
    /// they coincide. A generation that reaches the ceiling with an
    /// end-of-generation token next finished naturally, and calling it cut
    /// would put its raw text back for no reason.
    #[test]
    fn an_end_of_generation_token_at_the_ceiling_is_not_a_budget_cut() {
        assert!(
            !stopped_at_budget(10, 10, true),
            "reaching the ceiling with an end token is a natural finish"
        );
        assert!(
            stopped_at_budget(10, 10, false),
            "reaching the ceiling with something else next is a cut"
        );
        assert!(!stopped_at_budget(9, 10, false), "under the ceiling is never a budget stop");
    }

    /// Both are documented as public ways to turn speculation off, so both
    /// need to actually return nothing.
    ///
    /// `ngram = 0` does not fail loudly without its guard: the tail becomes
    /// an empty slice, an empty slice matches at every position, and the
    /// function then drafts the source's last token on every step forever.
    /// That surfaces as wasted work and nonsense drafts, which reads as a
    /// model-quality problem rather than an off-by-one.
    #[test]
    fn zero_turns_speculation_off() {
        let source = tokens(&[1, 2, 3, 4, 5]);
        let generated = tokens(&[1, 2]);
        let by_ngram = draft(&source, &generated, 0, 4);
        assert!(by_ngram.is_empty(), "ngram = 0 drafted {by_ngram:?}");
        let by_k = draft(&source, &generated, 2, 0);
        assert!(by_k.is_empty(), "k = 0 drafted {by_k:?}");
    }
}

/// The budget flag through the real generation loop, not only the pure
/// predicate: a shrunk session budget forces the ceiling, and an
/// untouched one finishes on the model's own token.
#[cfg(test)]
mod tests_against_the_model {
    use super::*;
    use crate::ModelSpec;
    use crate::normalize::{NormalizeOptions, Normalizer, prompt};

    const TRANSCRIPT: &str = "so um i was looking at the the gg uf loader and like i think it needs \
                              the file to be fully written before we read it";

    fn normalizer() -> Normalizer {
        let path = dirs::cache_dir()
            .map(|dir| dir.join("forge-dictate").join(ModelSpec::s1_mini_f16().file))
            .expect("a cache directory is required to locate the weights");
        Normalizer::load(&path).expect("weights must load; run prepare() first")
    }

    fn session(normalizer: &Normalizer) -> Session<'_> {
        let prompt = prompt::for_options(TRANSCRIPT, NormalizeOptions::default());
        normalizer.session(&prompt, K).expect("the prompt decodes")
    }

    #[test]
    #[ignore = "needs the S1-mini weights on disk"]
    fn a_budget_under_the_answer_sets_hit_budget() {
        let normalizer = normalizer();
        let mut session = session(&normalizer);
        session.budget = 2;
        let source = normalizer.model.vocab().tokenize(TRANSCRIPT.as_bytes(), false, true);
        let out = generate(&normalizer.model, &mut session, &source, NGRAM, K)
            .expect("generation must answer");
        assert!(out.hit_budget, "a two-token budget stopped this generation, got {:?}", out.text);
    }

    #[test]
    #[ignore = "needs the S1-mini weights on disk"]
    fn a_natural_finish_does_not_set_hit_budget() {
        let normalizer = normalizer();
        let mut session = session(&normalizer);
        let source = normalizer.model.vocab().tokenize(TRANSCRIPT.as_bytes(), false, true);
        let out = generate(&normalizer.model, &mut session, &source, NGRAM, K)
            .expect("generation must answer");
        assert!(!out.hit_budget, "the model ended on its own token, not the ceiling");
    }
}
