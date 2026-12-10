import type { ClipManifest } from "../model/records.ts";
import type {
  Explanation,
  Mode,
  Params,
  ResolvedStep,
  Sim,
  Step,
  Story,
  Texts,
  VoiceLink,
} from "../model/types.ts";
import { resolveStep } from "../model/resolve.ts";
import { renderText } from "../model/slots.ts";

/**
 * The director's state and the pure reducer that moves it. Every rendered
 * value derives from the explanation: the resolved texts come from
 * `resolveStep`, the live sim from the model at the playhead, and the
 * telemetry from the story's bundled formatters called directly (no source
 * string is compiled). The reducer never touches the DOM; dom.ts owns the
 * scene dispose/mount and the audio element.
 */

export type Theme = "light" | "dark";

export interface RuntimeIssue {
  kind: string;
  label: string;
  message: string;
}

export interface TelemetryValue {
  id: string;
  label: string;
  value: string;
}

export interface DirectorState {
  /** Index into `story.steps`, not the step's own number. */
  step: number;
  variant: string;
  theme: Theme;
  mode: Mode;
  modes: Mode[];
  playing: boolean;
  /** Seconds into the current step; also the model's `t`. */
  playhead: number;
  /** Seconds the current step's clip runs; the fallback when no clip exists. */
  duration: number;
  soundOn: boolean;
  captionsOpen: boolean;
  controlsOpen: boolean;
  challengeVisible: boolean;
  params: Params;
  sim: Sim;
  telemetry: TelemetryValue[];
  /** The step's texts resolved at its own `at`, which is what a view reads. */
  resolved: ResolvedStep;
  /** Step numbers whose challenge has verified at least once, across variants. */
  verified: number[];
  /** Whether the current step's challenge passes for the live inputs now. */
  challengeVerified: boolean;
  /** The voice link whose character-share window holds the playhead. */
  voicePart: string | null;
  /** The ids the scene focuses: the voice link's part, else the step's own focus. */
  focus: string[] | null;
  reducedMotion: boolean;
  issues: RuntimeIssue[];
}

export interface DirectorOptions {
  step?: number;
  variant?: string;
  theme?: Theme;
  mode?: Mode;
  reducedMotion?: boolean;
}

export type DirectorAction =
  | { type: "seekStep"; step: number; keepPlaying?: boolean }
  | { type: "setVariant"; variant: string }
  | { type: "setTheme"; theme: Theme }
  | { type: "setMode"; mode: Mode }
  | { type: "setPlaying"; playing: boolean }
  | { type: "seekTime"; seconds: number }
  | { type: "tick"; dt: number }
  | { type: "setSim"; patch: Params }
  | { type: "toggleSound" }
  | { type: "toggleCaptions" }
  | { type: "toggleControls"; open?: boolean }
  | { type: "dismissChallenge" }
  | { type: "setReducedMotion"; reduced: boolean };

type Variant = Story["variants"][number];
export type ClipEntry = ClipManifest["variants"][string][number];

const FALLBACK_DURATION = 5.5;
const MAX_ISSUES = 100;

function clamp(value: number, min: number, max: number): number {
  return Math.min(max, Math.max(min, value));
}

