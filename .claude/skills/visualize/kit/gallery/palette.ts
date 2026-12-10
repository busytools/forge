import * as THREE from "three";

/**
 * The color lock, checked rather than trusted.
 *
 * Four structural tones carry the drawing; the five accent tokens are
 * reserved for focused parts and for flows. A structural element that
 * draws an accent while nothing focuses it is a violation, in 3D and in
 * the 2D SVG alike.
 */

export const ACCENT_HEXES = [
  "#e05a1e",
  "#2563eb",
  "#ef4444",
  "#0d9488",
  "#d69624",
] as const;

const ACCENT_SET: ReadonlySet<string> = new Set(ACCENT_HEXES);

export type PaletteKind = "3d" | "2d";

export interface PaletteNode {
  kind: PaletteKind;
  id: string;
  fill: string | null;
  stroke: string | null;
  structural: boolean;
  focused: boolean;
  flow: boolean;
}

export interface PaletteViolation {
  kind: PaletteKind;
  id: string;
  property: "fill" | "stroke";
  color: string;
}

export interface PaletteReport {
  violations: PaletteViolation[];
  checked: number;
  scenes: number;
  svgs: number;
}

export interface PaletteScanOptions {
  focus?: ReadonlySet<string>;
  flow?: ReadonlySet<string>;
}

function clampByte(value: number): number {
  return Math.max(0, Math.min(255, Math.round(value)));
}

function byteHex(value: number): string {
  return clampByte(value).toString(16).padStart(2, "0");
}

function parseChannel(text: string): number | null {
  if (text.endsWith("%")) {
    const percent = Number.parseFloat(text.slice(0, -1));
    return Number.isFinite(percent) ? clampByte((percent / 100) * 255) : null;
  }
  const value = Number.parseFloat(text);
  return Number.isFinite(value) ? clampByte(value) : null;
}

/**
 * Normalize a CSS color to lowercase `#rrggbb`, or null when it is absent,
 * transparent, or a form this checker does not read. Alpha is ignored: the
 * lock is about hue, not coverage.
 */
export function normalizeColor(value: string | null | undefined): string | null {
  if (value == null) return null;
  const text = value.trim().toLowerCase();
  if (text === "" || text === "none" || text === "transparent") return null;

  if (text.startsWith("#")) {
    const hex = text.slice(1);
    if (hex.length === 3) {
      const r = hex.charAt(0);
      const g = hex.charAt(1);
      const b = hex.charAt(2);
      return `#${r}${r}${g}${g}${b}${b}`;
    }
    if (hex.length === 6 || hex.length === 8) {
      return `#${hex.slice(0, 6)}`;
    }
    return null;
  }

  const match = /^rgba?\(([^)]+)\)$/.exec(text);
  if (!match) return null;
  const body = match[1];
  if (body === undefined) return null;
  const parts = body.split(/[\s,/]+/).filter((part) => part.length > 0);
  if (parts.length < 3) return null;
  const red = parseChannel(parts[0] ?? "");
  const green = parseChannel(parts[1] ?? "");
  const blue = parseChannel(parts[2] ?? "");
  if (red === null || green === null || blue === null) return null;
  return `#${byteHex(red)}${byteHex(green)}${byteHex(blue)}`;
}

export function isAccentColor(value: string | null | undefined): boolean {
  const normalized = normalizeColor(value);
  return normalized !== null && ACCENT_SET.has(normalized);
}

/**
 * Classify collected nodes. Only a structural element that no focus set
 * names and that is not a flow can violate the lock.
 */
export function classifyPalette(
  nodes: readonly PaletteNode[],
): PaletteViolation[] {
  const violations: PaletteViolation[] = [];
  const seen = new Set<string>();
  for (const node of nodes) {
    if (!node.structural || node.focused || node.flow) continue;
    const checks: Array<["fill" | "stroke", string | null]> = [
      ["fill", node.fill],
      ["stroke", node.stroke],
    ];
    for (const [property, color] of checks) {
      const normalized = normalizeColor(color);
      if (normalized === null || !ACCENT_SET.has(normalized)) continue;
      const key = `${node.kind}|${node.id}|${property}|${normalized}`;
      if (seen.has(key)) continue;
      seen.add(key);
      violations.push({ kind: node.kind, id: node.id, property, color: normalized });
    }
  }
  return violations;
}

function nearestString(object: THREE.Object3D | null, key: string): string | null {
  let current: THREE.Object3D | null = object;
  while (current) {
    const value = current.userData[key];
    if (typeof value === "string" && value.length > 0) return value;
    current = current.parent;
  }
  return null;
}

function nearestFlag(object: THREE.Object3D | null, key: string): boolean {
  let current: THREE.Object3D | null = object;
  while (current) {
    if (current.userData[key] === true) return true;
    current = current.parent;
  }
  return false;
}

function isFlowMaterial(material: THREE.Material): boolean {
  const data = material.userData;
  return Boolean(
    data.isFlowRibbon ||
      data.isFlame ||
      data.isMistCone ||
      data.isAirVolume ||
      data.isJetPlume ||
      data.isGas ||
      data.isFlowPrimitive,
  );
}

function materialColor(material: THREE.Material): string | null {
  const candidate = material as THREE.Material & { color?: THREE.Color };
  if (candidate.color instanceof THREE.Color) {
    return `#${candidate.color.getHexString()}`;
  }
  return null;
}

function objectId(object: THREE.Object3D): string {
  return (
    nearestString(object, "paletteId") ??
    (object.name.length > 0 ? object.name : object.type)
  );
}

/**
 * Walk a 3D scene graph and collect every drawn mesh and line as a palette
 * node. Sprites are labels and stay out of the structural count; flow
 * materials and flow-marked ancestors are exempt from the lock.
 */
