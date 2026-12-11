/**
 * Voice: one clip manifest for an explanation root.
 *
 *   node voice/voice.ts <root>
 *
 * Every step and variant's narration goes through the root's lexicon and the
 * spoken normalizer, Kokoro speaks it, and the clips are written to
 * <root>/voice.json as a ClipManifest the build embeds. The rendered steps
 * come from <root>/dist/<sceneId>.rendered.json when a build has written
 * one, and from the root's explanation.ts otherwise, so the voice can run
 * before the first build.
 */
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import type { GenerateOptions } from "kokoro-js";
import type { ClipManifest, ModelFile } from "../kit/model/records.ts";
import { renderExplanation } from "../kit/model/resolve.ts";
import { spokenText } from "../kit/model/spoken.ts";
import type { Explanation, Rendered } from "../kit/model/types.ts";
import { loadLexicon, wrongLexicon, type Lexicon } from "./lexicon.ts";

type Voice = NonNullable<GenerateOptions["voice"]>;
type Kokoro = import("kokoro-js").KokoroTTS;

export const MODEL_ID = "onnx-community/Kokoro-82M-v1.0-ONNX";
export const VOICE: Voice = "af_heart";
export const SPEED = 0.95;

/** The model files the quantized Kokoro load reads from the local cache. */
export const MODEL_FILES = [
  "config.json",
  "tokenizer_config.json",
  "tokenizer.json",
  "onnx/model_quantized.onnx",
] as const;

export interface ModelIdentity {
  revision: string;
  modelFiles: ModelFile[];
}

export interface SynthClip {
  durationMs: number;
  type: string;
  audio: string;
}

export interface SynthSource {
  synthesize(spoken: string, tag: string): Promise<SynthClip>;
}

