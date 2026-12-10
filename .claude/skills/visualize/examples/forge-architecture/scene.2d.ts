import {
  createEditorialStage,
  type StripItemSpec,
  type TrackTileSpec,
} from "../../kit/engine-c/engine-c.ts";
import type { Params, SceneModule, Sim } from "../../kit/model/types.ts";

/**
 * The 2D tactile stage: six stations as stage nodes, the socket and the frame
 * stream as flow pipes, the frame sequence as a strip, the call sequence as a
 * track, and the tool result as an arc back to the engine.
 */
const W = 1120; const H = 640;
const CAMERA_PRESETS = {
  overview: { x: 560, y: 320, zoom: 1 },
  composer: { x: 220, y: 316, zoom: 1.15 },
  socket: { x: 360, y: 316, zoom: 1.15 },
  session: { x: 420, y: 316, zoom: 1.15 },
  engine: { x: 620, y: 316, zoom: 1.15 },
  tools: { x: 780, y: 316, zoom: 1.15 },
  board: { x: 940, y: 316, zoom: 1.15 },
  frames: { x: 560, y: 170, zoom: 1.1 },
  calls: { x: 560, y: 480, zoom: 1.1 },
};

function valueOf(sim: Sim, params: Params, key: string): number {
  const held = sim[key];
  if (held !== undefined && Number.isFinite(held.value)) return held.value;
  const raw = params[key];
  return raw !== undefined && Number.isFinite(raw) ? raw : 0;
}

function frameItems(calls: number, step: number): StripItemSpec[] {
  const items: StripItemSpec[] = [
    { id: "frame_init", key: "in", active: step === 3, occupied: true, accent: step === 3 ? "cobalt" : null },
  ];
  for (let index = 0; index < calls; index += 1) {
    items.push(
      { id: `frame_use_${index}`, key: `u${index + 1}`, active: step === 4 && index === 0, occupied: true, accent: step === 4 && index === 0 ? "teal" : null },
      { id: `frame_result_${index}`, key: `r${index + 1}`, active: step === 5 && index === calls - 1, occupied: true, accent: step === 5 && index === calls - 1 ? "orange" : null },
    );
  }
  items.push(
    { id: "frame_final", key: "fin", active: step === 6, occupied: true, accent: step === 6 ? "teal" : null },
    { id: "frame_end", key: "end", active: step === 6, occupied: true, accent: step === 6 ? "orange" : null },
  );
  return items;
}

function callTiles(calls: number, step: number): TrackTileSpec[] {
  const tiles: TrackTileSpec[] = [];
  for (let index = 0; index < calls; index += 1) {
    const active = (step === 4 && index === 0) || (step === 5 && index === calls - 1);
    tiles.push({
      id: `call_${index}`, key: `C${index + 1}`, sublabel: "tool",
      state: active ? "active" : "idle",
      accent: step === 5 && index === calls - 1 ? "orange" : null,
    });
  }
  return tiles;
}

const scene: SceneModule = {
  PRIMITIVES: ["stageNode", "flowPipe", "strip", "track", "arcLink"],
  mount(canvas, ctx) {
    const stage = createEditorialStage(canvas, {
      width: W, height: H, grid: 16, theme: ctx.theme,
      cameraPresets: CAMERA_PRESETS, initialCamera: "overview",
    });
    let lastPreset = "overview";
    let lastZoom: number | undefined;
    function applyCamera(): void {
      const narrow = canvas.clientWidth > 0 && canvas.clientWidth < 700;
      stage.setCamera(lastPreset, narrow ? (lastZoom ?? 1) * 2.1 : lastZoom);
    }
    function syncScene(sim: Sim, params: Params, step: number): void {
      const calls = Math.max(0, Math.round(valueOf(sim, params, "toolCalls")));
      const items = frameItems(calls, step);
      const itemW = 64;
      const itemGap = 8;
      const stripW = items.length * itemW + Math.max(0, items.length - 1) * itemGap;
      stage.strip("frames", {
        x: Math.round((W - stripW) / 2), y: 150, eyebrow: "FRAME STREAM",
        items, itemW, itemH: 44, gap: itemGap, group: "frames", visible: true,
      });
      stage.stageNode("composer", {
        x: 40, y: 280, w: 150, h: 72, value: "composer", sublabel: "the page",
        state: step <= 2 ? "active" : "idle", accent: step <= 2 ? "cobalt" : null,
        group: "client", visible: true,
      });
      stage.stageNode("session", {
        x: 260, y: 280, w: 150, h: 72, value: "session", sublabel: "session task",
        state: step === 3 ? "active" : "idle", accent: step === 3 ? "teal" : null,
        group: "server", visible: true,
      });
      stage.stageNode("engine", {
        x: 480, y: 280, w: 150, h: 72, value: "engine", sublabel: "the child",
        state: step >= 3 && step <= 6 ? "active" : "idle",
        accent: step >= 3 && step <= 6 ? "teal" : null, group: "server", visible: true,
      });
      stage.stageNode("tools", {
        x: 700, y: 280, w: 150, h: 72, value: "tools", sublabel: "tool call",
        state: step === 4 || step === 5 ? "active" : "idle",
        accent: step === 4 || step === 5 ? "teal" : null, group: "server", visible: true,
      });
      stage.stageNode("board", {
        x: 920, y: 280, w: 150, h: 72, value: "board", sublabel: "the turn",
        state: step === 7 ? "active" : "idle", accent: step === 7 ? "orange" : null,
        group: "view", visible: true,
      });
      stage.flowPipe("socket", {
        from: "composer", to: "session", label: "socket", active: step === 2,
        accent: step === 2 ? "cobalt" : null, group: "flows", visible: true,
      });
      stage.flowPipe("stream", {
        from: "session", to: "board", label: "frame stream",
        active: step === 4 || step === 5 || step === 6, accent: "teal",
        laneOffset: 92, group: "flows", visible: true,
      });
      const slots = Math.max(1, calls);
      const slotW = 110;
      const slotGap = 18;
      const trackW = slots * slotW + (slots - 1) * slotGap;
      stage.track("calls", {
        x: Math.round((W - trackW) / 2), y: 450, eyebrow: "CALL SEQUENCE", slots,
        tiles: callTiles(calls, step), slotW, slotH: 74, gap: slotGap,
        leftTick: "first", rightTick: "last", group: "calls", visible: true,
      });
      if (calls > 0) {
        stage.arcLink("tool_result", {
          from: "tools", to: "engine", active: step === 5, pulse: step === 5,
          accent: step === 5 ? "orange" : null, curveDip: 40, group: "flows", visible: true,
        });
      }
      const active = new Set<string>([
        "composer", "socket", "session", "engine", "tools", "board",
        "frames", "calls", "stream",
      ]);
      if (calls > 0) active.add("tool_result");
      stage.removeMissing(active);
    }
    return {
      setFocus(ids, _accents) { stage.setFocus(ids, null); },
      setReveal(ids) { stage.setReveal(ids); },
      setCamera(preset, zoom) { lastPreset = preset; lastZoom = zoom; applyCamera(); },
      resetCamera() { stage.resetCamera(); },
      setTheme(theme) { stage.setTheme(theme); },
      resize() { stage.resize(); applyCamera(); },
      getCalloutPos(id) { return stage.projectAnchor(id); },
      update(dt, sim, params, step) {
        const safeDt = Number.isFinite(dt) ? Math.max(0, Math.min(0.1, dt)) : 0.016;
        syncScene(sim, params, step);
        stage.render(safeDt);
      },
      dispose() { stage.destroy(); },
    };
  },
};

export default scene;
