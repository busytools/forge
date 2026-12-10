import * as THREE from "three";
import {
  createStudioStage,
  type AccentKey,
  type CameraPresetConfig,
} from "../../kit/engine-a/engine-a.ts";
import {
  billboard, link, nodeBlock, region, registerSpatialPart, rethemeLabels,
} from "../../kit/spatial/index.ts";
import type {
  Params,
  SceneController,
  SceneModule,
  Sim,
} from "../../kit/model/types.ts";

/**
 * The 3D stage: the client row, the server row (the session task, the engine
 * and the tools), a frames row with the result plate, and the transcript
 * below. The frame stream runs from the engine to the result plate. The tools
 * block exists only when the turn calls a tool, so the quick variant draws no
 * tool exchange.
 */

type NodeId = "composer" | "socket" | "session" | "engine" | "tools" | "transcript";
const NODE_IDS: NodeId[] = ["composer", "socket", "session", "engine", "tools", "transcript"];
const NODE_POSITIONS: Record<NodeId, [number, number, number]> = {
  composer: [-0.7, 3.5, 0],
  socket: [1.3, 3.5, 0],
  // The server row sits a little lower so the server band's top-left label
  // and the session block's label clear each other instead of touching.
  session: [-1.5, 1.2, 0],
  engine: [1.5, 1.2, 0],
  tools: [0, 0.65, 0],
  transcript: [0, -2.9, 0],
};
const NODE_LABELS: Record<NodeId, string> = {
  composer: "composer", socket: "socket", session: "session task",
  engine: "engine", tools: "tools", transcript: "transcript",
};
const NODE_ACCENTS: Record<NodeId, "cobalt" | "teal" | "orange"> = {
  composer: "cobalt", socket: "cobalt", session: "teal",
  engine: "teal", tools: "teal", transcript: "orange",
};
const NODE_SIZE: [number, number, number] = [1.0, 0.5, 0.9];
const RESULT_POSITION: [number, number, number] = [0, -1.3, 0];
const FRAMES_POSITION: [number, number, number] = [1.7, -1.3, 0];
const CALLS_POSITION: [number, number, number] = [-1.7, -1.3, 0];
const CAMERA_PRESETS: Record<string, CameraPresetConfig> = {
  overview: { position: [0, 4.2, 12], target: [0, 0.4, 0], zoom: 1.0 },
  composer: { position: [-0.7, 5.4, 10], target: [-0.7, 3.5, 0], zoom: 1.1 },
  socket: { position: [1.3, 5.4, 10], target: [1.3, 3.5, 0], zoom: 1.1 },
  session: { position: [-1.5, 3.4, 10], target: [-1.5, 1.5, 0], zoom: 1.1 },
  engine: { position: [0.7, 3.2, 10], target: [0.7, 1.1, 0], zoom: 0.95 },
  tools: { position: [0, 2.6, 10], target: [0, 0.65, 0], zoom: 1.1 },
  frames: { position: [0, 4.2, 12], target: [0, 0.4, 0], zoom: 1.0 },
  transcript: { position: [0, 4.2, 12], target: [0, 0.4, 0], zoom: 1.0 },
  frames_narrow: { position: [0, 3.7, 12], target: [0, -0.17, 0], zoom: 0.71 },
  transcript_narrow: { position: [0, 3.7, 12], target: [0, -0.17, 0], zoom: 0.71 },
  calls: { position: [-1.7, 1.0, 10], target: [-1.7, -1.3, 0], zoom: 1.1 },
};
const NARROW_ZOOM = 0.9;
const REVEALED = [
  "composer", "socket", "session", "engine", "tools", "transcript",
  "client", "server", "view", "stream", "frames", "calls", "frame_end",
];

function valueOf(sim: Sim, params: Params, key: string): number {
  const held = sim[key];
  if (held !== undefined && Number.isFinite(held.value)) return held.value;
  const raw = params[key];
  return raw !== undefined && Number.isFinite(raw) ? raw : 0;
}