function messageOf(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function recordIssue(
  issues: RuntimeIssue[],
  kind: string,
  label: string,
  error: unknown,
): void {
  if (issues.length >= MAX_ISSUES) return;
  if (issues.some((issue) => issue.kind === kind && issue.label === label)) return;
  issues.push({ kind, label, message: messageOf(error) });
}

function variantOf(story: Story, name: string): Variant {
  const found = story.variants.find((variant) => variant.name === name);
  if (found !== undefined) return found;
  const first = story.variants[0];
  return first ?? { name: "default", label: "Default", defaults: {} };
}

function clipList(
  clips: ClipManifest | null,
  variant: string,
): ClipManifest["variants"][string] | null {
  if (clips === null) return null;
  const direct = clips.variants[variant];
  if (Array.isArray(direct)) return direct;
  const firstKey = Object.keys(clips.variants)[0];
  if (firstKey === undefined) return null;
  const fallback = clips.variants[firstKey];
  return Array.isArray(fallback) ? fallback : null;
}

/** The clip for one step, matched by its recorded step number then by index. */
export function clipForStep(
  clips: ClipManifest | null,
  variant: string,
  stepNumber: number,
  index: number,
): ClipEntry | null {
  const list = clipList(clips, variant);
  if (list === null) return null;
  return list.find((clip) => clip.step === stepNumber) ?? list[index] ?? null;
}

function clipDuration(
  clips: ClipManifest | null,
  variant: string,
  stepNumber: number,
  index: number,
): number {
  const clip = clipForStep(clips, variant, stepNumber, index);
  if (clip === null) return FALLBACK_DURATION;
  const seconds = clip.durationMs / 1000;
  return Number.isFinite(seconds) && seconds > 0 ? seconds : FALLBACK_DURATION;
}

function emptyTexts(): Texts {
  return {
    title: "",
    narration: "",
    callouts: [],
    telemetry: [],
    challenge: null,
    voiceLinks: [],
  };
}

function emptyResolved(variant: string, params: Params): ResolvedStep {
  return {
    step: 1,
    variant,
    params,
    sim: {},
    texts: emptyTexts(),
    slotCount: 0,
  };
}

function fallbackResolved(
  step: Step,
  variant: Variant,
  params: Params,
): ResolvedStep {
  return {
    step: step.step,
    variant: variant.name,
    params,
    sim: {},
    texts: {
      title: step.title,
      narration: step.narration,
      callouts: step.callouts.map((callout) => ({
        target: callout.target,
        label: callout.label,
      })),
      telemetry: [],
      challenge: step.tryOut?.prompt ?? null,
      voiceLinks: [],
    },
    slotCount: 0,
  };
}

function safeResolve(
  explanation: Explanation,
  step: Step,
  variant: Variant,
  params: Params,
  issues: RuntimeIssue[],
): ResolvedStep {
  try {
    return resolveStep(explanation.story, explanation.simModel, step, variant);
  } catch (error) {
    recordIssue(issues, "resolve", `step:${step.step}`, error);
    return fallbackResolved(step, variant, params);
  }
}

function computeSim(
  explanation: Explanation,
  params: Params,
  variant: string,
  t: number,
  issues: RuntimeIssue[],
): Sim {
  try {
    const sim: unknown = explanation.simModel({ ...params }, variant, t);
    return typeof sim === "object" && sim !== null ? (sim as Sim) : {};
  } catch (error) {
    recordIssue(issues, "model", `variant:${variant}`, error);
    return {};
  }
}

function computeTelemetry(
  story: Story,
  sim: Sim,
  params: Params,
  variant: string,
  issues: RuntimeIssue[],
): TelemetryValue[] {
  return story.telemetry.map((entry) => {
    let label = entry.label;
    try {
      label = renderText(entry.label, sim).text;
    } catch (error) {
      recordIssue(issues, "telemetry-label", entry.id, error);
    }
    let value = "";
    try {
      const formatted = entry.format(sim, params, variant);
      value = formatted === null || formatted === undefined ? "" : String(formatted);
    } catch (error) {
      recordIssue(issues, "telemetry", entry.id, error);
    }
    return { id: entry.id, label, value };
  });
}

interface ChallengeResult {
  verified: number[];
  challengeVerified: boolean;
}

function runChallenge(
  step: Step,
  sim: Sim,
  params: Params,
  variant: string,
  verified: number[],
  issues: RuntimeIssue[],
): ChallengeResult {
  if (step.tryOut === undefined) return { verified, challengeVerified: false };
  let ok = false;
  try {
    ok = Boolean(step.tryOut.check(sim, params, variant));
  } catch (error) {
    recordIssue(issues, "challenge", `step:${step.step}`, error);
  }
  if (!ok) return { verified, challengeVerified: false };
  if (verified.includes(step.step)) return { verified, challengeVerified: true };
  return { verified: [...verified, step.step], challengeVerified: true };
}

function voiceLinkAt(
  resolved: ResolvedStep,
  playhead: number,
  duration: number,
): VoiceLink | null {
  if (duration <= 0) return null;
  const share = clamp(playhead / duration, 0, 1);
  for (const link of resolved.texts.voiceLinks) {
    if (share >= link.startFraction && share <= link.endFraction) return link;
  }
  return null;
}

/** Recompute everything that derives from the step, variant, params and playhead. */
function derived(
  explanation: Explanation,
  clips: ClipManifest | null,
  state: DirectorState,
): DirectorState {
  const step = explanation.story.steps[state.step];
  if (step === undefined) return state;
  const issues = state.issues.slice();
  const duration = clipDuration(clips, state.variant, step.step, state.step);
  const playhead = clamp(state.playhead, 0, duration);
  // The build's texts and the audit evaluate the model at the step's `at`;
  // the live page evaluates the same model at `at` plus the narration
  // playhead, so the step opens on its `at` phase and animates from there.
  const sim = computeSim(
    explanation,
    state.params,
    state.variant,
    playhead + (step.at ?? 0),
    issues,
  );
  const telemetry = computeTelemetry(
    explanation.story,
    sim,
    state.params,
    state.variant,
    issues,
  );
  const challenge = runChallenge(
    step,
    sim,
    state.params,
    state.variant,
    state.verified,
    issues,
  );
  const link = voiceLinkAt(state.resolved, playhead, duration);
  return {
    ...state,
    duration,
    playhead,
    sim,
    telemetry,
    verified: challenge.verified,
    challengeVerified: challenge.challengeVerified,
    voicePart: link === null ? null : link.part,
    focus: link === null ? step.focus : [link.part],
    issues,
  };
}

function blockedAt(
  story: Story,
  verified: number[],
  index: number,
): boolean {
  const step = story.steps[index];
  if (step === undefined) return false;
  return step.tryOut !== undefined && !verified.includes(step.step);
}

function loadStep(
  explanation: Explanation,
  clips: ClipManifest | null,
  state: DirectorState,
  index: number,
  variantName: string,
  playhead: number,
  playing: boolean,
  challengeVisible: boolean,
): DirectorState {
  const steps = explanation.story.steps;
  if (steps.length === 0) return state;
  const next = clamp(Math.trunc(index), 0, steps.length - 1);
  const step = steps[next];
  if (step === undefined) return state;
  const variant = variantOf(explanation.story, variantName);
  const issues = state.issues.slice();
  const params: Params = { ...variant.defaults, ...(step.params ?? {}) };
  const duration = clipDuration(clips, variant.name, step.step, next);
  const t = clamp(playhead, 0, duration);
  const resolved = safeResolve(explanation, step, variant, params, issues);
  return derived(explanation, clips, {
    ...state,
    step: next,
    variant: variant.name,
    playing,
    playhead: t,
    duration,
    params,
    resolved,
    challengeVisible: step.tryOut !== undefined && challengeVisible,
    issues,
  });
}

export function createDirectorState(
  explanation: Explanation,
  clips: ClipManifest | null,
  options: DirectorOptions = {},
): DirectorState {
  const story = explanation.story;
  const firstVariant = variantOf(story, options.variant ?? "");
  const modes: Mode[] = story.modes.length > 0 ? [...story.modes] : ["2d"];
  const requestedMode = options.mode;
  const mode: Mode =
    requestedMode !== undefined && modes.includes(requestedMode)
      ? requestedMode
      : (modes[0] ?? "2d");
  const theme: Theme = options.theme === "dark" ? "dark" : "light";
  const lastStep = Math.max(0, story.steps.length - 1);
  const requestedStep = options.step === undefined ? 0 : Math.trunc(options.step);
  const stepIndex = clamp(requestedStep, 0, lastStep);
  const step = story.steps[stepIndex];
  const params: Params =
    step === undefined
      ? { ...firstVariant.defaults }
      : { ...firstVariant.defaults, ...(step.params ?? {}) };
  const state: DirectorState = {
    step: stepIndex,
    variant: firstVariant.name,
    theme,
    mode,
    modes,
    playing: false,
    playhead: 0,
    duration: FALLBACK_DURATION,
    soundOn: true,
    captionsOpen: true,
    controlsOpen: false,
    challengeVisible: false,
    params,
    sim: {},
    telemetry: [],
    resolved: emptyResolved(firstVariant.name, params),
    verified: [],
    challengeVerified: false,
    voicePart: null,
    focus: step?.focus ?? null,
    reducedMotion: options.reducedMotion === true,
    issues: [],
  };
  return loadStep(
    explanation,
    clips,
    state,
    stepIndex,
    firstVariant.name,
    0,
    false,
    true,
  );
}

export function reduce(
  explanation: Explanation,
  clips: ClipManifest | null,
  state: DirectorState,
  action: DirectorAction,
): DirectorState {
  switch (action.type) {
    case "seekStep": {
      if (!Number.isFinite(action.step)) return state;
      const steps = explanation.story.steps;
      if (steps.length === 0) return state;
      const next = clamp(Math.trunc(action.step), 0, steps.length - 1);
      const keep =
        state.playing &&
        action.keepPlaying === true &&
        !blockedAt(explanation.story, state.verified, next);
      return loadStep(
        explanation,
        clips,
        state,
        next,
        state.variant,
        0,
        keep,
        true,
      );
    }
    case "setVariant": {
      const variant = explanation.story.variants.find(
        (entry) => entry.name === action.variant,
      );
      if (variant === undefined) return state;
      const step = explanation.story.steps[state.step];
      if (step === undefined) return state;
      const issues = state.issues.slice();
      const params: Params = { ...state.params, ...variant.defaults };
      const resolved = safeResolve(explanation, step, variant, params, issues);
      return derived(explanation, clips, {
        ...state,
        variant: variant.name,
        params,
        resolved,
        issues,
      });
    }
    case "setTheme": {
      const theme: Theme = action.theme === "dark" ? "dark" : "light";
      return theme === state.theme ? state : { ...state, theme };
    }
    case "setMode": {
      if (!state.modes.includes(action.mode)) return state;
      return action.mode === state.mode ? state : { ...state, mode: action.mode };
    }
    case "setPlaying": {
      if (action.playing === state.playing) return state;
      if (!action.playing) return { ...state, playing: false };
      const steps = explanation.story.steps;
      if (steps.length === 0) return state;
      const atEnd = state.playhead >= state.duration - 0.0001;
      if (atEnd) {
        const step = steps[state.step];
        const last = steps.length - 1;
        const target =
          state.step >= last && step?.tryOut === undefined ? 0 : state.step;
        return loadStep(
          explanation,
          clips,
          state,
          target,
          state.variant,
          0,
          true,
          true,
        );
      }
      return { ...state, playing: true };
    }
    case "seekTime": {
      const seconds = Number(action.seconds);
      if (!Number.isFinite(seconds)) return state;
      return derived(explanation, clips, {
        ...state,
        playhead: clamp(seconds, 0, state.duration),
      });
    }
    case "tick": {
      // The clock runs under reduced motion too: the narration keeps playing,
      // so the playhead must keep up with it and the step must advance at the
      // clip end. The shell zeroes what a scene is handed (sceneDelta), which
      // is what keeps the drawing still.
      if (!state.playing) return state;
      const dt = Number.isFinite(action.dt) && action.dt > 0 ? action.dt : 0;
      if (dt === 0) return state;
      const next = state.playhead + dt;
      if (next < state.duration) {
        return derived(explanation, clips, { ...state, playhead: next });
      }
      const step = explanation.story.steps[state.step];
      if (step?.tryOut !== undefined && !state.verified.includes(step.step)) {
        return derived(explanation, clips, {
          ...state,
          playing: false,
          playhead: state.duration,
        });
      }
      if (state.step < explanation.story.steps.length - 1) {
        const nextIndex = state.step + 1;
        const keep = !blockedAt(
          explanation.story,
          state.verified,
          nextIndex,
        );
        return loadStep(
          explanation,
          clips,
          state,
          nextIndex,
          state.variant,
          0,
          keep,
          true,
        );
      }
      return derived(explanation, clips, {
        ...state,
        playing: false,
        playhead: state.duration,
      });
    }
    case "setSim": {
      const patch: Params = {};
      for (const [key, value] of Object.entries(action.patch)) {
        if (typeof value === "number" && Number.isFinite(value)) {
          patch[key] = value;
        }
      }
      if (Object.keys(patch).length === 0) return state;
      return derived(explanation, clips, {
        ...state,
        params: { ...state.params, ...patch },
      });
    }
    case "toggleSound":
      return { ...state, soundOn: !state.soundOn };
    case "toggleCaptions":
      return { ...state, captionsOpen: !state.captionsOpen };
    case "toggleControls": {
      const open =
        action.open === undefined ? !state.controlsOpen : action.open;
      return open === state.controlsOpen
        ? state
        : { ...state, controlsOpen: open };
    }
    case "dismissChallenge":
      return state.challengeVisible
        ? { ...state, challengeVisible: false }
        : state;
    case "setReducedMotion": {
      return action.reduced === state.reducedMotion
        ? state
        : { ...state, reducedMotion: action.reduced };
    }
    default:
      return state;
  }
}

/**
 * The step a scene advances this frame. Reduced motion leaves the drawing
 * still while the narration's clock keeps running, so the scene is handed
 * zero and the transport is not.
 */
export function sceneDelta(state: DirectorState, dt: number): number {
  return state.reducedMotion ? 0 : dt;
}

function sameValues(a: Params, b: Params): boolean {
  const keys = Object.keys(a);
  return (
    keys.length === Object.keys(b).length &&
    keys.every((key) => a[key] === b[key])
  );
}

function sameFocus(a: string[] | null, b: string[] | null): boolean {
  if (a === b) return true;
  if (a === null || b === null) return false;
  return a.length === b.length && a.every((id, index) => id === b[index]);
}

/**
 * Whether a state change owes the scene a settle pass. Under reduced motion
 * the scene gets a zero delta every frame, so the eased camera, reveal and
 * focus targets only arrive when the change itself lands them; above it the
 * glides are the motion the reader asked for. A change that leaves every
 * drawing target where it was (a playhead tick) owes nothing: settling each
 * tick would render the still scene on top of the frame loop.
 */
export function needsSettle(before: DirectorState | null, after: DirectorState): boolean {
  if (!after.reducedMotion) return false;
  if (before === null) return true;
  return (
    before.step !== after.step ||
    before.variant !== after.variant ||
    before.theme !== after.theme ||
    before.mode !== after.mode ||
    before.reducedMotion !== after.reducedMotion ||
    !sameFocus(before.focus, after.focus) ||
    !sameValues(before.params, after.params)
  );
}

export interface ContinueOutcome {
  action: "next" | "dismiss";
  /** The pill focus lands on once the challenge card hides. */
  focusStep: number;
}

/**
 * What the challenge card's Continue does, and where focus goes when the
 * card hides. The last step's Finish leaves the reader on the pill whose
 * card was open, rather than dropping focus to the body.
 */
export function continueOutcome(step: number, lastStep: number): ContinueOutcome {
  const last = Math.max(0, lastStep);
  if (step < last) return { action: "next", focusStep: step + 1 };
  return { action: "dismiss", focusStep: clamp(step, 0, last) };
}

/** A deep link carries the step as its 1-based number; `state.step` is an index. */
export function hashStepNumber(index: number): number {
  return index + 1;
}

export function stepIndexFromHash(step: number): number {
  return Math.trunc(step) - 1;
}
