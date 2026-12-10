import * as THREE from "three";
import {
  createStudioStage,
  type CameraPresetConfig,
} from "../../kit/engine-a/engine-a.ts";
import {
  billboard, link, nodeBlock, region, registerSpatialPart, stack,
} from "../../kit/spatial/index.ts";
import type { Params, SceneModule, Sim } from "../../kit/model/types.ts";

/**
 * The 3D stage: six node blocks on a two-column grid, a region per stage
 * group, a link with packets for the frame stream, a stack of frame plates,
 * and billboards for the title and the live call count.
 */

type NodeId = "composer" | "socket" | "session" | "engine" | "tools" | "board";
const NODE_IDS: NodeId[] = ["composer", "socket", "session", "engine", "tools", "board"];
const NODE_POSITIONS: Record<NodeId, [number, number, number]> = {
  composer: [-1.25, 2.2, 0],
  socket: [1.25, 2.2, 0],
  session: [-1.25, 0.2, 0],
  engine: [1.25, 0.2, 0],
  tools: [-1.25, -1.8, 0],
  board: [1.25, -1.8, 0],
};
const NODE_LABELS: Record<NodeId, string> = {
  composer: "composer", socket: "socket", session: "session task",
  engine: "engine", tools: "tools", board: "board",
};
const NODE_ACCENTS: Record<NodeId, "cobalt" | "teal" | "orange"> = {
  composer: "cobalt", socket: "cobalt", session: "teal",
  engine: "teal", tools: "teal", board: "orange",
};
const NODE_SIZE: [number, number, number] = [1.0, 0.5, 0.9];
const FRAME_PLATE: [number, number, number] = [0.9, 0.14, 0.7];
const CAMERA_PRESETS: Record<string, CameraPresetConfig> = {
  overview: { position: [0, 4.5, 12], target: [0, 0, 0], zoom: 1.0 },
  composer: { position: [-1.25, 4.8, 10], target: [-1.25, 2.2, 0], zoom: 1.0 },
  socket: { position: [1.25, 4.8, 10], target: [1.25, 2.2, 0], zoom: 1.0 },
  session: { position: [-1.25, 2.8, 10], target: [-1.25, 0.2, 0], zoom: 1.15 },
  engine: { position: [1.25, 2.8, 10], target: [1.25, 0.2, 0], zoom: 1.1 },
  tools: { position: [-1.25, 0.8, 10], target: [-1.25, -1.8, 0], zoom: 1.15 },
  board: { position: [1.25, 0.8, 10], target: [1.25, -1.8, 0], zoom: 1.15 },
  frames: { position: [-1.0, -0.8, 10], target: [-1.0, -3.4, 0], zoom: 1.1 },
  calls: { position: [1.3, -0.8, 10], target: [1.3, -3.4, 0], zoom: 1.1 },
};

function valueOf(sim: Sim, params: Params, key: string): number {
  const held = sim[key];
  if (held !== undefined && Number.isFinite(held.value)) return held.value;
  const raw = params[key];
  return raw !== undefined && Number.isFinite(raw) ? raw : 0;
}

function stackHeight(count: number, plateHeight: number): number {
  return count * plateHeight + Math.max(0, count - 1) * 0.06;
}

const scene: SceneModule = {
  PRIMITIVES: ["nodeBlock", "link", "stack", "region", "billboard"],
  mount(canvas, ctx) {
    const stage = createStudioStage(canvas, {
      theme: ctx.theme, frustumSize: 12, cameraPresets: CAMERA_PRESETS,
      initialCamera: "overview", pixelRatioCap: 2,
    });
    let lastPreset = "overview";
    let lastZoom: number | undefined;
    function applyCamera(): void {
      const narrow = canvas.clientWidth > 0 && canvas.clientWidth < 700;
      stage.goToCamera(lastPreset, narrow ? (lastZoom ?? 1) * 0.9 : lastZoom);
    }
    for (const id of NODE_IDS) {
      registerSpatialPart(stage, id, nodeBlock({
        label: NODE_LABELS[id], position: NODE_POSITIONS[id],
        size: NODE_SIZE, theme: ctx.theme,
      }), { accent: NODE_ACCENTS[id] });
    }
    registerSpatialPart(stage, "client", region({
      label: "client", position: [0, 2.2, 0], size: [4.0, 1.5, 1.2], theme: ctx.theme,
    }));
    registerSpatialPart(stage, "server", region({
      label: "server", position: [0, 0.2, 0], size: [4.0, 1.5, 1.2], theme: ctx.theme,
    }));
    registerSpatialPart(stage, "view", region({
      label: "view", position: [0, -1.8, 0], size: [4.0, 1.5, 1.2], theme: ctx.theme,
    }));
    const streamPart = link({
      from: [1.25, 0.4, 0], to: [1.25, -1.8, 0], label: "frame stream",
      packets: 3, flowColor: "teal", radius: 0.08, theme: ctx.theme,
    });
    registerSpatialPart(stage, "stream", streamPart, { accent: "teal" });
    registerSpatialPart(stage, "title", billboard({
      text: "one agent turn", position: [0, 4.2, 0], height: 0.45, theme: ctx.theme,
    }));
    const framesContainer = new THREE.Group();
    framesContainer.name = "frames_container";
    framesContainer.position.set(-1.0, -3.4, 0);
    let framesCount = -1;
    function rebuildFrames(count: number): void {
      const clamped = Math.max(1, Math.round(count));
      if (clamped === framesCount) return;
      framesCount = clamped;
      for (const child of [...framesContainer.children]) framesContainer.remove(child);
      framesContainer.add(stack({
        label: "frames", count: clamped, size: FRAME_PLATE, theme: ctx.theme,
      }).object);
      stage.registerPart("frames", framesContainer, {
        anchor: [0, stackHeight(clamped, FRAME_PLATE[1]) / 2, 0], accent: "teal",
      });
    }
    const callsContainer = new THREE.Group();
    callsContainer.name = "calls_container";
    callsContainer.position.set(1.3, -3.4, 0);
    let callsCount = -1;
    function rebuildCalls(count: number): void {
      const clamped = Math.max(0, Math.round(count));
      if (clamped === callsCount) return;
      callsCount = clamped;
      for (const child of [...callsContainer.children]) callsContainer.remove(child);
      callsContainer.add(billboard({
        text: `tool calls: ${clamped}`, height: 0.32, theme: ctx.theme,
      }).object);
      stage.registerPart("calls", callsContainer, { anchor: [0, -0.16, 0], accent: "orange" });
    }
    return {
      setFocus(ids, _accents) { stage.setFocus(ids, undefined); },
      setReveal(ids) { stage.setReveal(ids); },
      setCamera(preset, zoom) { lastPreset = preset; lastZoom = zoom; applyCamera(); },
      resetCamera() { stage.resetCamera(); },
      setTheme(theme) { stage.setTheme(theme); },
      resize() { stage.resize(); applyCamera(); },
      getCalloutPos(id) { return stage.projectAnchor(id); },
      update(dt, sim, params, _step) {
        const safeDt = Number.isFinite(dt) ? Math.max(0, Math.min(0.1, dt)) : 0.016;
        const calls = Math.max(0, Math.round(valueOf(sim, params, "toolCalls")));
        const frames = Math.max(1, Math.round(valueOf(sim, params, "frames") || 3 + 2 * calls));
        rebuildCalls(calls);
        rebuildFrames(frames);
        streamPart.update?.(safeDt);
        stage.render(safeDt);
      },
      dispose() { stage.dispose(); },
    };
  },
};

export default scene;