const scene: SceneModule = {
  PRIMITIVES: ["nodeBlock", "link", "region", "billboard"],
  mount(canvas, ctx) {
    const stage = createStudioStage(canvas, {
      theme: ctx.theme, frustumSize: 12, cameraPresets: CAMERA_PRESETS,
      initialCamera: "overview", pixelRatioCap: 2,
    });
    let currentTheme = ctx.theme;
    let lastPreset = "overview";
    let lastZoom: number | undefined;
    function applyCamera(): void {
      const narrow = canvas.clientWidth > 0 && canvas.clientWidth < 700;
      const narrowName = `${lastPreset}_narrow`;
      if (narrow && CAMERA_PRESETS[narrowName] !== undefined) {
        stage.goToCamera(narrowName);
        return;
      }
      stage.goToCamera(lastPreset, narrow ? (lastZoom ?? 1) * NARROW_ZOOM : lastZoom);
    }
    for (const id of NODE_IDS) {
      registerSpatialPart(stage, id, nodeBlock({
        label: NODE_LABELS[id], position: NODE_POSITIONS[id],
        size: NODE_SIZE, theme: ctx.theme,
      }), { accent: NODE_ACCENTS[id] });
    }
    registerSpatialPart(stage, "client", region({
      label: "client", position: [0, 3.5, 0], size: [5.0, 1.3, 1.2], theme: ctx.theme,
    }));
    registerSpatialPart(stage, "server", region({
      label: "server", position: [0, 1.0, 0], size: [5.0, 2.2, 1.2], theme: ctx.theme,
    }));
    registerSpatialPart(stage, "view", region({
      label: "view", position: [0, -2.9, 0], size: [5.0, 1.3, 1.2], theme: ctx.theme,
    }));
    registerSpatialPart(stage, "frame_end", nodeBlock({
      label: "result", position: RESULT_POSITION, size: NODE_SIZE, theme: ctx.theme,
    }), { accent: "orange" });
    const streamPart = link({
      from: [2.0, 1.45, 0], to: [0.5, -1.05, 0], label: "frame stream",
      packets: 3, flowColor: "teal", radius: 0.08, theme: ctx.theme,
    });
    registerSpatialPart(stage, "stream", streamPart, { accent: "teal" });
    const framesContainer = new THREE.Group();
    framesContainer.name = "frames_container";
    framesContainer.position.set(...FRAMES_POSITION);
    stage.registerPart("frames", framesContainer, { anchor: [0, -0.16, 0], accent: "teal" });
    let framesCount = -1;
    function rebuildFrames(count: number): void {
      const clamped = Math.max(0, Math.round(count));
      if (clamped === framesCount) return;
      framesCount = clamped;
      for (const child of [...framesContainer.children]) framesContainer.remove(child);
      framesContainer.add(billboard({
        text: `frames: ${clamped}`, height: 0.32, theme: currentTheme,
      }).object);
    }
    const callsContainer = new THREE.Group();
    callsContainer.name = "calls_container";
    callsContainer.position.set(...CALLS_POSITION);
    stage.registerPart("calls", callsContainer, { anchor: [0, -0.16, 0], accent: "orange" });
    let callsCount = -1;
    function rebuildCalls(count: number): void {
      const clamped = Math.max(0, Math.round(count));
      if (clamped === callsCount) return;
      callsCount = clamped;
      for (const child of [...callsContainer.children]) callsContainer.remove(child);
      callsContainer.add(billboard({
        text: `tool calls: ${clamped}`, height: 0.32, theme: currentTheme,
      }).object);
    }
    const controller: SceneController = {
      setFocus(ids, accents) {
        // The story types accents as plain strings; their values are the
        // engine's own AccentKey set, which is the vocabulary a scene speaks.
        stage.setFocus(ids, accents as Record<string, AccentKey> | undefined);
      },
      setReveal(ids) { stage.setReveal(ids); },
      setCamera(preset, zoom) { lastPreset = preset; lastZoom = zoom; applyCamera(); },
      resetCamera() { stage.resetCamera(); },
      settle() { stage.settle(); },
      appliedTarget() { return stage.getAppliedTarget(); },
      drawn() { return stage.getDrawnCount(); },
      setTheme(theme) {
        currentTheme = theme;
        stage.setTheme(theme);
        rethemeLabels(stage.root, theme);
      },
      resize() { stage.resize(); applyCamera(); },
      getCalloutPos(id) { return stage.projectAnchor(id); },
      update(dt, sim, params, _step) {
        const safeDt = Number.isFinite(dt) ? Math.max(0, Math.min(0.1, dt)) : 0.016;
        const calls = Math.max(0, Math.round(valueOf(sim, params, "toolCalls")));
        const frames = Math.max(0, Math.round(valueOf(sim, params, "frames")));
        rebuildCalls(calls);
        rebuildFrames(frames);
        stage.setReveal(calls > 0 ? REVEALED : REVEALED.filter((id) => id !== "tools"));
        streamPart.update?.(safeDt);
        stage.render(safeDt);
      },
      dispose() { stage.dispose(); },
    };
    return controller;
  },
};

export default scene;