export function scenePaletteNodes(
  root: THREE.Object3D,
  options: PaletteScanOptions = {},
): PaletteNode[] {
  const focus = options.focus ?? new Set<string>();
  const flow = options.flow ?? new Set<string>();
  const nodes: PaletteNode[] = [];
  root.updateMatrixWorld(true);

  root.traverse((object) => {
    if (object instanceof THREE.Sprite) return;
    const id = objectId(object);
    const focused = focus.has(id);
    const ancestorFlow = flow.has(id) || nearestFlag(object, "paletteFlow");

    if (object instanceof THREE.Mesh) {
      const materials = Array.isArray(object.material)
        ? object.material
        : [object.material];
      for (const material of materials) {
        const materialFlow = ancestorFlow || isFlowMaterial(material);
        nodes.push({
          kind: "3d",
          id,
          fill: materialColor(material),
          stroke: null,
          structural: !materialFlow,
          focused,
          flow: materialFlow,
        });
      }
      return;
    }

    if (object instanceof THREE.Line) {
      const material = Array.isArray(object.material)
        ? object.material[0]
        : object.material;
      if (!material) return;
      const materialFlow = ancestorFlow || isFlowMaterial(material);
      nodes.push({
        kind: "3d",
        id,
        fill: null,
        stroke: materialColor(material),
        structural: !materialFlow,
        focused,
        flow: materialFlow,
      });
    }
  });

  return nodes;
}

const SHAPE_TAGS: ReadonlySet<string> = new Set([
  "rect",
  "path",
  "circle",
  "ellipse",
  "line",
  "polygon",
  "polyline",
]);

function inDefs(element: Element): boolean {
  let current: Element | null = element;
  while (current) {
    if (current.tagName.toLowerCase() === "defs") return true;
    current = current.parentElement;
  }
  return false;
}

function isRendered(element: Element): boolean {
  let current: Element | null = element;
  while (current) {
    const style = (current as HTMLElement).style;
    if (style && (style.display === "none" || style.opacity === "0")) return false;
    if (current.getAttribute("display") === "none") return false;
    if (current.getAttribute("opacity") === "0") return false;
    current = current.parentElement;
  }
  return true;
}

function nearestAttribute(element: Element | null, name: string): string | null {
  let current: Element | null = element;
  while (current) {
    const value = current.getAttribute(name);
    if (value !== null) return value;
    current = current.parentElement;
  }
  return null;
}

function nearestDataId(element: Element): string {
  let current: Element | null = element;
  while (current) {
    const id =
      current.getAttribute("data-id") ??
      current.getAttribute("data-cell") ??
      current.getAttribute("data-key-id") ??
      current.getAttribute("data-tile-id");
    if (id !== null && id.length > 0) return id;
    current = current.parentElement;
  }
  const className = element.getAttribute("class");
  return className !== null && className.length > 0
    ? className
    : element.tagName.toLowerCase();
}

function nearestClass(element: Element, name: string): boolean {
  let current: Element | null = element;
  while (current) {
    if (current.classList.contains(name)) return true;
    current = current.parentElement;
  }
  return false;
}

/**
 * Walk an SVG subtree and collect every drawn shape. Text is a label, not
 * structure; flow conduits and packets are exempt from the lock.
 */
export function svgPaletteNodes(
  svg: SVGSVGElement,
  options: PaletteScanOptions = {},
): PaletteNode[] {
  const focus = options.focus ?? new Set<string>();
  const flow = options.flow ?? new Set<string>();
  const nodes: PaletteNode[] = [];

  for (const element of Array.from(svg.querySelectorAll("*"))) {
    const tag = element.tagName.toLowerCase();
    if (!SHAPE_TAGS.has(tag)) continue;
    if (inDefs(element) || !isRendered(element)) continue;

    const id = nearestDataId(element);
    const elementFlow =
      flow.has(id) ||
      nearestClass(element, "ec-flow-pipe") ||
      nearestClass(element, "ec-packet") ||
      nearestAttribute(element, "data-flow") === "true";

    nodes.push({
      kind: "2d",
      id,
      fill: tag === "line" ? null : nearestAttribute(element, "fill"),
      stroke: nearestAttribute(element, "stroke"),
      structural: true,
      focused: focus.has(id),
      flow: elementFlow,
    });
  }

  return nodes;
}

interface SceneSource {
  id: string;
  scene: THREE.Scene;
  focus?: ReadonlySet<string>;
  flow?: ReadonlySet<string>;
}

interface SvgSource {
  id: string;
  svg: SVGSVGElement;
  focus?: ReadonlySet<string>;
  flow?: ReadonlySet<string>;
}

const sceneSources: SceneSource[] = [];
const svgSources: SvgSource[] = [];

export function resetPaletteSources(): void {
  sceneSources.length = 0;
  svgSources.length = 0;
}

export function registerPaletteScene(source: SceneSource): void {
  sceneSources.push(source);
}

export function registerPaletteSvg(source: SvgSource): void {
  svgSources.push(source);
}

export function scanPalette(): PaletteReport {
  const nodes: PaletteNode[] = [];
  for (const source of sceneSources) {
    nodes.push(
      ...scenePaletteNodes(source.scene, {
        focus: source.focus,
        flow: source.flow,
      }),
    );
  }
  for (const source of svgSources) {
    nodes.push(
      ...svgPaletteNodes(source.svg, {
        focus: source.focus,
        flow: source.flow,
      }),
    );
  }
  return {
    violations: classifyPalette(nodes),
    checked: nodes.length,
    scenes: sceneSources.length,
    svgs: svgSources.length,
  };
}

declare global {
  interface Window {
    __palette?: () => PaletteReport;
  }
}

export function installPaletteHook(): void {
  if (typeof window === "undefined") return;
  window.__palette = scanPalette;
}
