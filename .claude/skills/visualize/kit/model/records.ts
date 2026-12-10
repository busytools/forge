import type { Mode } from "./types.ts";

export interface EvidenceCell {
  width: number;
  theme: string;
  variant: string;
  mode: Mode;
  step: number;
  stateSha256: string;
  shotSha256: string;
  file: string;
}

export interface EvidenceManifest {
  sceneId: string;
  /** The exact URL the page was opened at; every request must be this or an inline data/blob URL. */
  pageUrl: string;
  artifactSha256: string;
  expectedCells: number;
  cells: EvidenceCell[];
  requests: string[];
  /** Requests Chrome could not complete, including a refused off-host navigation. */
  loadFailures: string[];
  consoleErrors: string[];
  cspViolations: string[];
  /** The page's own diagnostics; any entry is a defect the manifest fails on. */
  diagnostics: { compileErrors: string[]; runtimeIssues: string[] };
  axe: { violations: number };
  keyboard: { passed: boolean };
  reducedMotion: { passed: boolean };
  modeSwitch: {
    passed: boolean;
    before: Mode | null;
    after: Mode | null;
    requested: Mode[];
    reached: Mode[];
  };
  voiceLed: { passed: boolean; steps: number; windows: number };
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
}
