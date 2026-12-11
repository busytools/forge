import type { ClipManifest } from "../model/records.ts";
import type {
  Explanation,
  Mode,
  SceneController,
  Story,
} from "../model/types.ts";
import { renderText } from "../model/slots.ts";
import {
  createStudioApi,
  type Diagnostics,
  type StepDiagnostic,
  type StudioApi,
} from "./api.ts";
import {
  createCalloutLayer,
  type CalloutItem,
  type CalloutRect,
} from "./callouts.ts";
import {
  clipForStep,
  continueOutcome,
  createDirectorState,
  hashStepNumber,
  needsSettle,
  reduce,
  sceneDelta,
  stepIndexFromHash,
  type DirectorAction,
  type DirectorState,
  type RuntimeIssue,
  type Theme,
} from "./state.ts";

/**
 * The page shell: the top bar, subtitle bar, dock, callout layer and
 * challenge card, adapted from the vendored studio director for a served or
 * inlined page. It builds the chrome once, then renders every state change
 * from the reducer. The scene dispose/mount, the audio element, the deep
 * links and the keyboard are this module's side effects.
 */

const ICONS = {
  prev: `<svg viewBox="0 0 16 16" aria-hidden="true"><path d="M3 2.5h1.8v11H3zM13.5 2.5v11L5.8 8z"/></svg>`,
  next: `<svg viewBox="0 0 16 16" aria-hidden="true"><path d="M11.2 2.5H13v11h-1.8zM2.5 2.5v11L10.2 8z"/></svg>`,
  play: `<svg class="i-play" viewBox="0 0 16 16" aria-hidden="true"><path d="M4.2 2.4v11.2L13.4 8z"/></svg>`,
  pause: `<svg class="i-pause" viewBox="0 0 16 16" aria-hidden="true"><path d="M4 2.5h2.8v11H4zM9.2 2.5H12v11H9.2z"/></svg>`,
  tune: `<svg viewBox="0 0 16 16" aria-hidden="true"><path d="M2 4h3.5a1.5 1.5 0 0 0 3 0H14v1.4H8.5a1.5 1.5 0 0 0-3 0H2V4zm0 6.6h6.5a1.5 1.5 0 0 0 3 0H14V12h-2.5a1.5 1.5 0 0 0-3 0H2v-1.4z"/></svg>`,
  reset: `<svg viewBox="0 0 16 16" aria-hidden="true"><path d="M8 2.8a5.2 5.2 0 1 1-5 6.5h1.6A3.6 3.6 0 1 0 8 4.4v2.3L4.4 3.6 8 .5z"/></svg>`,
  sound: `<svg viewBox="0 0 16 16" aria-hidden="true"><path d="M2.5 6.2h2.6l3.4-2.8v9.2L5.1 9.8H2.5z"/><path class="sd-sound-wave" d="M11 5.3a3.8 3.8 0 0 1 0 5.4M12.9 3.6a6.2 6.2 0 0 1 0 8.8"/></svg>`,
  theme: `<svg viewBox="0 0 16 16" aria-hidden="true"><circle cx="8" cy="8" r="3.4"/><path d="M8 1.6v1.4M8 13v1.4M1.6 8H3M13 8h1.4M3.5 3.5l1 1M11.5 11.5l1 1M12.5 3.5l-1 1M4.5 11.5l-1 1"/></svg>`,
} as const;

export interface DirectorHandle {
  api: StudioApi;
  destroy(): void;
}

/**
 * A controller that can land its eased camera, reveal and focus targets in
 * one frame. A scene need not provide it; the shell settles only when it does.
 */
interface SettleCapable {
  settle(): void;
}

interface HashState {
  /** The 0-based step index the hash's 1-based number resolves to. */
  step?: number;
  theme?: Theme;
  variant?: string;
  mode?: Mode;
}

