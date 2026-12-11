import {
  createEditorialStage,
  type AccentKey,
  type StripItemSpec,
  type TrackTileSpec,
} from "../../kit/engine-c/engine-c.ts";
import type {
  Params,
  SceneController,
  SceneModule,
  Sim,
} from "../../kit/model/types.ts";

/**
 * The 2D tactile stage: five stations as stage nodes, the socket and the
 * frame stream as flow pipes, the conversational frame sequence as a strip,
 * the call sequence as a track, and the tool result as an arc back to the
 * engine. The tools station, the arc and the track exist only when the turn
 * calls a tool, so the quick variant draws no tool exchange.
 */
const W = 1120; const H = 640;
const NARROW_ZOOM = 1.2;
const STATION_Y = 280;
const STATION_W = 140;
const STATION_H = 72;
const STATIONS = {
  composer: 98,
  session: 294,
  engine: 490,
  tools: 686,
  transcript: 882,
} as const;
const CAMERA_PRESETS = {
  overview: { x: 560, y: 320, zoom: 1 },
  composer: { x: 168, y: 316, zoom: 1.15 },
  socket: { x: 266, y: 316, zoom: 1.15 },
  session: { x: 364, y: 316, zoom: 1.15 },
  engine: { x: 560, y: 316, zoom: 1.15 },
  tools: { x: 756, y: 316, zoom: 1.15 },
  transcript: { x: 560, y: 320, zoom: 1 },
  frames: { x: 560, y: 280, zoom: 1 },
  calls: { x: 560, y: 470, zoom: 1.1 },
};

function valueOf(sim: Sim, params: Params, key: string): number {
  const held = sim[key];
  if (held !== undefined && Number.isFinite(held.value)) return held.value;
  const raw = params[key];
  return raw !== undefined && Number.isFinite(raw) ? raw : 0;
}

/**
 * The conversational frame sequence: the prompt, then for each call an
 * assistant frame, a tool_use and a tool_result, then the final assistant
 * frame and the result. The init frame is not counted, so the strip's tile
 * count is the model's frame count.
 */
function frameItems(calls: number, step: number): StripItemSpec[] {
  const items: StripItemSpec[] = [
    {
      id: "frame_prompt", key: "p", active: step <= 2, occupied: true,
      accent: step <= 2 ? "cobalt" : null,
    },
  ];
  for (let index = 0; index < calls; index += 1) {
    items.push(
      {
        id: `frame_text_${index}`, key: `a${index + 1}`,
        active: step === 4 && index === 0, occupied: true,
        accent: step === 4 && index === 0 ? "teal" : null,
      },
      {
        id: `frame_use_${index}`, key: `u${index + 1}`,
        active: step === 4 && index === 0, occupied: true,
        accent: step === 4 && index === 0 ? "teal" : null,
      },
      {
        id: `frame_result_${index}`, key: `r${index + 1}`,
        active: step === 5 && index === 0, occupied: true,
        accent: step === 5 && index === 0 ? "orange" : null,
      },
    );
  }
  items.push(
    {
      id: "frame_final", key: "fin", active: step === 6, occupied: true,
      accent: step === 6 ? "teal" : null,
    },
    {
      id: "frame_end", key: "end", active: step === 6, occupied: true,
      accent: step === 6 ? "orange" : null,
    },
  );
  return items;
}

