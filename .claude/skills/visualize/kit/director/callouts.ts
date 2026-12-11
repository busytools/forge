/**
 * The floating callout layer: at most two chips per step, each tethered to a
 * scene anchor, kept 8px clear of every other chip and 8px clear of the
 * chrome (top bar, dock, subtitle, tune panel, challenge card).
 *
 * The layout is deterministic: clamp to the viewport, push out of each chrome
 * rectangle, then repel the pair along its shallower overlap axis. A final
 * fallback places the second chip below, above, right or left of the first
 * when clamping blocked the repulsion; if no placement holds the 8px gap the
 * second chip hides, so the invariant is never violated.
 */

export type CalloutPlace = "top" | "bottom" | "left" | "right";

export interface CalloutItem {
  target: string;
  label: string;
  place?: CalloutPlace;
}

export interface CalloutAnchor {
  x: number;
  y: number;
  visible: boolean;
}

export interface CalloutBox {
  target: string;
  label: string;
  x: number;
  y: number;
  w: number;
  h: number;
  ax: number;
  ay: number;
}

export interface CalloutRect {
  left: number;
  top: number;
  width: number;
  height: number;
}

export interface CalloutViewport {
  width: number;
  height: number;
}

export interface CalloutLayer {
  rebuild(items: CalloutItem[]): void;
  layout(
    getAnchor: (target: string) => CalloutAnchor | null,
    chrome: CalloutRect[],
    viewport: CalloutViewport,
  ): CalloutBox[];
  boxes(): CalloutBox[];
  destroy(): void;
}

const SVG_NS = "http://www.w3.org/2000/svg";
const MAX_CALLOUTS = 2;
const GAP = 8;
const MARGIN = 8;
const CHIP_OFFSET = 54;
const CHIP_MAX_WIDTH = 220;
const CHIP_HEIGHT = 29;

interface CalloutNode {
  item: CalloutItem;
  chip: HTMLDivElement;
  line: SVGPathElement;
  halo: SVGCircleElement;
  dot: SVGCircleElement;
}

interface WorkBox {
  node: CalloutNode;
  ax: number;
  ay: number;
  x: number;
  y: number;
  w: number;
  h: number;
}

interface WorkRect {
  x: number;
  y: number;
  w: number;
  h: number;
}

function estimateWidth(label: string): number {
  return Math.min(CHIP_MAX_WIDTH, Math.max(90, label.length * 7.2 + 24));
}

function clampBox(box: WorkBox, viewport: CalloutViewport): void {
  const maxX = Math.max(MARGIN, viewport.width - box.w - MARGIN);
  const maxY = Math.max(MARGIN, viewport.height - box.h - MARGIN);
  box.x = Math.min(maxX, Math.max(MARGIN, box.x));
  box.y = Math.min(maxY, Math.max(MARGIN, box.y));
}

function inflate(rect: CalloutRect): WorkRect {
  return {
    x: rect.left - GAP,
    y: rect.top - GAP,
    w: rect.width + GAP * 2,
    h: rect.height + GAP * 2,
  };
}

function intersects(box: WorkBox, rect: WorkRect): boolean {
  return (
    box.x < rect.x + rect.w &&
    box.x + box.w > rect.x &&
    box.y < rect.y + rect.h &&
    box.y + box.h > rect.y
  );
}

function pushOutOfRect(
  box: WorkBox,
  rect: WorkRect,
  viewport: CalloutViewport,
): void {
  if (!intersects(box, rect)) return;
  const left = box.x + box.w - rect.x;
  const right = rect.x + rect.w - box.x;
  const up = box.y + box.h - rect.y;
  const down = rect.y + rect.h - box.y;
  const min = Math.min(left, right, up, down);
  if (min === left) box.x -= left + 0.5;
  else if (min === right) box.x += right + 0.5;
  else if (min === up) box.y -= up + 0.5;
  else box.y += down + 0.5;
  clampBox(box, viewport);
}

function pushOutOfChrome(
  box: WorkBox,
  chrome: CalloutRect[],
  viewport: CalloutViewport,
): void {
  for (const rect of chrome) pushOutOfRect(box, inflate(rect), viewport);
}

