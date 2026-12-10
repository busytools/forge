export type Mode = "2d" | "3d";

export type Unit =
  | "%"
  | ":1"
  | "x"
  | "mm"
  | "m"
  | "m/s"
  | "°C"
  | "s"
  | "ms"
  | "Hz"
  | "kHz"
  | "frames"
  | "frames/s"
  | "calls"
  | "tokens"
  | "bytes"
  | "bits"
  | "samples"
  | "count";

export interface Fact {
  value: number;
  unit: Unit;
  precision?: number;
}

export type Sim = Record<string, Fact>;
export type Params = Record<string, number>;

export type SlotStyle = "unit" | "bare" | "words" | "about" | "atleast" | "atmost";

export interface VoiceLink {
  part: string;
  startFraction: number;
  endFraction: number;
}

export interface Texts {
  title: string;
  narration: string;
  callouts: { target: string; label: string }[];
  telemetry: { id: string; label: string; text: string }[];
  challenge: string | null;
  voiceLinks: VoiceLink[];
}

export interface ResolvedStep {
  step: number;
  variant: string;
  params: Params;
  sim: Sim;
  texts: Texts;
  slotCount: number;
}

export interface Rendered {
  sceneId: string;
  modes: Mode[];
  variants: string[];
  steps: ResolvedStep[];
  slotCount: number;
}

export interface Step {
  step: number;
  tab: string | null;
  title: string;
  narration: string;
  focus: string[] | null;
  accents?: Record<string, string>;
  reveal?: string[] | null;
  camera: { preset: string; zoom?: number };
  params?: Params;
  at?: number;
  callouts: { target: string; label: string; place?: "top" | "bottom" | "left" | "right" }[];
  tryOut?: {
    prompt: string;
    check: (sim: Sim, params: Params, variant: string) => boolean;
    success: string;
    reachable: Params[];
  };
}

export interface Story {
  title: string;
  about: string;
  sceneId: string;
  modes: Mode[];
  variants: { name: string; label: string; defaults: Params }[];
  controls: { id: string; label: string; min: number; max: number; step?: number; unit?: string }[];
  telemetry: { id: string; label: string; format: (sim: Sim, params: Params, variant: string) => string }[];
  steps: Step[];
  claims: { text: string; step: number; test: (sim: Sim, params: Params, variant: string) => boolean }[];
  coverage: {
    source: string;
    topics: { topic: string; core?: boolean; where: string; why?: string }[];
  };
  sources: {
    id: string;
    label: string;
    url?: string;
    retrieved?: string;
    quote?: string;
    value?: Fact;
  }[];
  illustrative: string[];
  allow: { value: number; unit: Unit; why: string }[];
}

export interface Explanation {
  simModel: (params: Params, variant: string, t?: number) => Sim;
  story: Story;
  scenes: Partial<Record<Mode, SceneModule>>;
}

/**
 * What a build imports from an explanation root: the model and the story.
 * Scenes live in a separate `scenes.ts` so the build can evaluate the model
 * in Node without loading the drawing engines.
 */
export type ExplanationSpec = Omit<Explanation, "scenes">;

/**
 * The Node-safe claim a root makes about its scenes: which modes it draws and
 * which kit primitives each mode names, as plain data a build can read without
 * loading the drawing engines.
 */
export interface SceneManifest {
  modes: Partial<Record<Mode, { primitives: string[] }>>;
}

export interface SceneContext {
  mode: Mode;
  theme: "light" | "dark";
}

/** What a scene has actually landed, as opposed to what a step asked for. */
export interface AppliedTarget {
  /** The ids landed as revealed, or null when every part is shown. */
  reveal: string[] | null;
  /** The camera preset landed. */
  camera: string;
}

export interface SceneController {
  setFocus(ids: string[] | null, accents?: Record<string, string> | null): void;
  setReveal(ids: string[] | null): void;
  setCamera(preset: string, zoom?: number): void;
  resetCamera(): void;
  setTheme(theme: "light" | "dark"): void;
  resize(): void;
  getCalloutPos(id: string): { x: number; y: number; visible: boolean } | null;
  update(dt: number, sim: Sim, params: Params, step: number): void;
  /** Land the eased camera, reveal and focus targets in one frame. */
  settle?(): void;
  /**
   * What the scene has applied, reported so the check can tell a step's
   * camera and reveal really landed rather than only the chrome changing.
   */
  appliedTarget?(): AppliedTarget | null;
  /**
   * How many content primitives the scene drew in its last frame, required
   * so every page can say whether it drew; a scene that genuinely cannot
   * count reports null. The check fails a reported zero and names a missing
   * report distinctly, so neither can pass for a drawing.
   */
  drawn(): number | null;
  dispose(): void;
}

export interface SceneModule {
  mount(canvas: HTMLCanvasElement, ctx: SceneContext): SceneController;
  PRIMITIVES: string[];
}
