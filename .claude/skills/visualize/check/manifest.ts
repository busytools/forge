import { CSP_POLICY } from "../build/csp.ts";
import type { EvidenceCell, EvidenceManifest, EvidenceMatrix } from "../kit/model/records.ts";
import type { Mode } from "../kit/model/types.ts";

/** The two widths every evidence matrix covers. */
export const EVIDENCE_WIDTHS: readonly number[] = [1600, 430];

/** The two themes every evidence matrix covers. */
export const EVIDENCE_THEMES: readonly string[] = ["light", "dark"];

/**
 * The settle wait a cell's capture must have taken before its shot. The
 * camera springs run for roughly a second; a cell recorded much sooner holds
 * a mid-flight frame and mid-flight callout geometry.
 */
export const MIN_CELL_SETTLE_MS = 500;

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function isMode(value: unknown): value is Mode {
  return value === "2d" || value === "3d";
}

/**
 * Narrow a parsed evidence.json once: every field the gate reads is checked
 * for its type, and a malformed manifest comes back as named `evidence:`
 * problems instead of a TypeError from a later dereference.
 */
export function narrowEvidence(value: unknown): EvidenceManifest | string[] {
  if (!isRecord(value)) return ["evidence: evidence.json is not a record object"];
  const problems: string[] = [];
  const text = (field: string): string => {
    const entry = value[field];
    if (typeof entry === "string" && entry.length > 0) return entry;
    problems.push(`evidence: evidence.json has no "${field}" string`);
    return "";
  };
  const optionalText = (field: string): string => {
    const entry = value[field];
    if (typeof entry === "string") return entry;
    problems.push(`evidence: evidence.json has no "${field}" string`);
    return "";
  };
  const count = (field: string): number => {
    const entry = value[field];
    if (typeof entry === "number" && Number.isFinite(entry)) return entry;
    problems.push(`evidence: evidence.json has no "${field}" number`);
    return 0;
  };
  const strings = (field: string): string[] => {
    const entry = value[field];
    if (!Array.isArray(entry) || !entry.every((item) => typeof item === "string")) {
      problems.push(`evidence: evidence.json has no "${field}" string array`);
      return [];
    }
    return [...entry];
  };
  const object = (field: string): Record<string, unknown> | null => {
    const entry = value[field];
    if (!isRecord(entry)) {
      problems.push(`evidence: evidence.json has no "${field}" object`);
      return null;
    }
    return entry;
  };
  const flag = (parent: Record<string, unknown> | null, field: string): boolean => {
    if (parent === null) return false;
    const entry = parent[field];
    if (typeof entry === "boolean") return entry;
    problems.push(`evidence: evidence.json has no "${field}" boolean`);
    return false;
  };
  const sceneId = text("sceneId");
  const pageUrl = optionalText("pageUrl");
  const artifactSha256 = text("artifactSha256");
  const expectedCells = count("expectedCells");

  const matrixValue = object("matrix");
  const matrix: EvidenceMatrix = { widths: [], themes: [], variants: [], modes: [], steps: [] };
  if (matrixValue !== null) {
    matrix.widths = numberListOf(matrixValue, "widths", problems);
    matrix.themes = stringListOf(matrixValue, "themes", problems);
    matrix.variants = stringListOf(matrixValue, "variants", problems);
    matrix.modes = modeListOf(matrixValue, "modes", problems);
    matrix.steps = numberListOf(matrixValue, "steps", problems);
  }

  const cells: EvidenceCell[] = [];
  const cellsValue = value["cells"];
  if (!Array.isArray(cellsValue)) {
    problems.push('evidence: evidence.json has no "cells" array');
  } else {
    cellsValue.forEach((cellValue, index) => {
      if (!isRecord(cellValue)) {
        problems.push(`evidence: evidence.json cell ${index} is not an object`);
        return;
      }
      const width = cellValue["width"];
      const theme = cellValue["theme"];
      const variant = cellValue["variant"];
      const mode = cellValue["mode"];
      const step = cellValue["step"];
      const stateSha256 = cellValue["stateSha256"];
      const shotSha256 = cellValue["shotSha256"];
      const file = cellValue["file"];
      const settleMs = cellValue["settleMs"];
      // A missing or non-numeric `drawn` narrows to null, the scene's
      // "cannot report" state, so the verify pass names it distinctly from a
      // scene that reported drawing zero.
      const drawn = cellValue["drawn"];
      const drawnCount =
        typeof drawn === "number" && Number.isFinite(drawn) ? drawn : null;
      const invalid =
        typeof width !== "number" ||
        !Number.isFinite(width) ||
        typeof theme !== "string" ||
        theme.length === 0 ||
        typeof variant !== "string" ||
        variant.length === 0 ||
        !isMode(mode) ||
        typeof step !== "number" ||
        !Number.isFinite(step) ||
        typeof stateSha256 !== "string" ||
        stateSha256.length === 0 ||
        typeof shotSha256 !== "string" ||
        shotSha256.length === 0 ||
        typeof file !== "string" ||
        file.length === 0 ||
        typeof settleMs !== "number" ||
        !Number.isFinite(settleMs);
      if (invalid) {
        problems.push(`evidence: evidence.json cell ${index} is missing a typed field`);
        return;
      }
      cells.push({
        width,
        theme,
        variant,
        mode,
        step,
        stateSha256,
        shotSha256,
        file,
        settleMs,
        drawn: drawnCount,
      });
    });
  }

  const requests = strings("requests");
  const loadFailures = strings("loadFailures");
  const consoleErrors = strings("consoleErrors");
  const cspViolations = strings("cspViolations");

  const cspValue = object("csp");
  let csp: EvidenceManifest["csp"] = { policy: "", passed: false };
  if (cspValue !== null) {
    const policy = cspValue["policy"];
    const passed = cspValue["passed"];
    if (typeof policy !== "string") {
      problems.push('evidence: evidence.json has no "csp.policy" string');
    }
    if (typeof passed !== "boolean") {
      problems.push('evidence: evidence.json has no "csp.passed" boolean');
    }
    csp = {
      policy: typeof policy === "string" ? policy : "",
      passed: typeof passed === "boolean" ? passed : false,
    };
  }

  const diagnosticsValue = object("diagnostics");
  const diagnostics = { compileErrors: [] as string[], runtimeIssues: [] as string[] };
  if (diagnosticsValue !== null) {
    diagnostics.compileErrors = stringListOf(diagnosticsValue, "compileErrors", problems);
    diagnostics.runtimeIssues = stringListOf(diagnosticsValue, "runtimeIssues", problems);
  }

  const axeValue = object("axe");
  let axe = { violations: 0 };
  if (axeValue !== null) {
    const violations = axeValue["violations"];
    if (typeof violations !== "number" || !Number.isFinite(violations)) {
      problems.push('evidence: evidence.json has no "axe.violations" number');
    } else {
      axe = { violations };
    }
  }

  const keyboardValue = object("keyboard");
  const keyboard = { passed: flag(keyboardValue, "passed") };

  const reducedValue = object("reducedMotion");
  let reducedMotion: EvidenceManifest["reducedMotion"] = {
    passed: false,
    still: false,
    stepChanged: false,
    step: null,
    exposed: false,
  };
  if (reducedValue !== null) {
    const step = reducedValue["step"];
    const stepOk = step === null || (typeof step === "number" && Number.isFinite(step));
    if (!stepOk) {
      problems.push('evidence: evidence.json has no "reducedMotion.step" number or null');
    }
    reducedMotion = {
      passed: flag(reducedValue, "passed"),
      still: flag(reducedValue, "still"),
      stepChanged: flag(reducedValue, "stepChanged"),
      step: stepOk && typeof step === "number" ? step : null,
      exposed: flag(reducedValue, "exposed"),
    };
  }

  const modeValue = object("modeSwitch");
  let modeSwitch: EvidenceManifest["modeSwitch"] = {
    passed: false,
    before: null,
    after: null,
    requested: [],
    reached: [],
  };
  if (modeValue !== null) {
    const mode = (field: string): Mode | null => {
      const entry = modeValue[field];
      if (entry === null || entry === undefined) return null;
      if (isMode(entry)) return entry;
      problems.push(`evidence: evidence.json has no "${field}" 2d/3d mode or null`);
      return null;
    };
    modeSwitch = {
      passed: flag(modeValue, "passed"),
      before: mode("before"),
      after: mode("after"),
      requested: modeListOf(modeValue, "requested", problems),
      reached: modeListOf(modeValue, "reached", problems),
    };
  }

  const stateValue = object("stateMatches");
  const stateMatches = {
    passed: flag(stateValue, "passed"),
    cells: stateValue === null ? 0 : numberField(stateValue, "cells", problems),
  };

  const voiceValue = object("voiceLed");
  const voiceLed = {
    passed: flag(voiceValue, "passed"),
    steps: voiceValue === null ? 0 : numberField(voiceValue, "steps", problems),
    windows: voiceValue === null ? 0 : numberField(voiceValue, "windows", problems),
    links: voiceValue === null ? 0 : numberField(voiceValue, "links", problems),
  };

  const domValue = object("domMatches");
  const domMatches = {
    passed: flag(domValue, "passed"),
    cells: domValue === null ? 0 : numberField(domValue, "cells", problems),
  };

  const telemetryValue = object("telemetry");
  const telemetry = { passed: flag(telemetryValue, "passed") };

  const challengeValue = object("challenge");
  const challenge = {
    passed: flag(challengeValue, "passed"),
    steps: challengeValue === null ? 0 : numberField(challengeValue, "steps", problems),
    reachable: challengeValue === null ? 0 : numberField(challengeValue, "reachable", problems),
  };

  const touchValue = object("touch");
  const touch = {
    matched: touchValue === null ? 0 : numberField(touchValue, "matched", problems),
    passed: flag(touchValue, "passed"),
  };

  const calloutsValue = object("callouts");
  const callouts = {
    passed: flag(calloutsValue, "passed"),
    problems: calloutsValue === null ? [] : stringListOf(calloutsValue, "problems", problems),
  };

  if (problems.length > 0) return problems;
  return {
    sceneId,
    pageUrl,
    artifactSha256,
    expectedCells,
    matrix,
    cells,
    requests,
    loadFailures,
    consoleErrors,
    cspViolations,
    csp,
    diagnostics,
    axe,
    keyboard,
    reducedMotion,
    modeSwitch,
    stateMatches,
    voiceLed,
    domMatches,
    telemetry,
    challenge,
    touch,
    callouts,
  };
}