function callTiles(calls: number, step: number): TrackTileSpec[] {
  const tiles: TrackTileSpec[] = [];
  for (let index = 0; index < calls; index += 1) {
    const active = index === 0 && (step === 4 || step === 5);
    tiles.push({
      id: `call_${index}`, key: `C${index + 1}`, sublabel: "tool",
      state: active ? "active" : "idle",
      accent: active ? (step === 5 ? "orange" : "teal") : null,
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
      stage.setCamera(lastPreset, narrow ? (lastZoom ?? 1) * NARROW_ZOOM : lastZoom);
    }
    function syncScene(sim: Sim, params: Params, step: number): void {
      const calls = Math.max(0, Math.round(valueOf(sim, params, "toolCalls")));
      const items = frameItems(calls, step);
      const itemW = 44;
      const itemGap = 6;
      const stripW = items.length * itemW + Math.max(0, items.length - 1) * itemGap;
      // A narrow viewport zooms the scene, so the world gap between the strip
      // and the station row shrinks with it. Lift the strip so the step 6
      // result callout fits below its end tile and above the stations.
      const narrow = canvas.clientWidth > 0 && canvas.clientWidth < 700;
      stage.strip("frames", {
        x: Math.round((W - stripW) / 2), y: narrow ? 72 : 150,
        eyebrow: "FRAME STREAM",
        items, itemW, itemH: 44, gap: itemGap, group: "frames", visible: true,
      });
      stage.stageNode("composer", {
        x: STATIONS.composer, y: STATION_Y, w: STATION_W, h: STATION_H,
        value: "composer", sublabel: "the page",
        state: step <= 2 ? "active" : "idle", accent: step <= 2 ? "cobalt" : null,
        group: "client", visible: true,
      });
      stage.stageNode("session", {
        x: STATIONS.session, y: STATION_Y, w: STATION_W, h: STATION_H,
        value: "session", sublabel: "session task",
        state: step === 3 ? "active" : "idle", accent: step === 3 ? "teal" : null,
        group: "server", visible: true,
      });
      stage.stageNode("engine", {
        x: STATIONS.engine, y: STATION_Y, w: STATION_W, h: STATION_H,
        value: "engine", sublabel: "the child",
        state: step >= 3 && step <= 6 ? "active" : "idle",
        accent: step >= 3 && step <= 6 ? "teal" : null, group: "server", visible: true,
      });
      if (calls > 0) {
        stage.stageNode("tools", {
          x: STATIONS.tools, y: STATION_Y, w: STATION_W, h: STATION_H,
          value: "tools", sublabel: "tool call",
          state: step === 4 || step === 5 ? "active" : "idle",
          accent: step === 4 || step === 5 ? "teal" : null, group: "server", visible: true,
        });
      }
      stage.stageNode("transcript", {
        x: STATIONS.transcript, y: STATION_Y, w: STATION_W, h: STATION_H,
        value: "transcript", sublabel: "the record",
        state: step === 7 ? "active" : "idle", accent: step === 7 ? "orange" : null,
        group: "view", visible: true,
      });
      stage.flowPipe("socket", {
        from: [STATIONS.composer + STATION_W, STATION_Y + STATION_H / 2],
        to: [STATIONS.session, STATION_Y + STATION_H / 2],
        label: "socket", active: step === 2,
        accent: step === 2 ? "cobalt" : null, group: "flows", visible: true,
      });
      // The stream runs to the transcript station, which the left-panned
      // cameras at steps 1 to 3 frame off-screen; a pipe drawn to it would
      // leave the canvas. Keep the entity alive at a point no camera can
      // reach until the transcript is framed, so no connector ever runs to
      // an off-screen target and no stale line is left fading at the edge.
      const streamDrawn = step >= 4 && stage.projectAnchor("transcript").visible;
      const streamFrom: [number, number] = streamDrawn
        ? [STATIONS.session + STATION_W / 2, STATION_Y - 2]
        : [-1000000, -1000000];
      const streamTo: [number, number] = streamDrawn
        ? [STATIONS.transcript + STATION_W / 2, STATION_Y - 2]
        : [-999900, -1000000];
      stage.flowPipe("stream", {
        from: streamFrom, to: streamTo,
        label: streamDrawn ? "frame stream" : "",
        active: step === 4 || step === 5 || step === 6, accent: "teal",
        group: "flows", visible: true,
      });
      if (calls > 0) {
        const slots = calls;
        const slotW = 110;
        const slotGap = 18;
        const trackW = slots * slotW + (slots - 1) * slotGap;
        stage.track("calls", {
          x: Math.round((W - trackW) / 2), y: 450, eyebrow: "CALL SEQUENCE", slots,
          tiles: callTiles(calls, step), slotW, slotH: 74, gap: slotGap,
          leftTick: "first", rightTick: "last", group: "calls", visible: true,
        });
        stage.arcLink("tool_result", {
          from: "tools", to: "engine", active: step === 5, pulse: step === 5,
          accent: step === 5 ? "orange" : null, curveDip: 40, group: "flows", visible: true,
        });
      }
      const active = new Set<string>([
        "composer", "socket", "session", "engine", "transcript",
        "frames", "stream",
      ]);
      if (calls > 0) {
        active.add("tools");
        active.add("calls");
        active.add("tool_result");
      }
      stage.removeMissing(active);
    }
    const controller: SceneController = {
      setFocus(ids, accents) {
        // The story types accents as plain strings; their values are the
        // engine's own AccentKey set, which is the vocabulary a scene speaks.
        stage.setFocus(ids, accents as Record<string, AccentKey> | null);
      },
      setReveal(ids) { stage.setReveal(ids); },
      setCamera(preset, zoom) { lastPreset = preset; lastZoom = zoom; applyCamera(); },
      resetCamera() { stage.resetCamera(); },
      settle() { stage.settle(); },
      appliedTarget() { return stage.getAppliedTarget(); },
      drawn() { return stage.getDrawnCount(); },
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
    return controller;
  },
};

export default scene;