function separated(a: WorkBox, b: WorkBox): boolean {
  return (
    a.x + a.w + GAP <= b.x ||
    b.x + b.w + GAP <= a.x ||
    a.y + a.h + GAP <= b.y ||
    b.y + b.h + GAP <= a.y
  );
}

function separatePair(
  a: WorkBox,
  b: WorkBox,
  viewport: CalloutViewport,
  chrome: CalloutRect[],
): void {
  for (let iteration = 0; iteration < 8; iteration += 1) {
    if (separated(a, b)) return;
    const ox =
      Math.min(a.x + a.w + GAP, b.x + b.w + GAP) - Math.max(a.x, b.x);
    const oy =
      Math.min(a.y + a.h + GAP, b.y + b.h + GAP) - Math.max(a.y, b.y);
    if (oy <= ox * 1.35) {
      const aFirst = a.ay < b.ay || (a.ay === b.ay && a.y <= b.y);
      const half = oy * 0.5 + 1;
      if (aFirst) {
        a.y -= half;
        b.y += half;
      } else {
        b.y -= half;
        a.y += half;
      }
    } else {
      const aLeft = a.ax < b.ax || (a.ax === b.ax && a.x <= b.x);
      const half = ox * 0.5 + 1;
      if (aLeft) {
        a.x -= half;
        b.x += half;
      } else {
        b.x -= half;
        a.x += half;
      }
    }
    clampBox(a, viewport);
    clampBox(b, viewport);
    pushOutOfChrome(a, chrome, viewport);
    pushOutOfChrome(b, chrome, viewport);
  }
}

function finalSeparation(
  a: WorkBox,
  b: WorkBox,
  viewport: CalloutViewport,
  chrome: CalloutRect[],
): boolean {
  if (separated(a, b)) return true;
  const attempts: { x: number; y: number }[] = [
    { x: b.x, y: a.y + a.h + GAP },
    { x: b.x, y: a.y - GAP - b.h },
    { x: a.x + a.w + GAP, y: b.y },
    { x: a.x - GAP - b.w, y: b.y },
  ];
  for (const attempt of attempts) {
    b.x = attempt.x;
    b.y = attempt.y;
    clampBox(b, viewport);
    pushOutOfChrome(b, chrome, viewport);
    if (separated(a, b)) return true;
  }
  return false;
}

function hide(node: CalloutNode): void {
  node.chip.dataset.visible = "false";
  node.line.style.display = "none";
  node.halo.style.display = "none";
  node.dot.style.display = "none";
}

function place(box: WorkBox): void {
  const { node, ax, ay, x, y, w, h } = box;
  node.chip.style.transform = `translate3d(${x.toFixed(1)}px, ${y.toFixed(1)}px, 0)`;
  node.chip.dataset.visible = "true";

  let ex = x + w / 2;
  let ey = y + h / 2;
  let elbowX = ex;
  if (ax < x) {
    ex = x;
    elbowX = Math.max(ax, x - 12);
  } else if (ax > x + w) {
    ex = x + w;
    elbowX = Math.min(ax, x + w + 12);
  } else {
    ey = ay < y ? y : y + h;
    elbowX = ex;
  }

  const d = `M${ax.toFixed(1)},${ay.toFixed(1)} L${elbowX.toFixed(1)},${ey.toFixed(1)} L${ex.toFixed(1)},${ey.toFixed(1)}`;
  node.line.setAttribute("d", d);
  node.line.style.display = "";
  node.halo.setAttribute("cx", ax.toFixed(1));
  node.halo.setAttribute("cy", ay.toFixed(1));
  node.halo.style.display = "";
  node.dot.setAttribute("cx", ax.toFixed(1));
  node.dot.setAttribute("cy", ay.toFixed(1));
  node.dot.style.display = "";
}

