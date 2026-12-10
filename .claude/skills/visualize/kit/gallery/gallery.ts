import * as THREE from "three";
import * as EngineA from "../engine-a/engine-a.ts";
import * as EngineC from "../engine-c/engine-c.ts";
import {
  installPaletteHook,
  registerPaletteScene,
  registerPaletteSvg,
} from "./palette.ts";
import {
  billboard,
  lane,
  link,
  nodeBlock,
  region,
  stack,
  registerSpatialPart,
} from "../spatial/index.ts";

type Theme = "light" | "dark";
type Engine = "a" | "c";
type RowKind = "machine" | "spatial" | "tactile" | "fault";

interface Row {
  id: string;
  engine: Engine;
  theme: Theme;
  kind: RowKind;
  title: string;
  host: HTMLElement;
  render: (dt: number) => void;
}

interface MachineSpec {
  id: string;
  title: string;
  build: () => THREE.Object3D;
}

interface TactileSpec {
  id: string;
  title: string;
  mount: (stage: EngineC.EditorialStage) => void;
}

const rows: Row[] = [];

const MACHINES: readonly MachineSpec[] = [
  {
    id: "cutawayCylinder",
    title: "cutawayCylinder",
    build: () =>
      EngineA.cutawayCylinder({
        x0: -1.6,
        length: 3.2,
        rOuter: 1.15,
        rInner: 0.92,
        openDeg: 120,
        startDeg: -20,
        tone: "clayLight",
      }),
  },
  {
    id: "bladeRing",
    title: "bladeRing",
    build: () =>
      EngineA.bladeRing({
        rHub: 0.35,
        rTip: 1.4,
        blades: 12,
        chord: 0.42,
        thick: 0.06,
        twistDeg: 18,
        pitchDeg: 12,
        tone: "clayMid",
      }),
  },
  {
    id: "shaft",
    title: "shaft",
    build: () =>
      EngineA.shaft({
        x0: -1.8,
        length: 3.6,
        r: 0.24,
        collars: 3,
        tone: "graphite",
      }),
  },
  {
    id: "gear",
    title: "gear",
    build: () =>
      EngineA.gear({
        teeth: 18,
        module: 0.12,
        thickness: 0.34,
        boreR: 0.28,
        axis: "z",
        tone: "clayLight",
      }),
  },
  {
    id: "spring",
    title: "spring",
    build: () =>
      EngineA.spring({
        r: 0.55,
        length: 2.4,
        turns: 7,
        wireR: 0.07,
        axis: "y",
        tone: "clayMid",
      }),
  },
];

const TACTILES: readonly TactileSpec[] = [
  {
    id: "strip",
    title: "strip",
    mount: (stage) => {
      stage.strip("strip", {
        x: 296,
        y: 250,
        eyebrow: "STRIP",
        items: ["A", "B", "C", "D", "E", "F"].map((key, index) => ({
          id: `slot_${key.toLowerCase()}`,
          key,
          occupied: index < 3,
          active: false,
        })),
        itemW: 78,
        itemH: 48,
        gap: 12,
      });
    },
  },
  {
    id: "track",
    title: "track",
    mount: (stage) => {
      stage.track("track", {
        x: 313,
        y: 280,
        eyebrow: "TRACK",
        slots: 4,
        tiles: [
          { id: "tile_a", key: "A", state: "idle" },
          { id: "tile_b", key: "B", state: "idle" },
          { id: "tile_c", key: "C", state: "idle" },
        ],
        slotW: 110,
        slotH: 76,
        gap: 18,
      });
    },
  },
  {
    id: "arcLink",
    title: "arcLink",
    mount: (stage) => {
      stage.stageNode("arc_from", {
        x: 380,
        y: 268,
        value: "A",
        state: "idle",
      });
      stage.stageNode("arc_to", {
        x: 660,
        y: 268,
        value: "B",
        state: "idle",
      });
      stage.arcLink("arc", {
        from: [428, 300],
        to: [708, 300],
        active: false,
      });
    },
  },
  {
    id: "stageNode",
    title: "stageNode",
    mount: (stage) => {
      stage.stageNode("node", {
        x: 470,
        y: 280,
        value: "42",
        sublabel: "value",
        state: "idle",
      });
    },
  },
  {
    id: "flowPipe",
    title: "flowPipe",
    mount: (stage) => {
      stage.stageNode("pipe_from", {
        x: 330,
        y: 228,
        value: "in",
        state: "idle",
      });
      stage.stageNode("pipe_to", {
        x: 692,
        y: 368,
        value: "out",
        state: "idle",
      });
      stage.flowPipe("pipe", {
        from: [378, 260],
        to: [740, 400],
        label: "flow",
        active: false,
      });
    },
  },
];