function numberField(
  parent: Record<string, unknown>,
  field: string,
  problems: string[],
): number {
  const entry = parent[field];
  if (typeof entry === "number" && Number.isFinite(entry)) return entry;
  problems.push(`evidence: evidence.json has no "${field}" number`);
  return 0;
}

function stringListOf(
  parent: Record<string, unknown>,
  field: string,
  problems: string[],
): string[] {
  const entry = parent[field];
  if (!Array.isArray(entry) || !entry.every((item) => typeof item === "string")) {
    problems.push(`evidence: evidence.json has no "${field}" string array`);
    return [];
  }
  return [...entry];
}

function numberListOf(
  parent: Record<string, unknown>,
  field: string,
  problems: string[],
): number[] {
  const entry = parent[field];
  if (
    !Array.isArray(entry) ||
    !entry.every((item) => typeof item === "number" && Number.isFinite(item))
  ) {
    problems.push(`evidence: evidence.json has no "${field}" number array`);
    return [];
  }
  return [...entry];
}

function modeListOf(
  parent: Record<string, unknown>,
  field: string,
  problems: string[],
): Mode[] {
  const entry = parent[field];
  if (!Array.isArray(entry) || !entry.every((item) => isMode(item))) {
    problems.push(`evidence: evidence.json has no "${field}" array of 2d/3d modes`);
    return [];
  }
  return [...entry];
}