export function createCalloutLayer(
  layer: HTMLElement,
  svg: SVGSVGElement,
): CalloutLayer {
  let nodes: CalloutNode[] = [];
  let visibleBoxes: CalloutBox[] = [];

  function clear(): void {
    for (const node of nodes) node.chip.remove();
    nodes = [];
    svg.replaceChildren();
    visibleBoxes = [];
  }

  function rebuild(items: CalloutItem[]): void {
    clear();
    for (const item of items.slice(0, MAX_CALLOUTS)) {
      const chip = document.createElement("div");
      chip.className = "sd-callout-chip";
      chip.dataset.target = item.target;
      chip.dataset.visible = "false";
      chip.textContent = item.label;
      layer.appendChild(chip);

      const line = document.createElementNS(SVG_NS, "path");
      line.setAttribute("class", "sd-callout-line");
      line.style.display = "none";
      const halo = document.createElementNS(SVG_NS, "circle");
      halo.setAttribute("class", "sd-callout-halo");
      halo.setAttribute("r", "5.5");
      halo.style.display = "none";
      const dot = document.createElementNS(SVG_NS, "circle");
      dot.setAttribute("class", "sd-callout-dot");
      dot.setAttribute("r", "3");
      dot.style.display = "none";

      svg.append(line, halo, dot);
      nodes.push({ item, chip, line, halo, dot });
    }
  }

  function layout(
    getAnchor: (target: string) => CalloutAnchor | null,
    chrome: CalloutRect[],
    viewport: CalloutViewport,
  ): CalloutBox[] {
    if (nodes.length === 0) {
      visibleBoxes = [];
      return visibleBoxes;
    }

    const visible: WorkBox[] = [];
    for (const node of nodes) {
      let anchor: CalloutAnchor | null = null;
      try {
        anchor = getAnchor(node.item.target);
      } catch {
        anchor = null;
      }
      if (anchor === null || !anchor.visible) {
        hide(node);
        continue;
      }
      const ax = anchor.x;
      const ay = anchor.y;
      if (
        !Number.isFinite(ax) ||
        !Number.isFinite(ay) ||
        ax < -30 ||
        ax > viewport.width + 30 ||
        ay < -30 ||
        ay > viewport.height + 30
      ) {
        hide(node);
        continue;
      }

      const w =
        node.chip.offsetWidth > 0
          ? node.chip.offsetWidth
          : estimateWidth(node.item.label);
      const h = node.chip.offsetHeight > 0 ? node.chip.offsetHeight : CHIP_HEIGHT;
      const placeHint = node.item.place;
      let x: number;
      let y: number;
      if (placeHint === "top") {
        x = ax - w / 2;
        y = ay - 52 - h;
      } else if (placeHint === "bottom") {
        x = ax - w / 2;
        y = ay + 46;
      } else if (placeHint === "left") {
        x = ax - CHIP_OFFSET - w;
        y = ay - h / 2;
      } else if (placeHint === "right") {
        x = ax + CHIP_OFFSET;
        y = ay - h / 2;
      } else {
        const side = ax < viewport.width * 0.5 ? -1 : 1;
        const dy = ay < viewport.height * 0.44 ? -44 : 36;
        x = side < 0 ? ax - CHIP_OFFSET - w : ax + CHIP_OFFSET;
        y = ay + dy - h / 2;
      }

      const box: WorkBox = { node, ax, ay, x, y, w, h };
      clampBox(box, viewport);
      pushOutOfChrome(box, chrome, viewport);
      visible.push(box);
    }

    const first = visible[0];
    const second = visible[1];
    if (first !== undefined && second !== undefined) {
      separatePair(first, second, viewport, chrome);
      if (!finalSeparation(first, second, viewport, chrome)) {
        hide(second.node);
        visible.pop();
      }
    }

    const boxes: CalloutBox[] = [];
    for (const box of visible) {
      place(box);
      boxes.push({
        target: box.node.item.target,
        label: box.node.item.label,
        x: Math.round(box.x),
        y: Math.round(box.y),
        w: Math.round(box.w),
        h: Math.round(box.h),
        ax: Math.round(box.ax),
        ay: Math.round(box.ay),
      });
    }
    visibleBoxes = boxes;
    return boxes;
  }

  return {
    rebuild,
    layout,
    boxes(): CalloutBox[] {
      return visibleBoxes;
    },
    destroy(): void {
      clear();
    },
  };
}