function element<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  className?: string,
  text?: string,
): HTMLElementTagNameMap[K] {
  const node = document.createElement(tag);
  if (className !== undefined && className.length > 0) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
}

function rowShell(
  section: HTMLElement,
  id: string,
  title: string,
  kind: RowKind,
): HTMLElement {
  const article = element("article", "row");
  article.dataset.row = id;
  article.dataset.kind = kind;
  const heading = element("h3", "row-title", title);
  const host = element("div", "stage");
  host.dataset.stage = id;
  article.append(heading, host);
  section.append(article);
  return host;
}

function mountMachine(
  section: HTMLElement,
  theme: Theme,
  spec: MachineSpec,
): Row {
  const id = `a-${theme}-${spec.id}`;
  const host = rowShell(section, id, spec.title, "machine");
  const canvas = element("canvas");
  host.append(canvas);
  const stage = EngineA.createStudioStage(canvas, {
    theme,
    frustumSize: 4.4,
    cameraPresets: {
      gallery: { position: [7.4, 4.4, 9.6], target: [0, 0, 0], zoom: 1.35 },
    },
    initialCamera: "gallery",
    pixelRatioCap: 2,
  });
  const object = spec.build();
  object.userData.paletteId = spec.id;
  stage.registerPart(spec.id, object);
  registerPaletteScene({ id, scene: stage.scene });
  return {
    id,
    engine: "a",
    theme,
    kind: "machine",
    title: spec.title,
    host,
    render: (dt) => stage.render(dt),
  };
}

function mountSpatial(section: HTMLElement, theme: Theme): Row {
  const id = `a-${theme}-spatial`;
  const host = rowShell(
    section,
    id,
    "spatial: nodeBlock, link, region, lane, stack, billboard",
    "spatial",
  );
  const canvas = element("canvas");
  host.append(canvas);
  const narrow = window.innerWidth < 720;
  const stage = EngineA.createStudioStage(canvas, {
    theme,
    frustumSize: 7.2,
    cameraPresets: {
      gallery: {
        position: [0, 5.4, 18],
        target: [0, 0, 0],
        zoom: narrow ? 0.62 : 1.55,
      },
    },
    initialCamera: "gallery",
    pixelRatioCap: 2,
  });

  const parts = [
    nodeBlock({
      label: "nodeBlock",
      position: [-8.4, 0, 0],
      size: [2.2, 0.7, 1.2],
      theme,
    }),
    link({
      label: "link",
      from: [-6.6, 0, 0],
      to: [-4.6, 0, 0],
      radius: 0.14,
      packets: 3,
      theme,
    }),
    region({
      label: "region",
      position: [-2.4, 0, 0],
      size: [2.4, 1.5, 1.3],
      theme,
    }),
    lane({
      label: "lane",
      position: [1.6, 0, 0],
      slots: 4,
      length: 3.2,
      width: 1.1,
      height: 0.26,
      theme,
    }),
    stack({
      label: "stack",
      position: [5.0, 0, 0],
      count: 4,
      size: [1.5, 0.2, 1.1],
      theme,
    }),
    billboard({
      text: "billboard",
      position: [7.6, 0.4, 0],
      height: 0.44,
      theme,
    }),
  ];
  const ids = ["nodeBlock", "link", "region", "lane", "stack", "billboard"];
  const updates: Array<(dt: number) => void> = [];
  parts.forEach((part, index) => {
    registerSpatialPart(stage, `spatial-${theme}-${ids[index] ?? index}`, part);
    if (part.update) updates.push(part.update);
  });
  registerPaletteScene({ id, scene: stage.scene });

  return {
    id,
    engine: "a",
    theme,
    kind: "spatial",
    title: "spatial vocabulary",
    host,
    render: (dt) => {
      stage.render(dt);
      for (const update of updates) update(dt);
    },
  };
}

function mountTactile(
  section: HTMLElement,
  theme: Theme,
  spec: TactileSpec,
): Row {
  const id = `c-${theme}-${spec.id}`;
  const host = rowShell(section, id, spec.title, "tactile");
  const canvas = element("canvas");
  host.append(canvas);
  const stage = EngineC.createEditorialStage(canvas, {
    width: 1120,
    height: 640,
    grid: 16,
    theme,
    initialCamera: "overview",
  });
  spec.mount(stage);
  registerPaletteSvg({ id, svg: stage.svg });
  return {
    id,
    engine: "c",
    theme,
    kind: "tactile",
    title: spec.title,
    host,
    render: (dt) => stage.render(dt),
  };
}

