import type { Mode } from "./types.ts";

/**
 * The capture matrix the check fills: every width, theme, variant, mode and
 * step combination must have exactly one cell. The gate compares the declared
 * matrix with the build's own variants, modes and steps, so a manifest cannot
 * shrink the matrix it claims to have captured.
 */
export interface EvidenceMatrix {
  widths: number[];
  themes: string[];
  variants: string[];
  modes: Mode[];
  steps: number[];
}

export interface EvidenceCell {
  width: number;
  theme: string;
  variant: string;
  mode: Mode;
  step: number;
  stateSha256: string;
  shotSha256: string;
  file: string;
  /** How long the capture let the camera springs settle before the shot. */
  settleMs: number;
  /**
   * Content primitives the scene reported drawing in the cell's last frame;
   * null when the scene cannot say, which no cell may record.
   */
  drawn: number | null;
}

export interface EvidenceManifest {
  sceneId: string;
  /** The exact URL the page was opened at; every request must be this or an inline data/blob URL. */
  pageUrl: string;
  artifactSha256: string;
  expectedCells: number;
  /** The combinations the cells must fill exactly once. */
  matrix: EvidenceMatrix;
  cells: EvidenceCell[];
  requests: string[];
  /** Requests Chrome could not complete, including a refused off-host navigation. */
  loadFailures: string[];
  consoleErrors: string[];
  cspViolations: string[];
  /** The page's own CSP meta: it must be the exact policy in build/csp.ts. */
  csp: { policy: string; passed: boolean };
  /** The page's own diagnostics; any entry is a defect the manifest fails on. */
  diagnostics: { compileErrors: string[]; runtimeIssues: string[] };
  axe: { violations: number };
  keyboard: { passed: boolean };
  reducedMotion: {
    passed: boolean;
    /** Two stills at one step are the same frame. */
    still: boolean;
    /** A step whose drawing target differs moved the drawing. */
    stepChanged: boolean;
    /** The 1-based step the drawing was compared against, or null when no step targets a different drawing. */
    step: number | null;
    /** Whether the page exposed its applied reveal/camera and the check compared them. */
    exposed: boolean;
  };
  modeSwitch: {
    passed: boolean;
    before: Mode | null;
    after: Mode | null;
    requested: Mode[];
    reached: Mode[];
  };
  /** Every cell read back the requested theme, variant, mode and step. */
  stateMatches: { passed: boolean; cells: number };
  voiceLed: { passed: boolean; steps: number; windows: number; links: number };
  domMatches: { passed: boolean; cells: number };
  telemetry: { passed: boolean };
  challenge: { passed: boolean; steps: number; reachable: number };
  touch: { matched: number; passed: boolean };
  callouts: { passed: boolean; problems: string[] };
}

export interface ModelFile {
  /** Path relative to the model cache root. */
  path: string;
  sha256: string;
}

export interface ClipManifest {
  voice: string;
  model: string;
  /** The Hugging Face revision the TTS model was loaded at. */
  revision?: string;
  /** sha256 of each model file as it sits in the local model cache. */
  modelFiles?: ModelFile[];
  variants: Record<
    string,
    {
      step: number;
      textSha256: string;
      durationMs: number;
      type: string;
      audio: string;
    }[]
  >;
}

/**
 * The exact weights and voice the clips were made with. The final build
 * refuses a voice manifest that does not carry it, the verifier records it,
 * and the gate compares the record with the voice.json in the root.
 */
export interface VoiceIdentity {
  voice: string;
  model: string;
  revision: string;
  modelFiles: ModelFile[];
}

export interface Verdict {
  status: "pass" | "fail";
  summary: string;
  findings: { id: string; text: string; fixed: boolean; response?: string }[];
}

export interface ReviewRecord {
  sceneId: string;
  modelSha256: string;
  storySha256: string;
  renderedSha256: string;
  artifactSha256: string;
  evidenceSha256: string;
  shots: { file: string; sha256: string }[];
  verdict: Verdict;
  builder: { agent: string };
  verifier: { agent: string; report: string; reportSha256: string; artifactSha256: string };
  /**
   * The voice identity the verifier read from voice.json. Optional in the
   * type because the audit's reader ignores it; the gate requires the block
   * in the record and compares it with the root's voice.json.
   */
  voice?: VoiceIdentity;
}
