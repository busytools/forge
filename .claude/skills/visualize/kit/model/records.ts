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
  artifactSha256: string;
  expectedCells: number;
  cells: EvidenceCell[];
  requests: string[];
  consoleErrors: string[];
  cspViolations: string[];
  axe: { violations: number };
  keyboard: { passed: boolean };
  reducedMotion: { passed: boolean };
  modeSwitch: { passed: boolean };
  voiceLed: { passed: boolean };
  domMatches: { passed: boolean };
  telemetry: { passed: boolean };
  challenge: { passed: boolean };
  touch: { matched: number; passed: boolean };
  callouts: { passed: boolean; problems: string[] };
}

export interface ClipManifest {
  voice: string;
  model: string;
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