export function sha256(text: string | Buffer): string {
  return createHash("sha256").update(text).digest("hex");
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/**
 * The Hugging Face model API answers the commit that `main` currently points
 * at. A blank or missing `sha` is a named problem: a revision cannot be pinned
 * from it, and the voice manifest would claim a provenance it does not have.
 */
export function parseHubRevision(value: unknown, modelId: string = MODEL_ID): string {
  if (!isRecord(value) || typeof value["sha"] !== "string" || value["sha"].length === 0) {
    throw new Error(`voice: the Hugging Face API returned no commit for ${modelId}`);
  }
  return value["sha"];
}

/** Resolve the model repo's current main commit before anything is loaded. */
export async function resolveRevision(
  modelId: string,
  fetchFn: typeof fetch = globalThis.fetch,
): Promise<string> {
  const response = await fetchFn(`https://huggingface.co/api/models/${modelId}`, {
    headers: { accept: "application/json" },
  });
  if (!response.ok) {
    throw new Error(`voice: the Hugging Face API answered ${response.status} for ${modelId}`);
  }
  return parseHubRevision(await response.json(), modelId);
}

/** sha256 one model file; a missing file is a named problem, never a blank hash. */
export function hashFile(path: string): string {
  if (!existsSync(path)) throw new Error(`voice: the model file ${path} does not exist`);
  return sha256(readFileSync(path));
}

/**
 * The hashes of the files the quantized load reads, relative to the model
 * cache root. A pinned revision caches under `<model>/<revision>/`, so the
 * recorded path carries both and binds the clips to the exact weights.
 */
export function modelFileHashes(cacheDir: string, modelId: string, revision: string): ModelFile[] {
  const root = join(cacheDir, modelId, revision);
  const files: ModelFile[] = [];
  for (const relative of MODEL_FILES) {
    const path = join(root, relative);
    if (!existsSync(path)) {
      throw new Error(`voice: the model cache has no ${relative} under ${root}`);
    }
    files.push({ path: `${modelId}/${revision}/${relative}`, sha256: hashFile(path) });
  }
  return files;
}

/**
 * Load Kokoro the way `KokoroTTS.from_pretrained` does, but with the revision
 * passed through: kokoro-js drops extra options, so the two underlying
 * transformers.js loaders are called directly and the TTS is constructed.
 */
async function loadKokoro(
  revision: string,
): Promise<{ tts: Kokoro; cacheDir: string }> {
  const transformers = await import("@huggingface/transformers");
  const cacheDir = transformers.env.cacheDir;
  if (typeof cacheDir !== "string" || cacheDir.length === 0) {
    throw new Error("voice: transformers.js has no filesystem cache; the model hashes cannot be recorded");
  }
  const model = await transformers.StyleTextToSpeech2Model.from_pretrained(MODEL_ID, {
    dtype: "q8",
    device: "cpu",
    revision,
  });
  const tokenizer = await transformers.AutoTokenizer.from_pretrained(MODEL_ID, { revision });
  const { KokoroTTS } = await import("kokoro-js");
  return { tts: new KokoroTTS(model, tokenizer), cacheDir };
}

/**
 * The source's clip padding: 0.15 s of lead silence, 0.35 s of tail silence,
 * and a 20 ms fade at each end of the speech so the clip does not click.
 */
export function padClip(samples: Float32Array, rate: number): Float32Array {
  const lead = Math.round(0.15 * rate);
  const tail = Math.round(0.35 * rate);
  const fade = Math.min(Math.round(0.02 * rate), Math.floor(samples.length / 2));
  const padded = new Float32Array(lead + samples.length + tail);
  padded.set(samples, lead);
  for (let i = 0; i < fade; i += 1) {
    const gain = i / fade;
    padded[lead + i] = (padded[lead + i] ?? 0) * gain;
    padded[lead + samples.length - 1 - i] = (padded[lead + samples.length - 1 - i] ?? 0) * gain;
  }
  return padded;
}

export function clipDurationMs(samples: Float32Array, rate: number): number {
  return Math.round((samples.length / rate) * 1000);
}

/** The source's WAV writer: 16-bit mono PCM with a 44-byte header. */
export function encodeWav(samples: Float32Array, rate: number): Buffer {
  const wav = Buffer.alloc(44 + samples.length * 2);
  wav.write("RIFF", 0);
  wav.writeUInt32LE(36 + samples.length * 2, 4);
  wav.write("WAVEfmt ", 8);
  wav.writeUInt32LE(16, 16);
  wav.writeUInt16LE(1, 20);
  wav.writeUInt16LE(1, 22);
  wav.writeUInt32LE(rate, 24);
  wav.writeUInt32LE(rate * 2, 28);
  wav.writeUInt16LE(2, 32);
  wav.writeUInt16LE(16, 34);
  wav.write("data", 36);
  wav.writeUInt32LE(samples.length * 2, 40);
  for (let i = 0; i < samples.length; i += 1) {
    const clamped = Math.max(-32768, Math.min(32767, Math.round((samples[i] ?? 0) * 32767)));
    wav.writeInt16LE(clamped, 44 + i * 2);
  }
  return wav;
}

interface EncodedClip {
  encoded: Buffer;
  type: string;
}

/**
 * AAC in an m4a container when ffmpeg is on PATH, the WAV bytes otherwise.
 * A temp file is used because ffmpeg reads and writes paths, not pipes.
 */
export function encodeM4a(wav: Buffer, tag: string): EncodedClip {
  const safeTag = tag.replace(/[^A-Za-z0-9_.-]/g, "_");
  const base = join(tmpdir(), `visualize-voice-${process.pid}-${Date.now()}-${safeTag}`);
  const wavPath = `${base}.wav`;
  const m4aPath = `${base}.m4a`;
  try {
    writeFileSync(wavPath, wav);
    try {
      execFileSync(
        "ffmpeg",
        ["-y", "-loglevel", "error", "-i", wavPath, "-c:a", "aac", "-b:a", "64k", m4aPath],
        { stdio: "ignore" },
      );
      return { encoded: readFileSync(m4aPath), type: "audio/mp4" };
    } catch {
      return { encoded: wav, type: "audio/wav" };
    }
  } finally {
    rmSync(wavPath, { force: true });
    rmSync(m4aPath, { force: true });
  }
}

/**
 * Speak every rendered step for every variant. Clips with identical spoken
 * text are synthesized once and shared, as the source does. The manifest
 * records the hash of the exact spoken text so the build can prove the
 * clips match the lexicon it expects.
 */
export async function buildManifest(
  rendered: Rendered,
  lexicon: Lexicon,
  source: SynthSource,
  voice: string,
  model: string,
  identity?: ModelIdentity,
): Promise<ClipManifest> {
  const variants: ClipManifest["variants"] = {};
  for (const name of rendered.variants) variants[name] = [];
  const cache = new Map<string, SynthClip>();

  for (const step of rendered.steps) {
    const spoken = spokenText(step.texts.narration, lexicon);
    if (spoken.length === 0) {
      throw new Error(`voice: step ${step.step} variant ${step.variant} has empty spoken text`);
    }
    let clip = cache.get(spoken);
    if (clip === undefined) {
      clip = await source.synthesize(spoken, `${step.variant}-${step.step}`);
      cache.set(spoken, clip);
    }
    const track = variants[step.variant];
    if (track === undefined) {
      throw new Error(`voice: rendered step names variant "${step.variant}" not in variants`);
    }
    track.push({
      step: step.step,
      textSha256: sha256(spoken),
      durationMs: clip.durationMs,
      type: clip.type,
      audio: clip.audio,
    });
  }

  for (const track of Object.values(variants)) track.sort((a, b) => a.step - b.step);
  if (identity === undefined) return { voice, model, variants };
  return { voice, model, revision: identity.revision, modelFiles: identity.modelFiles, variants };
}

function isExplanation(value: unknown): value is Explanation {
  if (typeof value !== "object" || value === null) return false;
  const candidate = value as { simModel?: unknown; story?: unknown };
  return typeof candidate.simModel === "function" && typeof candidate.story === "object" && candidate.story !== null;
}

async function loadExplanation(root: string): Promise<Explanation> {
  const path = join(root, "explanation.ts");
  if (!existsSync(path)) throw new Error(`voice: ${path} does not exist`);
  const module = (await import(pathToFileURL(path).href)) as { default?: unknown };
  if (!isExplanation(module.default)) {
    throw new Error(`voice: ${path} must default-export an Explanation`);
  }
  return module.default;
}

/**
 * Narrow a parsed dist record once: the fields the voice reads are checked
 * here, so a hand-edited `<sceneId>.rendered.json` fails naming the path and
 * the missing field rather than a TypeError from a later dereference.
 */
export function parseRendered(value: unknown, path: string): Rendered {
  const bad = (what: string): Error => new Error(`voice: ${path} is not a rendered record: ${what}`);
  if (!isRecord(value)) throw bad("the record is not an object");
  const steps = value["steps"];
  if (!Array.isArray(steps)) throw bad("steps is not an array");
  const variants = value["variants"];
  if (!Array.isArray(variants) || !variants.every((entry) => typeof entry === "string")) {
    throw bad("variants is not an array of strings");
  }
  steps.forEach((entry, index) => {
    if (!isRecord(entry)) throw bad(`step ${index} is not an object`);
    if (typeof entry["step"] !== "number" || !Number.isFinite(entry["step"])) {
      throw bad(`step ${index} has no step number`);
    }
    if (typeof entry["variant"] !== "string") throw bad(`step ${index} has no variant name`);
    if (!isRecord(entry["params"])) throw bad(`step ${index} params is not an object`);
    if (!isRecord(entry["sim"])) throw bad(`step ${index} sim is not an object`);
    const texts = entry["texts"];
    if (!isRecord(texts)) throw bad(`step ${index} texts is not an object`);
    // The voice reads this field first; a record missing it must fail here
    // with the step and the field named, not inside the lexicon pass.
    if (typeof texts["narration"] !== "string") {
      throw bad(`step ${index} texts has no narration string`);
    }
    if (typeof entry["slotCount"] !== "number") throw bad(`step ${index} slotCount is not a number`);
  });
  return value as unknown as Rendered;
}

export async function loadRendered(root: string): Promise<Rendered> {
  const explanation = await loadExplanation(root);
  const path = join(root, "dist", `${explanation.story.sceneId}.rendered.json`);
  if (!existsSync(path)) return renderExplanation(explanation);
  let parsed: unknown;
  try {
    parsed = JSON.parse(readFileSync(path, "utf8"));
  } catch (error) {
    const reason = error instanceof Error ? error.message : String(error);
    throw new Error(`voice: ${path} is not valid JSON (${reason})`);
  }
  return parseRendered(parsed, path);
}

function kokoroSource(tts: Kokoro, voice: Voice, speed: number): SynthSource {
  return {
    async synthesize(spoken, tag) {
      const generated = await tts.generate(spoken, { voice, speed });
      const rate = generated.sampling_rate;
      const padded = padClip(generated.audio, rate);
      const { encoded, type } = encodeM4a(encodeWav(padded, rate), tag);
      const clip: SynthClip = { durationMs: clipDurationMs(padded, rate), type, audio: encoded.toString("base64") };
      console.log(`voice: ${tag} -> ${(clip.durationMs / 1000).toFixed(1)}s (${clip.type})`);
      return clip;
    },
  };
}

function libraryVersion(): string {
  const require = createRequire(import.meta.url);
  const entry = require.resolve("kokoro-js");
  const parsed: unknown = JSON.parse(readFileSync(join(dirname(entry), "..", "package.json"), "utf8"));
  const version = (parsed as { version?: unknown }).version;
  return typeof version === "string" ? version : "unknown";
}

export async function runVoice(root: string): Promise<ClipManifest> {
  const absRoot = resolve(root);
  const rendered = await loadRendered(absRoot);
  const loaded = loadLexicon(absRoot);
  const lexicon = process.env["VIZ_FAULT"] === "lexicon" ? wrongLexicon(loaded) : loaded;

  const revision = await resolveRevision(MODEL_ID);
  const { tts, cacheDir } = await loadKokoro(revision);
  const modelFiles = modelFileHashes(cacheDir, MODEL_ID, revision);
  const model = `${MODEL_ID}@${revision} (kokoro-js ${libraryVersion()})`;
  const manifest = await buildManifest(
    rendered,
    lexicon,
    kokoroSource(tts, VOICE, SPEED),
    VOICE,
    model,
    { revision, modelFiles },
  );

  const out = join(absRoot, "voice.json");
  writeFileSync(out, JSON.stringify(manifest));
  const clips = Object.values(manifest.variants).reduce((total, track) => total + track.length, 0);
  const variantCount = Object.keys(manifest.variants).length;
  console.log(
    `voice: wrote ${out} (${clips} clip${clips === 1 ? "" : "s"}, ${variantCount} variant${variantCount === 1 ? "" : "s"})`,
  );
  return manifest;
}

async function main(): Promise<void> {
  const root = process.argv[2];
  if (root === undefined) {
    console.error("Usage: node voice/voice.ts <root>");
    process.exitCode = 1;
    return;
  }
  await runVoice(root);
}

const isMain = process.argv[1] !== undefined && resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isMain) {
  main().catch((error: unknown) => {
    console.error(`voice: ${error instanceof Error ? (error.stack ?? error.message) : String(error)}`);
    process.exitCode = 1;
  });
}