function cellKey(cell: {
  width: number;
  theme: string;
  variant: string;
  mode: Mode;
  step: number;
}): string {
  return `${cell.width}|${cell.theme}|${cell.variant}|${cell.mode}|${cell.step}`;
}

/**
 * Verify an evidence manifest against the artifact and the expected matrix.
 * Every detector the check records is asserted here; the one-file rule is
 * that a request is either the page itself or an inline `data:`/`blob:` URL,
 * so a sibling asset can never stand in for an inlined one. The cells must
 * fill the declared matrix exactly once: a duplicated cell and a missing one
 * pass a bare count, so completeness and uniqueness are checked by key.
 */
export function verifyManifest(
  value: unknown,
  artifactSha256: string,
  expectedCells: number,
): string[] {
  const narrowed = narrowEvidence(value);
  if (Array.isArray(narrowed)) return narrowed;
  const manifest = narrowed;
  const problems: string[] = [];
  if (manifest.artifactSha256 !== artifactSha256) {
    problems.push("evidence: artifact hash does not match the built page");
  }
  if (manifest.expectedCells !== expectedCells) {
    problems.push(`evidence: expected ${expectedCells} cells, manifest says ${manifest.expectedCells}`);
  }
  if (manifest.cells.length !== manifest.expectedCells) {
    problems.push(
      `evidence: captured ${manifest.cells.length} of ${manifest.expectedCells} cells`,
    );
  }

  const matrix = manifest.matrix;
  const matrixLists: [string, (string | number)[]][] = [
    ["widths", matrix.widths],
    ["themes", matrix.themes],
    ["variants", matrix.variants],
    ["modes", matrix.modes],
    ["steps", matrix.steps],
  ];
  for (const [label, list] of matrixLists) {
    if (new Set(list).size !== list.length) {
      problems.push(`evidence: the matrix repeats a ${label} entry`);
    }
  }
  const product =
    matrix.widths.length *
    matrix.themes.length *
    matrix.variants.length *
    matrix.modes.length *
    matrix.steps.length;
  if (product !== manifest.expectedCells) {
    problems.push(
      `evidence: the matrix covers ${product} combinations, manifest says ${manifest.expectedCells}`,
    );
  }
  const expected = new Map<string, number>();
  for (const width of matrix.widths) {
    for (const theme of matrix.themes) {
      for (const variant of matrix.variants) {
        for (const mode of matrix.modes) {
          for (const step of matrix.steps) {
            expected.set(cellKey({ width, theme, variant, mode, step }), 0);
          }
        }
      }
    }
  }
  const seen = new Map<string, number>();
  for (const cell of manifest.cells) {
    const key = cellKey(cell);
    if (!expected.has(key)) {
      problems.push(`evidence: cell ${key} is outside the matrix`);
    }
    seen.set(key, (seen.get(key) ?? 0) + 1);
  }
  for (const [key, count] of seen) {
    if (count > 1) problems.push(`evidence: cell ${key} is duplicated`);
  }
  for (const key of expected.keys()) {
    if (!seen.has(key)) problems.push(`evidence: cell ${key} is missing`);
  }

  if (manifest.pageUrl.length === 0) {
    problems.push("evidence: the manifest records no page URL");
  }
  if (manifest.requests.length === 0) {
    problems.push("evidence: no requests were recorded, so the network assertion saw nothing");
  }
  for (const url of manifest.requests) {
    if (/^(data|blob):/.test(url)) continue;
    // A fragment on the page's own URL is a same-document navigation, not a
    // second file: the director rewrites the hash on every step.
    if (url === manifest.pageUrl || url.startsWith(`${manifest.pageUrl}#`)) continue;
    problems.push(`evidence: request outside the page: ${url}`);
  }
  for (const failure of manifest.loadFailures) {
    problems.push(`evidence: load failure ${failure}`);
  }
  for (const violation of manifest.cspViolations) {
    problems.push(`evidence: CSP violation ${violation}`);
  }
  for (const error of manifest.consoleErrors) {
    problems.push(`evidence: console error ${error}`);
  }
  if (!manifest.csp.passed || manifest.csp.policy !== CSP_POLICY) {
    problems.push("evidence: the page's CSP meta is not the contract policy");
  }
  for (const error of manifest.diagnostics.compileErrors) {
    problems.push(`evidence: compile error ${error}`);
  }
  for (const issue of manifest.diagnostics.runtimeIssues) {
    problems.push(`evidence: runtime issue ${issue}`);
  }
  if (manifest.axe.violations > 0) {
    problems.push(`evidence: ${manifest.axe.violations} axe violations`);
  }
  if (!manifest.keyboard.passed) problems.push("evidence: keyboard navigation failed");
  if (!manifest.reducedMotion.still) {
    problems.push("evidence: the two reduced-motion stills at one step differ");
  }
  if (manifest.reducedMotion.step === null) {
    problems.push(
      "evidence: reduced motion never moved to a later step; no later step has a different drawing target",
    );
  }
  if (!manifest.reducedMotion.stepChanged) {
    problems.push("evidence: a reduced-motion step did not move the drawing to its target");
  }
  // The exposure problem belongs to the later-step probe: with no later
  // drawing target the check never compared a step change, and the missing
  // step above is the failure to name.
  if (manifest.reducedMotion.step !== null && !manifest.reducedMotion.exposed) {
    problems.push(
      "evidence: the page does not expose its applied reveal and camera; a reduced-motion step change cannot be asserted",
    );
  }
  if (!manifest.reducedMotion.passed) problems.push("evidence: reduced motion failed");
  if (!manifest.modeSwitch.passed) problems.push("evidence: mode switch lost state");
  const unreached = manifest.modeSwitch.requested.filter(
    (mode) => !manifest.modeSwitch.reached.includes(mode),
  );
  if (unreached.length > 0) {
    problems.push(`evidence: the ${unreached.join(", ")} mode was requested but never reached`);
  }
  if (manifest.modeSwitch.requested.length > 1) {
    const first = manifest.modeSwitch.requested[0];
    const second = manifest.modeSwitch.requested[1];
    if (first === undefined || manifest.modeSwitch.before !== first) {
      problems.push("evidence: the mode switch did not start in the first mode");
    }
    if (second === undefined || manifest.modeSwitch.after !== second) {
      problems.push("evidence: the mode switch did not land in the second mode");
    }
  }
  if (!manifest.stateMatches.passed) {
    problems.push("evidence: the page did not reach a requested theme, variant, mode or step");
  }
  if (manifest.stateMatches.cells === 0) {
    problems.push("evidence: no cell read back the page state");
  }
  if (!manifest.voiceLed.passed) problems.push("evidence: voice-led focus failed");
  if (manifest.voiceLed.links === 0) {
    problems.push("evidence: no voice link was exercised");
  }
  if (manifest.voiceLed.windows < manifest.voiceLed.links) {
    problems.push("evidence: not every voice link was exercised");
  }
  if (!manifest.domMatches.passed) problems.push("evidence: page text differs from the rendered text");
  if (manifest.domMatches.cells === 0) {
    problems.push("evidence: no cell compared the page text with the rendered text");
  }
  if (!manifest.telemetry.passed) problems.push("evidence: telemetry did not update");
  if (!manifest.challenge.passed) problems.push("evidence: challenge did not verify");
  if (manifest.challenge.steps === 0) {
    problems.push("evidence: no challenge step was exercised");
  }
  if (!manifest.touch.passed || manifest.touch.matched === 0) {
    problems.push("evidence: touch targets failed");
  }
  for (const cell of manifest.cells) {
    if (cell.settleMs < MIN_CELL_SETTLE_MS) {
      problems.push(
        `evidence: cell ${cellKey(cell)} was captured ${cell.settleMs} ms after its seek, under the ${MIN_CELL_SETTLE_MS} ms settle floor`,
      );
    }
    if (cell.drawn === null) {
      problems.push(`evidence: the scene reported no drawn count in ${cellKey(cell)}`);
    } else if (cell.drawn < 1) {
      problems.push(`evidence: the scene drew nothing in ${cellKey(cell)}`);
    }
  }
  if (!manifest.callouts.passed) {
    const detail = manifest.callouts.problems.slice(0, 3).join("; ");
    problems.push(`evidence: callout budget or separation failed${detail.length > 0 ? ` (${detail})` : ""}`);
  }
  return problems;
}