function esc(value: unknown): string {
  return String(value ?? "")
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

function must<T extends Element>(root: ParentNode, selector: string): T {
  const node = root.querySelector<T>(selector);
  if (node === null) throw new Error(`director: missing ${selector}`);
  return node;
}

function formatControlValue(
  control: Story["controls"][number],
  raw: number,
): string {
  if (!Number.isFinite(raw)) return "";
  const stepText = String(control.step ?? 1);
  const decimals = stepText.includes(".")
    ? (stepText.split(".")[1]?.length ?? 0)
    : 0;
  const isPercent01 =
    control.unit === "%" && control.max <= 1.0001 && control.min >= 0;
  if (isPercent01) return `${Math.round(raw * 100)}%`;
  const formatted =
    decimals > 0
      ? raw
          .toFixed(Math.min(decimals, 2))
          .replace(/\.0+$/, "")
          .replace(/(\.\d*[1-9])0+$/, "$1")
      : String(Math.round(raw));
  return control.unit === undefined || control.unit.length === 0
    ? formatted
    : `${formatted}${control.unit}`;
}

function sameIds(a: string[] | null, b: string[] | null): boolean {
  if (a === b) return true;
  if (a === null || b === null) return false;
  return a.length === b.length && a.every((id, index) => id === b[index]);
}

function readHash(): HashState {
  const raw = window.location.hash.replace(/^#/, "");
  if (raw.length === 0) return {};
  const params = new URLSearchParams(raw);
  const out: HashState = {};
  const step = Number(params.get("step"));
  if (params.has("step") && Number.isFinite(step)) {
    out.step = stepIndexFromHash(step);
  }
  const theme = params.get("theme");
  if (theme === "dark" || theme === "light") out.theme = theme;
  const variant = params.get("variant");
  if (variant !== null && variant.length > 0) out.variant = variant;
  const mode = params.get("mode");
  if (mode === "2d" || mode === "3d") out.mode = mode;
  return out;
}

function shellHtml(explanation: Explanation, initial: DirectorState): string {
  const story = explanation.story;
  const stepPills = story.steps
    .map((step, index) => {
      // The visible text of a pill is its number, plus the tab name while it
      // is current. The accessible name carries both so a screen reader gets
      // the step's title instead of a bare number.
      const num = String(index + 1).padStart(2, "0");
      const visible = step.tab ?? step.title;
      const name =
        visible === step.title
          ? `Step ${num}: ${step.title}`
          : `Step ${num}: ${visible} (${step.title})`;
      return (
        `<button type="button" class="sd-step" data-step="${index}" title="${esc(step.title)}" aria-label="${esc(name)}"${index === initial.step ? ' aria-current="step"' : ""}>` +
        // The space between the spans keeps the visible text of a pill
        // ("01 Question") contiguous in its accessible name; a flex row does
        // not draw a whitespace-only text node between its items.
        `<span class="sd-step-num">${num}</span> ` +
        `<span class="sd-step-name">${esc(visible)}</span></button>`
      );
    })
    .join("");

  const variantsHtml =
    story.variants.length > 1
      ? `<div class="sd-divider" aria-hidden="true"></div>` +
        `<div class="sd-variants" role="group" aria-label="What-if presets">` +
        story.variants
          .map(
            (variant) =>
              `<button type="button" class="sd-variant-btn" data-variant="${esc(variant.name)}" aria-pressed="${variant.name === initial.variant}">${esc(variant.label)}</button>`,
          )
          .join("") +
        `</div>`
      : "";

  const modesHtml =
    story.modes.length > 1
      ? `<div class="sd-modes" role="group" aria-label="View mode">` +
        story.modes
          .map(
            (mode) =>
              `<button type="button" class="sd-mode-btn" data-mode="${mode}" aria-pressed="${mode === initial.mode}">${mode === "3d" ? "3D" : "2D"}</button>`,
          )
          .join("") +
        `</div>`
      : "";

  const controlsHtml = story.controls
    .map(
      (control) =>
        `<label class="sd-control"><span class="sd-control-label">${esc(control.label)}</span>` +
        `<input type="range" data-control="${esc(control.id)}" min="${control.min}" max="${control.max}" step="${control.step ?? 0.01}" value="${control.min}" aria-label="${esc(control.label)}">` +
        `<span class="sd-control-val" data-control-val="${esc(control.id)}"></span></label>`,
    )
    .join("");

  const tuneToggleHtml =
    story.controls.length > 0
      ? `<button type="button" class="sd-btn sd-btn-toggle" id="sd-tune-btn" aria-pressed="false" aria-controls="sd-tune">${ICONS.tune}<span>Tune</span></button>`
      : "";

  const aboutHtml =
    story.about.length > 0
      ? `<p class="sd-about">${esc(story.about)}</p>`
      : "";

  return `<div class="sd-root">
  <main class="sd-stage" aria-label="${esc(story.title)} interactive stage">
    <canvas id="studio-canvas" aria-hidden="true"></canvas>
    <div class="sd-stage-error" id="sd-stage-error" role="alert" hidden></div>
  </main>

  <div class="sd-callouts" id="sd-callouts" aria-hidden="true">
    <svg class="sd-callout-svg" id="sd-callout-svg"></svg>
  </div>

  <header class="sd-top" id="sd-top">
    <div class="sd-brand">
      <h1 class="sd-title">${esc(story.title)}</h1>
      ${aboutHtml}
    </div>
    <nav class="sd-steps" id="sd-steps" aria-label="Story steps">${stepPills}</nav>
    <div class="sd-right">
      <div class="sd-telemetry" id="sd-telemetry" aria-live="polite"></div>
      <div class="sd-utils">
        ${modesHtml}
        <button type="button" class="sd-util-btn" id="sd-theme-btn" aria-label="Toggle color theme">${ICONS.theme}<span>${initial.theme === "dark" ? "Light" : "Dark"}</span></button>
        <button type="button" class="sd-util-btn" id="sd-sound-btn" aria-pressed="${initial.soundOn}" aria-label="${initial.soundOn ? "Sound" : "Muted"}">${ICONS.sound}<span>${initial.soundOn ? "Sound" : "Muted"}</span></button>
        <button type="button" class="sd-util-btn" id="sd-captions-btn" aria-pressed="${initial.captionsOpen}" aria-label="CC Captions"><span class="sd-util-glyph" aria-hidden="true">CC</span> <span>Captions</span></button>
      </div>
    </div>
  </header>

  <aside class="sd-challenge" id="sd-challenge" data-verified="false" aria-live="polite" hidden>
    <div class="sd-challenge-head">
      <span class="sd-challenge-kicker">Now you try</span>
      <span class="sd-challenge-badge">Verified</span>
    </div>
    <p class="sd-challenge-prompt" id="sd-challenge-prompt"></p>
    <p class="sd-challenge-status" id="sd-challenge-status">
      <button type="button" class="sd-challenge-tune" id="sd-challenge-tune" hidden>Open Tune to adjust the inputs</button><span id="sd-challenge-note"></span>
    </p>
    <div class="sd-challenge-actions">
      <button type="button" class="sd-continue-btn" id="sd-continue-btn">Continue</button>
    </div>
  </aside>

  <div class="sd-subtitle-wrap" id="sd-subtitle-wrap">
    <div class="sd-subtitle" id="sd-subtitle" data-captions="on" role="status" aria-live="polite" tabindex="0">
      <span class="sd-subtitle-text" id="sd-subtitle-text"></span>
      <span class="sd-sub-progress" aria-hidden="true"><i id="sd-sub-progress-fill"></i></span>
    </div>
    <span class="sd-sub-more" id="sd-sub-more" aria-hidden="true" hidden>More</span>
  </div>

  <section class="sd-tune" id="sd-tune" aria-label="Live simulation controls" hidden>${controlsHtml}</section>

  <section class="sd-dock" id="sd-dock" aria-label="Playback and controls">
    <div class="sd-dock-group">
      <button type="button" class="sd-btn sd-btn-icon" id="sd-prev" aria-label="Previous step">${ICONS.prev}</button>
      <button type="button" class="sd-btn sd-btn-play" id="sd-play" data-playing="${initial.playing}" aria-label="Play narration">${ICONS.play}${ICONS.pause}<span class="sd-play-label">Play</span></button>
      <button type="button" class="sd-btn sd-btn-icon" id="sd-next" aria-label="Next step">${ICONS.next}</button>
    </div>
    ${variantsHtml}
    ${story.controls.length > 0 ? `<div class="sd-divider" aria-hidden="true"></div>` : ""}
    <div class="sd-dock-group">
      ${tuneToggleHtml}
      <button type="button" class="sd-btn sd-btn-icon" id="sd-reset-btn" aria-label="Reset camera view" title="Reset view">${ICONS.reset}</button>
    </div>
  </section>
</div>`;
}

export function createDirector(
  explanation: Explanation,
  clips: ClipManifest | null,
  root: HTMLElement,
): DirectorHandle {
  const story = explanation.story;
  const motionQuery = window.matchMedia("(prefers-reduced-motion: reduce)");
  let state = createDirectorState(explanation, clips, {
    ...readHash(),
    reducedMotion: motionQuery.matches,
  });

  root.innerHTML = shellHtml(explanation, state);

  const stage = must<HTMLElement>(root, ".sd-stage");
  const stageError = must<HTMLElement>(root, "#sd-stage-error");
  let canvas = must<HTMLCanvasElement>(root, "#studio-canvas");
  const topBar = must<HTMLElement>(root, "#sd-top");
  const stepsNav = must<HTMLElement>(root, "#sd-steps");
  const telemetryEl = must<HTMLElement>(root, "#sd-telemetry");
  const themeBtn = must<HTMLButtonElement>(root, "#sd-theme-btn");
  const soundBtn = must<HTMLButtonElement>(root, "#sd-sound-btn");
  const captionsBtn = must<HTMLButtonElement>(root, "#sd-captions-btn");
  const calloutsEl = must<HTMLElement>(root, "#sd-callouts");
  const calloutSvg = must<SVGSVGElement>(root, "#sd-callout-svg");
  const challengeEl = must<HTMLElement>(root, "#sd-challenge");
  const challengePromptEl = must<HTMLElement>(root, "#sd-challenge-prompt");
  const challengeNoteEl = must<HTMLElement>(root, "#sd-challenge-note");
  const challengeTuneBtn = must<HTMLButtonElement>(root, "#sd-challenge-tune");
  const continueBtn = must<HTMLButtonElement>(root, "#sd-continue-btn");
  const subtitleWrap = must<HTMLElement>(root, "#sd-subtitle-wrap");
  const subtitleEl = must<HTMLElement>(root, "#sd-subtitle");
  const subtitleTextEl = must<HTMLElement>(root, "#sd-subtitle-text");
  const subtitleMore = must<HTMLElement>(root, "#sd-sub-more");
  const progressFill = must<HTMLElement>(root, "#sd-sub-progress-fill");
  const tunePanel = must<HTMLElement>(root, "#sd-tune");
  const tuneBtn = root.querySelector<HTMLButtonElement>("#sd-tune-btn");
  const prevBtn = must<HTMLButtonElement>(root, "#sd-prev");
  const playBtn = must<HTMLButtonElement>(root, "#sd-play");
  const nextBtn = must<HTMLButtonElement>(root, "#sd-next");
  const resetBtn = must<HTMLButtonElement>(root, "#sd-reset-btn");
  const dockEl = must<HTMLElement>(root, "#sd-dock");

  const calloutLayer = createCalloutLayer(calloutsEl, calloutSvg);
  const shellIssues: RuntimeIssue[] = [];
  let controller: SceneController | null = null;
  let audio: HTMLAudioElement | null = null;
  let lastTelemetry = "";
  let lastCallouts = "";
  let raf = 0;
  let lastFrame = performance.now();
  let lastClock = lastFrame;
  let clockTimer = 0;

  function recordShellIssue(
    kind: string,
    label: string,
    error: unknown,
  ): void {
    if (shellIssues.length >= 100) return;
    if (shellIssues.some((issue) => issue.kind === kind && issue.label === label)) {
      return;
    }
    shellIssues.push({
      kind,
      label,
      message: error instanceof Error ? error.message : String(error),
    });
  }

  function stepNumber(next: DirectorState): number {
    const step = story.steps[next.step];
    return step === undefined ? next.step + 1 : step.step;
  }

  function stopAudio(): void {
    if (audio === null) return;
    const element = audio;
    audio = null;
    try {
      element.pause();
      element.onended = null;
      element.onerror = null;
      element.src = "";
    } catch {
      // The element may already be detached; nothing else to release.
    }
  }

  function startAudio(next: DirectorState): void {
    stopAudio();
    if (!next.playing || !next.soundOn) return;
    const step = story.steps[next.step];
    if (step === undefined) return;
    const clip = clipForStep(clips, next.variant, step.step, next.step);
    if (clip === null || clip.audio.length === 0) return;
    const source = clip.audio.startsWith("data:")
      ? clip.audio
      : `data:${clip.type.length > 0 ? clip.type : "audio/mpeg"};base64,${clip.audio}`;
    const element = new Audio(source);
    audio = element;
    element.onended = () => {
      if (audio !== element) return;
      audio = null;
      // The clip's own end settles the manifest length here rather than
      // waiting for a fallback clock to crawl the last few milliseconds.
      if (state.playing && state.duration > state.playhead) {
        commit({ type: "tick", dt: state.duration - state.playhead });
      }
    };
    element.onerror = () => {
      if (audio === element) audio = null;
    };
    const seekTo = next.playhead;
    const applySeek = (): void => {
      if (seekTo <= 0 || audio !== element) return;
      try {
        element.currentTime = seekTo;
      } catch {
        // A clip whose length is shorter than the playhead stays at its end.
      }
    };
    if (seekTo > 0) {
      // Setting currentTime before the metadata arrives is refused, and the
      // clip would restart at zero under a playhead that is further in, so
      // the seek is applied when the element knows its own duration.
      if (element.readyState >= 1) applySeek();
      else element.addEventListener("loadedmetadata", applySeek, { once: true });
    }
    void element.play().catch(() => {
      if (audio === element) audio = null;
    });
  }

  function applyFocus(next: DirectorState): void {
    if (controller === null) return;
    const step = story.steps[next.step];
    try {
      controller.setFocus(next.focus, step?.accents ?? null);
    } catch (error) {
      recordShellIssue("set-focus", `step:${next.step}`, error);
    }
  }

  function applyStep(next: DirectorState): void {
    if (controller === null) return;
    const step = story.steps[next.step];
    if (step === undefined) return;
    try {
      controller.setReveal(step.reveal ?? null);
    } catch (error) {
      recordShellIssue("set-reveal", `step:${step.step}`, error);
    }
    try {
      controller.setCamera(step.camera.preset, step.camera.zoom);
    } catch (error) {
      recordShellIssue("set-camera", `step:${step.step}`, error);
    }
    applyFocus(next);
  }

  /**
   * Under reduced motion every frame is handed a zero delta, so the engines'
   * eased camera, reveal and focus targets never arrive by themselves. Sync
   * the scene to the new state, then have it land those targets in one frame;
   * the frames after this one stay at zero.
   */
  function settleScene(next: DirectorState): void {
    if (controller === null) return;
    try {
      controller.update(0, next.sim, { ...next.params }, stepNumber(next));
    } catch (error) {
      recordShellIssue("scene-update", `step:${next.step}`, error);
      return;
    }
    const settle = (controller as Partial<SettleCapable>).settle;
    if (typeof settle !== "function") return;
    try {
      settle.call(controller);
    } catch (error) {
      recordShellIssue("scene-settle", `step:${next.step}`, error);
    }
  }

  function showStageError(mode: Mode, issue: string): void {
    const label = mode === "3d" ? "3D" : "2D";
    stageError.replaceChildren();
    const head = document.createElement("p");
    head.className = "sd-stage-error-head";
    head.textContent = `The ${label} scene could not be drawn`;
    const body = document.createElement("p");
    body.className = "sd-stage-error-body";
    body.textContent = issue;
    stageError.append(head, body);
    stageError.hidden = false;
  }

  function clearStageError(): void {
    stageError.hidden = true;
    stageError.replaceChildren();
  }

  function mountScene(next: DirectorState, replace: boolean): void {
    if (controller !== null) {
      try {
        controller.dispose();
      } catch (error) {
        recordShellIssue("scene-dispose", next.mode, error);
      }
      controller = null;
    }
    if (replace) {
      const fresh = document.createElement("canvas");
      fresh.id = "studio-canvas";
      fresh.setAttribute("aria-hidden", "true");
      if (canvas.parentElement === null) stage.appendChild(fresh);
      else canvas.replaceWith(fresh);
      canvas = fresh;
    }
    const scene = explanation.scenes[next.mode];
    if (scene === undefined) {
      const issue = `no scene for mode ${next.mode}`;
      recordShellIssue("scene-missing", next.mode, new Error(issue));
      showStageError(next.mode, issue);
      return;
    }
    try {
      const mounted = scene.mount(canvas, {
        mode: next.mode,
        theme: next.theme,
      });
      controller = mounted;
      mounted.setTheme(next.theme);
      const step = story.steps[next.step];
      if (step !== undefined) {
        mounted.setReveal(step.reveal ?? null);
        mounted.setCamera(step.camera.preset, step.camera.zoom);
      }
      mounted.setFocus(next.focus, step?.accents ?? null);
      mounted.resize();
      mounted.update(0, next.sim, { ...next.params }, stepNumber(next));
      clearStageError();
    } catch (error) {
      recordShellIssue("scene-mount", next.mode, error);
      // A controller mounted before a later call threw still owns a canvas,
      // a renderer and listeners; drop it before the error state is drawn.
      if (controller !== null) {
        try {
          controller.dispose();
        } catch (disposeError) {
          recordShellIssue("scene-dispose", next.mode, disposeError);
        }
        controller = null;
      }
      showStageError(
        next.mode,
        error instanceof Error ? error.message : String(error),
      );
    }
  }

  function applyState(
    before: DirectorState | null,
    after: DirectorState,
  ): void {
    if (before === null) {
      mountScene(after, false);
    } else {
      if (before.mode !== after.mode) {
        mountScene(after, true);
      } else if (controller !== null && before.theme !== after.theme) {
        try {
          controller.setTheme(after.theme);
        } catch (error) {
          recordShellIssue("set-theme", after.mode, error);
        }
      }
      if (before.step !== after.step) {
        applyStep(after);
      } else if (!sameIds(before.focus, after.focus)) {
        applyFocus(after);
      }
    }

    if (needsSettle(before, after)) settleScene(after);

    const stepChanged = before === null || before.step !== after.step;
    const variantChanged = before !== null && before.variant !== after.variant;
    const playingChanged = before !== null && before.playing !== after.playing;
    const soundChanged = before !== null && before.soundOn !== after.soundOn;
    if (stepChanged || variantChanged || playingChanged || soundChanged) {
      if (after.playing && after.soundOn) startAudio(after);
      else stopAudio();
    }
  }

  function chromeRects(): CalloutRect[] {
    const rects: CalloutRect[] = [];
    const nodes: HTMLElement[] = [topBar, dockEl, subtitleWrap];
    if (!tunePanel.hidden) nodes.push(tunePanel);
    if (!challengeEl.hidden) nodes.push(challengeEl);
    for (const node of nodes) {
      const rect = node.getBoundingClientRect();
      if (rect.width > 0 && rect.height > 0) {
        rects.push({
          left: rect.left,
          top: rect.top,
          width: rect.width,
          height: rect.height,
        });
      }
    }
    return rects;
  }

  function layoutCallouts(): void {
    const viewport = {
      width: window.innerWidth || 1280,
      height: window.innerHeight || 720,
    };
    calloutLayer.layout(
      (target) => {
        if (controller === null) return null;
        try {
          return controller.getCalloutPos(target);
        } catch (error) {
          recordShellIssue("callout", target, error);
          return null;
        }
      },
      chromeRects(),
      viewport,
    );
    const topHeight = topBar.getBoundingClientRect().height;
    root.style.setProperty("--sd-top-height", `${topHeight.toFixed(1)}px`);
  }

  function calloutItems(next: DirectorState): CalloutItem[] {
    const step = story.steps[next.step];
    if (step === undefined) return [];
    // Two per step is the budget the layout is drawn for. Validation of the
    // story is a separate gate; until it rejects a third callout here, the
    // shell keeps drawing two and says so in the diagnostics rather than
    // dropping the third silently.
    if (step.callouts.length > 2) {
      recordShellIssue(
        "callout-cap",
        `step:${step.step}`,
        new Error(`${step.callouts.length} callouts; the shell draws at most 2`),
      );
    }
    const texts = next.resolved.texts.callouts;
    return step.callouts.slice(0, 2).map((callout, index) => ({
      target: callout.target,
      label: texts[index]?.label ?? callout.label,
      place: callout.place,
    }));
  }

  function successText(next: DirectorState): string {
    const step = story.steps[next.step];
    if (step?.tryOut === undefined) return "";
    try {
      return renderText(step.tryOut.success, next.sim).text;
    } catch (error) {
      recordShellIssue("challenge-success", `step:${step.step}`, error);
      return "Verified against the live model.";
    }
  }

  /**
   * The subtitle clamps its height on small touch screens. When the text
   * overflows, a small marker says there is more to read; it is hidden once
   * the reader reaches the end of the text.
   */
  function syncSubtitleCue(): void {
    const overflow = subtitleEl.scrollHeight > subtitleEl.clientHeight + 1;
    const atEnd =
      subtitleEl.scrollTop + subtitleEl.clientHeight >= subtitleEl.scrollHeight - 2;
    subtitleMore.hidden = !overflow || atEnd;
  }

  function focusFirstControl(): void {
    const first = tunePanel.querySelector<HTMLInputElement>("input[data-control]");
    if (first !== null) first.focus();
  }

  function openTune(): void {
    if (!state.controlsOpen) commit({ type: "toggleControls", open: true });
    focusFirstControl();
  }

  function toggleTune(): void {
    const open = !state.controlsOpen;
    const focusInside = tunePanel.contains(document.activeElement);
    commit({ type: "toggleControls" });
    if (open) {
      focusFirstControl();
    } else if (focusInside && tuneBtn !== null) {
      tuneBtn.focus();
    }
  }

  function focusStepPill(index: number): void {
    const pill = stepsNav.querySelector<HTMLButtonElement>(
      `.sd-step[data-step="${index}"]`,
    );
    if (pill !== null) pill.focus();
  }

  function syncTune(next: DirectorState): void {
    for (const control of story.controls) {
      const escapedId = CSS.escape(control.id);
      const input = tunePanel.querySelector<HTMLInputElement>(
        `input[data-control="${escapedId}"]`,
      );
      const out = tunePanel.querySelector<HTMLElement>(
        `[data-control-val="${escapedId}"]`,
      );
      const raw = next.params[control.id];
      const value = raw === undefined ? control.min : raw;
      if (input !== null && input.value !== String(value)) {
        input.value = String(value);
      }
      if (out !== null) out.textContent = formatControlValue(control, value);
    }
  }

  /**
   * Keep the bottom chrome stacked without overlap: the tune panel sits
   * above the dock when open, and the subtitle sits above whatever is
   * highest. The dock wraps at narrow widths, so its height is measured,
   * not assumed.
   */
  function layoutSubtitle(): void {
    const dockTop = dockEl.getBoundingClientRect().top;
    const gap = 8;
    let top = dockTop;
    if (!tunePanel.hidden) {
      tunePanel.style.bottom = `${Math.round(window.innerHeight - dockTop + gap)}px`;
      const tuneTop = tunePanel.getBoundingClientRect().top;
      if (tuneTop < top) top = tuneTop;
    }
    subtitleWrap.style.bottom = `${Math.max(16, Math.round(window.innerHeight - top + gap))}px`;
  }

  function render(next: DirectorState): void {
    document.documentElement.dataset.theme = next.theme;
    document.body.dataset.theme = next.theme;
    document.body.dataset.controlsOpen = String(next.controlsOpen);

    for (const button of stepsNav.querySelectorAll<HTMLButtonElement>(".sd-step")) {
      if (Number(button.dataset.step) === next.step) {
        button.setAttribute("aria-current", "step");
      } else {
        button.removeAttribute("aria-current");
      }
    }

    const telemetrySignature = next.telemetry
      .map((item) => `${item.label}\u0000${item.value}`)
      .join("\u0001");
    if (telemetrySignature !== lastTelemetry) {
      lastTelemetry = telemetrySignature;
      const fragment = document.createDocumentFragment();
      for (const item of next.telemetry) {
        const span = document.createElement("span");
        span.className = "sd-tel-item";
        const label = document.createElement("span");
        label.className = "sd-tel-label";
        label.textContent = item.label;
        const value = document.createElement("span");
        value.className = "sd-tel-val";
        value.textContent = item.value;
        span.append(label, value);
        fragment.append(span);
      }
      telemetryEl.replaceChildren(fragment);
    }

    playBtn.dataset.playing = String(next.playing);
    playBtn.setAttribute(
      "aria-label",
      next.playing ? "Pause narration" : "Play narration",
    );
    const playLabel = playBtn.querySelector(".sd-play-label");
    if (playLabel !== null) playLabel.textContent = next.playing ? "Pause" : "Play";

    soundBtn.setAttribute("aria-pressed", String(next.soundOn));
    soundBtn.setAttribute("aria-label", next.soundOn ? "Sound" : "Muted");
    const soundLabel = soundBtn.querySelector("span:not(.sd-util-glyph)");
    if (soundLabel !== null) {
      soundLabel.textContent = next.soundOn ? "Sound" : "Muted";
    }
    const wave = soundBtn.querySelector(".sd-sound-wave");
    if (wave instanceof SVGElement) {
      wave.style.opacity = next.soundOn ? "1" : "0.2";
    }

    captionsBtn.setAttribute("aria-pressed", String(next.captionsOpen));
    subtitleEl.dataset.captions = next.captionsOpen ? "on" : "off";
    subtitleTextEl.textContent = next.resolved.texts.narration;
    const ratio =
      next.duration > 0
        ? Math.min(1, Math.max(0, next.playhead / next.duration))
        : 0;
    progressFill.style.width = `${(ratio * 100).toFixed(1)}%`;

    const themeLabel = themeBtn.querySelector("span");
    if (themeLabel !== null) {
      themeLabel.textContent = next.theme === "dark" ? "Light" : "Dark";
    }
    themeBtn.setAttribute(
      "aria-label",
      next.theme === "dark" ? "Switch to light theme" : "Switch to dark theme",
    );

    for (const button of root.querySelectorAll<HTMLButtonElement>(".sd-mode-btn")) {
      button.setAttribute(
        "aria-pressed",
        String(button.dataset.mode === next.mode),
      );
    }
    for (const button of root.querySelectorAll<HTMLButtonElement>(".sd-variant-btn")) {
      button.setAttribute(
        "aria-pressed",
        String(button.dataset.variant === next.variant),
      );
    }

    tunePanel.hidden = !next.controlsOpen;
    tuneBtn?.setAttribute("aria-pressed", String(next.controlsOpen));
    syncTune(next);

    const step = story.steps[next.step];
    const tryOut = step?.tryOut;
    const active = tryOut !== undefined && next.challengeVisible;
    challengeEl.hidden = !active;
    challengeEl.dataset.verified = String(next.challengeVerified);
    if (tryOut !== undefined) {
      challengePromptEl.textContent =
        next.resolved.texts.challenge ?? tryOut.prompt;
      const offersTune =
        !next.challengeVerified && story.controls.length > 0;
      challengeTuneBtn.hidden = !offersTune;
      challengeNoteEl.textContent = next.challengeVerified
        ? successText(next)
        : offersTune
          ? "; the check runs live."
          : "The check runs live against the model.";
      continueBtn.textContent =
        next.step < story.steps.length - 1 ? "Continue" : "Finish";
    }

    const items = calloutItems(next);
    const calloutSignature = items
      .map((item) => `${item.target}\u0000${item.label}\u0000${item.place ?? ""}`)
      .join("\u0001");
    if (calloutSignature !== lastCallouts) {
      lastCallouts = calloutSignature;
      calloutLayer.rebuild(items);
    }

    layoutSubtitle();
    layoutCallouts();
    syncSubtitleCue();
  }

  function writeHash(next: DirectorState): void {
    const hash = `#step=${hashStepNumber(next.step)}&theme=${next.theme}&variant=${encodeURIComponent(next.variant)}&mode=${next.mode}`;
    if (window.location.hash === hash) return;
    try {
      window.history.replaceState(null, "", hash);
    } catch {
      // Some file URLs refuse replaceState; the page still works without it.
    }
  }

  function commit(action: DirectorAction): void {
    const before = state;
    const next = reduce(explanation, clips, state, action);
    if (next === state) return;
    state = next;
    if (action.type === "seekTime" && audio !== null) {
      try {
        audio.currentTime = state.playhead;
      } catch {
        // The clip's metadata is not ready; the clock stays authoritative.
      }
    }
    applyState(before, state);
    render(state);
    writeHash(state);
  }

  function resetCamera(): void {
    if (controller === null) return;
    try {
      controller.resetCamera();
    } catch (error) {
      recordShellIssue("reset-camera", "view", error);
    }
    const step = story.steps[state.step];
    if (step !== undefined) {
      try {
        controller.setCamera(step.camera.preset, step.camera.zoom);
      } catch (error) {
        recordShellIssue("set-camera", `step:${step.step}`, error);
      }
    }
    // A reset is not a state commit: there is no before/after pair, and the
    // camera was just re-targeted, so it settles whenever reduce is on.
    if (needsSettle(null, state)) settleScene(state);
  }

  function applyHash(): void {
    const hash = readHash();
    if (hash.theme !== undefined) commit({ type: "setTheme", theme: hash.theme });
    if (hash.mode !== undefined) commit({ type: "setMode", mode: hash.mode });
    if (hash.variant !== undefined) {
      commit({ type: "setVariant", variant: hash.variant });
    }
    if (hash.step !== undefined) commit({ type: "seekStep", step: hash.step });
  }

  function onKeyDown(event: KeyboardEvent): void {
    if (event.metaKey || event.ctrlKey || event.altKey) return;
    const target = event.target;
    const tag = target instanceof HTMLElement ? target.tagName : "";
    // A range input claims arrows and Home/End; the transport and the letter
    // shortcuts are not its own keys, so they keep working while Tune holds
    // focus. Other inputs keep the keyboard entirely.
    const isRange =
      target instanceof HTMLInputElement && target.type === "range";
    if (tag === "TEXTAREA" || tag === "SELECT") return;
    if (tag === "INPUT" && !isRange) return;
    switch (event.key) {
      case "ArrowRight":
        if (isRange) break;
        event.preventDefault();
        commit({ type: "seekStep", step: state.step + 1 });
        break;
      case "ArrowLeft":
        if (isRange) break;
        event.preventDefault();
        commit({ type: "seekStep", step: state.step - 1 });
        break;
      case " ":
        if (tag !== "BUTTON") {
          event.preventDefault();
          commit({ type: "setPlaying", playing: !state.playing });
        }
        break;
      case "r":
      case "R":
        event.preventDefault();
        resetCamera();
        break;
      case "t":
      case "T":
        if (story.controls.length > 0) {
          event.preventDefault();
          toggleTune();
        }
        break;
      case "d":
      case "D":
        event.preventDefault();
        commit({
          type: "setTheme",
          theme: state.theme === "dark" ? "light" : "dark",
        });
        break;
      case "m":
      case "M":
        event.preventDefault();
        commit({ type: "toggleSound" });
        break;
      case "c":
      case "C":
        event.preventDefault();
        commit({ type: "toggleCaptions" });
        break;
      default:
        break;
    }
  }

  function onResize(): void {
    if (controller !== null) {
      try {
        controller.resize();
      } catch (error) {
        recordShellIssue("resize", "window", error);
      }
    }
    if (needsSettle(null, state)) settleScene(state);
    layoutSubtitle();
    layoutCallouts();
    syncSubtitleCue();
  }

  function onMotionChange(event: MediaQueryListEvent): void {
    commit({ type: "setReducedMotion", reduced: event.matches });
  }

  stepsNav.addEventListener("click", (event) => {
    const target = event.target;
    const button =
      target instanceof Element
        ? target.closest<HTMLButtonElement>(".sd-step")
        : null;
    if (button === null) return;
    commit({ type: "seekStep", step: Number(button.dataset.step) });
  });

  themeBtn.addEventListener("click", () => {
    commit({
      type: "setTheme",
      theme: state.theme === "dark" ? "light" : "dark",
    });
  });
  soundBtn.addEventListener("click", () => commit({ type: "toggleSound" }));
  captionsBtn.addEventListener("click", () => commit({ type: "toggleCaptions" }));
  prevBtn.addEventListener("click", () =>
    commit({ type: "seekStep", step: state.step - 1 }),
  );
  playBtn.addEventListener("click", () =>
    commit({ type: "setPlaying", playing: !state.playing }),
  );
  nextBtn.addEventListener("click", () =>
    commit({ type: "seekStep", step: state.step + 1 }),
  );
  resetBtn.addEventListener("click", resetCamera);
  tuneBtn?.addEventListener("click", toggleTune);

  root.addEventListener("click", (event) => {
    const target = event.target;
    if (!(target instanceof Element)) return;
    const modeButton = target.closest<HTMLButtonElement>(".sd-mode-btn");
    if (modeButton !== null) {
      const mode = modeButton.dataset.mode;
      if (mode === "2d" || mode === "3d") commit({ type: "setMode", mode });
      return;
    }
    const variantButton = target.closest<HTMLButtonElement>(".sd-variant-btn");
    if (variantButton !== null) {
      const name = variantButton.dataset.variant;
      if (name !== undefined) commit({ type: "setVariant", variant: name });
    }
  });

  tunePanel.addEventListener("input", (event) => {
    const target = event.target;
    if (!(target instanceof HTMLInputElement)) return;
    const id = target.dataset.control;
    if (id === undefined) return;
    const value = Number(target.value);
    if (!Number.isFinite(value)) return;
    commit({ type: "setSim", patch: { [id]: value } });
  });

  challengeTuneBtn.addEventListener("click", openTune);

  continueBtn.addEventListener("click", () => {
    const outcome = continueOutcome(state.step, story.steps.length - 1);
    // Move focus before the card hides: a hidden ancestor would otherwise
    // drop focus to the body.
    focusStepPill(outcome.focusStep);
    if (outcome.action === "next") {
      commit({ type: "seekStep", step: state.step + 1 });
    } else {
      commit({ type: "dismissChallenge" });
    }
  });

  subtitleEl.addEventListener("scroll", syncSubtitleCue, { passive: true });

  window.addEventListener("keydown", onKeyDown);
  window.addEventListener("resize", onResize);
  window.addEventListener("hashchange", applyHash);
  motionQuery.addEventListener("change", onMotionChange);

  /** The audio's own clock while it plays; null when a wall clock must run. */
  function mediaSeconds(): number | null {
    if (audio === null) return null;
    if (audio.paused || audio.ended) return null;
    if (audio.readyState < 1 || audio.seeking) return null;
    const current = audio.currentTime;
    return Number.isFinite(current) ? current : null;
  }

  /**
   * The playhead's clock. Narration keeps playing under reduced motion and
   * in a hidden tab, so neither the scene's ticks nor rAF can be the only
   * clock: the audio element's currentTime is the time that was actually
   * heard, and a throttled timer carries the transport when no clip is
   * playing. The scene is handed zero under reduced motion (sceneDelta).
   */
  function advanceTransport(): void {
    if (!state.playing) {
      lastClock = performance.now();
      return;
    }
    const now = performance.now();
    const media = mediaSeconds();
    if (media !== null) {
      commit({ type: "tick", dt: media - state.playhead });
    } else if (audio === null) {
      // No clip is playing (sound off, no audio, or the clip failed): the
      // wall clock carries the transport, including across a hidden tab
      // where the timer above is throttled but still fires.
      commit({ type: "tick", dt: Math.max(0, (now - lastClock) / 1000) });
    }
    // With an element attached but no readable media time it is loading or
    // seeking; the playhead holds rather than running ahead of what is heard.
    lastClock = now;
  }

  function frame(now: number): void {
    const dt = Math.min(0.1, Math.max(0, (now - lastFrame) / 1000));
    lastFrame = now;
    advanceTransport();
    const sceneDt = sceneDelta(state, dt);
    if (controller !== null) {
      try {
        controller.update(
          sceneDt,
          state.sim,
          { ...state.params },
          stepNumber(state),
        );
      } catch (error) {
        recordShellIssue("scene-update", `step:${state.step}`, error);
      }
    }
    layoutCallouts();
    raf = window.requestAnimationFrame(frame);
  }

  function diagnostics(): Diagnostics {
    const primitives: string[] = [];
    for (const mode of state.modes) {
      const scene = explanation.scenes[mode];
      for (const name of scene?.PRIMITIVES ?? []) {
        if (!primitives.includes(name)) primitives.push(name);
      }
    }
    const steps: StepDiagnostic[] = story.steps.map((step) => ({
      step: step.step,
      title: step.title,
      tab: step.tab,
      callouts: step.callouts.map((callout) => callout.target),
      focus: step.focus,
      reveal: step.reveal ?? null,
      camera: step.camera.preset,
      hasTryOut: step.tryOut !== undefined,
    }));
    const challenges = story.steps
      .filter((step) => step.tryOut !== undefined)
      .map((step) => ({ step: step.step, reachable: step.tryOut?.reachable ?? [] }));
    return {
      primitives,
      modes: [...state.modes],
      variants: story.variants.map((variant) => variant.name),
      steps,
      challenges,
      compileErrors: [],
      runtimeIssues: [...state.issues, ...shellIssues],
    };
  }

  const api = createStudioApi({
    sceneId: story.sceneId,
    getState: () => state,
    getCalloutBoxes: () => calloutLayer.boxes(),
    getAppliedTarget: () => {
      if (controller === null) return null;
      try {
        return controller.appliedTarget?.() ?? null;
      } catch (error) {
        recordShellIssue("scene-applied-target", `step:${state.step}`, error);
        return null;
      }
    },
    getDrawn: () => {
      if (controller === null) return null;
      try {
        // Required by the contract, but a scene written against the older
        // shape still mounts; read it defensively so the check names the
        // missing count instead of the shell throwing on it.
        return controller.drawn?.() ?? null;
      } catch (error) {
        recordShellIssue("scene-drawn", `step:${state.step}`, error);
        return null;
      }
    },
    dispatch: (action) => commit(action),
    diagnostics,
  });

  applyState(null, state);
  render(state);
  lastFrame = performance.now();
  lastClock = lastFrame;
  raf = window.requestAnimationFrame(frame);
  // rAF stops in a hidden tab and reduced motion must not freeze the clock
  // that the narration is still driving, so the transport also runs on a
  // timer. It is a no-op while paused.
  clockTimer = window.setInterval(advanceTransport, 250);

  return {
    api,
    destroy(): void {
      window.cancelAnimationFrame(raf);
      window.clearInterval(clockTimer);
      window.removeEventListener("keydown", onKeyDown);
      window.removeEventListener("resize", onResize);
      window.removeEventListener("hashchange", applyHash);
      motionQuery.removeEventListener("change", onMotionChange);
      stopAudio();
      if (controller !== null) {
        try {
          controller.dispose();
        } catch (error) {
          recordShellIssue("scene-dispose", "destroy", error);
        }
        controller = null;
      }
      calloutLayer.destroy();
      root.replaceChildren();
    },
  };
}