function mountFaults(section: HTMLElement, theme: Theme): Row[] {
  const faultRows: Row[] = [];

  const engineAId = `fault-a-${theme}`;
  const engineAHost = rowShell(
    section,
    engineAId,
    "fault: accent on structure (Engine A)",
    "fault",
  );
  const engineACanvas = element("canvas");
  engineAHost.append(engineACanvas);
  const engineAStage = EngineA.createStudioStage(engineACanvas, {
    theme,
    frustumSize: 4.4,
    cameraPresets: {
      gallery: { position: [7.4, 4.4, 9.6], target: [0, 0, 0], zoom: 1.35 },
    },
    initialCamera: "gallery",
    pixelRatioCap: 2,
  });
  const plate = nodeBlock({
    label: "accent plate",
    size: [2.4, 0.8, 1.4],
    theme,
  });
  plate.object.traverse((object) => {
    if (
      object instanceof THREE.Mesh &&
      object.name === "nodeBlock_plate" &&
      object.material instanceof THREE.MeshStandardMaterial
    ) {
      object.material.color.setHex(EngineA.ACCENT_TOKENS.orange);
    }
  });
  registerSpatialPart(engineAStage, "fault-a-plate", plate);
  registerPaletteScene({ id: engineAId, scene: engineAStage.scene });
  faultRows.push({
    id: engineAId,
    engine: "a",
    theme,
    kind: "fault",
    title: "fault: accent on structure (Engine A)",
    host: engineAHost,
    render: (dt) => engineAStage.render(dt),
  });

  const engineCId = `fault-c-${theme}`;
  const engineCHost = rowShell(
    section,
    engineCId,
    "fault: accent on structure (Engine C)",
    "fault",
  );
  const engineCCanvas = element("canvas");
  engineCHost.append(engineCCanvas);
  const engineCStage = EngineC.createEditorialStage(engineCCanvas, {
    width: 1120,
    height: 640,
    grid: 16,
    theme,
    initialCamera: "overview",
  });
  engineCStage.stageNode("fault-node", {
    x: 470,
    y: 280,
    value: "accent",
    sublabel: "active",
    state: "active",
    accent: "orange",
  });
  registerPaletteSvg({ id: engineCId, svg: engineCStage.svg });
  faultRows.push({
    id: engineCId,
    engine: "c",
    theme,
    kind: "fault",
    title: "fault: accent on structure (Engine C)",
    host: engineCHost,
    render: (dt) => engineCStage.render(dt),
  });

  return faultRows;
}

function buildPage(fault: boolean): void {
  const gallery = document.getElementById("gallery");
  if (!gallery) throw new Error("gallery mount is missing");
  for (const theme of ["light", "dark"] as const) {
    const section = element("section", "theme-section");
    section.dataset.theme = theme;
    section.append(element("h2", "", theme === "light" ? "Light" : "Dark"));
    gallery.append(section);
    for (const machine of MACHINES) rows.push(mountMachine(section, theme, machine));
    rows.push(mountSpatial(section, theme));
    for (const tactile of TACTILES) rows.push(mountTactile(section, theme, tactile));
  }
  if (fault) {
    const section = element("section", "fault-section");
    section.append(element("h2", "", "Planted fault: accent-structure"));
    gallery.append(section);
    rows.push(...mountFaults(section, "light"));
  }
}

declare global {
  interface Window {
    __galleryReady?: boolean;
    __galleryRows?: () => Array<{
      id: string;
      engine: Engine;
      theme: Theme;
      kind: RowKind;
      title: string;
      selector: string;
    }>;
  }
}

const clock = new THREE.Clock();
let frames = 0;

function frame(): void {
  const dt = Math.min(clock.getDelta(), 0.05);
  for (const row of rows) row.render(dt);
  frames += 1;
  if (frames === 3) window.__galleryReady = true;
  window.requestAnimationFrame(frame);
}

async function main(): Promise<void> {
  installPaletteHook();
  if (document.fonts && document.fonts.ready) await document.fonts.ready;
  const fault =
    new URLSearchParams(window.location.search).get("fault") ===
    "accent-structure";
  buildPage(fault);
  window.__galleryRows = () =>
    rows.map((row) => ({
      id: row.id,
      engine: row.engine,
      theme: row.theme,
      kind: row.kind,
      title: row.title,
      selector: `[data-stage="${row.id}"]`,
    }));
  clock.start();
  frame();
}

void main();
