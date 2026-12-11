import type { AppliedTarget, Mode, Sim, Texts } from "../model/types.ts";
import type { CalloutBox } from "./callouts.ts";
import type {
  DirectorAction,
  DirectorState,
  RuntimeIssue,
  TelemetryValue,
  Theme,
} from "./state.ts";

/**
 * The page's control surface, installed as `window.__studio`. It is the only
 * way a headless check drives the director: every read is a snapshot and
 * every write is a reducer action. `seekStep` takes the 0-based step index,
 * the same index `state().step` returns.
 */

export interface ChallengeView {
  active: boolean;
  verified: boolean;
  prompt: string | null;
}

export interface StudioStateView {
  sceneId: string;
  step: number;
  stepTitle: string;
  variant: string;
  theme: Theme;
  mode: Mode;
  modes: Mode[];
  playing: boolean;
  soundOn: boolean;
  captionsOpen: boolean;
  controlsOpen: boolean;
  playhead: number;
  duration: number;
  params: Record<string, number>;
  sim: Sim;
  texts: Texts;
  telemetry: TelemetryValue[];
  callouts: CalloutBox[];
  challenge: ChallengeView;
  focus: string[] | null;
  voicePart: string | null;
  /**
   * The reveal and camera the scene has applied, present only when it
   * reports them (`appliedTarget`); absent means the page cannot say.
   */
  reveal?: string[] | null;
  camera?: string;
  /**
   * How many content primitives the scene drew in its last frame; null when
   * the scene cannot report, which a capture of a page that drew nothing
   * shares so neither can pass for a drawing.
   */
  drawn: number | null;
}

export interface StepDiagnostic {
  step: number;
  title: string;
  tab: string | null;
  callouts: string[];
  focus: string[] | null;
  reveal: string[] | null;
  camera: string;
  hasTryOut: boolean;
}

export interface Diagnostics {
  primitives: string[];
  modes: Mode[];
  variants: string[];
  steps: StepDiagnostic[];
  challenges: { step: number; reachable: Record<string, number>[] }[];
  compileErrors: { label: string; message: string }[];
  runtimeIssues: RuntimeIssue[];
}

export interface StudioApi {
  state(): StudioStateView;
  seekStep(k: number): void;
  seekTime(seconds: number): void;
  setPlaying(on: boolean): void;
  setVariant(name: string): void;
  setTheme(t: string): void;
  setMode(m: string): void;
  setSim(patch: Record<string, number>): void;
  diagnostics(): Diagnostics;
}

export interface StudioHandles {
  sceneId: string;
  getState(): DirectorState;
  getCalloutBoxes(): CalloutBox[];
  getAppliedTarget(): AppliedTarget | null;
  getDrawn(): number | null;
  dispatch(action: DirectorAction): void;
  diagnostics(): Diagnostics;
}

declare global {
  interface Window {
    __studio: StudioApi;
  }
}

export function createStudioApi(handles: StudioHandles): StudioApi {
  return {
    state(): StudioStateView {
      const state = handles.getState();
      const applied = handles.getAppliedTarget();
      const view: StudioStateView = {
        sceneId: handles.sceneId,
        step: state.step,
        stepTitle: state.resolved.texts.title,
        variant: state.variant,
        theme: state.theme,
        mode: state.mode,
        modes: [...state.modes],
        playing: state.playing,
        soundOn: state.soundOn,
        captionsOpen: state.captionsOpen,
        controlsOpen: state.controlsOpen,
        playhead: state.playhead,
        duration: state.duration,
        params: { ...state.params },
        sim: { ...state.sim },
        texts: state.resolved.texts,
        telemetry: state.telemetry.map((item) => ({ ...item })),
        callouts: handles.getCalloutBoxes().map((box) => ({ ...box })),
        challenge: {
          active: state.challengeVisible,
          verified: state.challengeVerified,
          prompt: state.resolved.texts.challenge,
        },
        focus: state.focus === null ? null : [...state.focus],
        voicePart: state.voicePart,
        drawn: handles.getDrawn(),
      };
      // Both fields appear only when the scene reports them, so a page with
      // no probe reads as unexposed rather than as a blank match.
      if (applied !== null) {
        view.reveal = applied.reveal;
        view.camera = applied.camera;
      }
      return view;
    },
    seekStep(k: number): void {
      if (Number.isFinite(k)) {
        handles.dispatch({ type: "seekStep", step: Math.trunc(k) });
      }
    },
    seekTime(seconds: number): void {
      if (Number.isFinite(seconds)) {
        handles.dispatch({ type: "seekTime", seconds });
      }
    },
    setPlaying(on: boolean): void {
      handles.dispatch({ type: "setPlaying", playing: Boolean(on) });
    },
    setVariant(name: string): void {
      if (typeof name === "string") {
        handles.dispatch({ type: "setVariant", variant: name });
      }
    },
    setTheme(t: string): void {
      if (t === "dark" || t === "light") {
        handles.dispatch({ type: "setTheme", theme: t });
      }
    },
    setMode(m: string): void {
      if (m === "2d" || m === "3d") {
        handles.dispatch({ type: "setMode", mode: m });
      }
    },
    setSim(patch: Record<string, number>): void {
      if (patch !== null && typeof patch === "object") {
        handles.dispatch({ type: "setSim", patch });
      }
    },
    diagnostics(): Diagnostics {
      return handles.diagnostics();
    },
  };
}
