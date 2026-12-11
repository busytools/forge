import * as THREE from "three";
import type { StudioTheme } from "../engine-a/engine-a.ts";

/**
 * The general 3D vocabulary's shared label. A sprite always faces the
 * camera, which is what makes it a billboard: no per-frame orientation
 * bookkeeping is needed.
 */

export interface SpatialPart {
  object: THREE.Group;
  anchor: THREE.Vector3;
  label: string;
  update?: (dt: number) => void;
}

export interface LabelOptions {
  theme?: StudioTheme;
  height?: number;
}

const LABEL_FONT = '600 64px "Studio Sans", ui-sans-serif, system-ui, sans-serif';

function drawLabelCanvas(
  text: string,
  theme: StudioTheme | undefined,
): HTMLCanvasElement | null {
  if (typeof document === "undefined") return null;
  const probe = document.createElement("canvas").getContext("2d");
  if (!probe) return null;
  probe.font = LABEL_FONT;
  const textWidth = Math.max(64, Math.ceil(probe.measureText(text).width));
  const padX = 30;
  const padY = 18;
  const width = textWidth + padX * 2;
  const height = 64 + padY * 2;
  const scale = 2;

  const canvas = document.createElement("canvas");
  canvas.width = width * scale;
  canvas.height = height * scale;
  const ctx = canvas.getContext("2d");
  if (!ctx) return null;

  ctx.scale(scale, scale);
  ctx.font = LABEL_FONT;
  ctx.textAlign = "center";
  ctx.textBaseline = "middle";
  const dark = theme === "dark";

  ctx.beginPath();
  ctx.roundRect(1, 1, width - 2, height - 2, 12);
  ctx.fillStyle = dark ? "rgba(26, 29, 36, 0.94)" : "rgba(247, 246, 242, 0.95)";
  ctx.fill();
  ctx.lineWidth = 1.5;
  ctx.strokeStyle = dark
    ? "rgba(255, 255, 255, 0.16)"
    : "rgba(45, 48, 54, 0.18)";
  ctx.stroke();

  ctx.fillStyle = dark ? "#f7f6f2" : "#2d3036";
  ctx.fillText(text, width / 2, height / 2 + 2);
  return canvas;
}

function labelTexture(canvas: HTMLCanvasElement): THREE.CanvasTexture {
  const texture = new THREE.CanvasTexture(canvas);
  texture.colorSpace = THREE.SRGBColorSpace;
  texture.minFilter = THREE.LinearFilter;
  texture.magFilter = THREE.LinearFilter;
  return texture;
}

export function labelSprite(
  text: string,
  options: LabelOptions = {},
): THREE.Sprite {
  const worldHeight = options.height ?? 0.42;
  const material = new THREE.SpriteMaterial({
    transparent: true,
    depthTest: false,
    depthWrite: false,
  });
  const canvas = drawLabelCanvas(text, options.theme);
  if (canvas) {
    material.map = labelTexture(canvas);
  }

  const sprite = new THREE.Sprite(material);
  const aspect = canvas ? canvas.width / canvas.height : 2.4;
  sprite.scale.set(worldHeight * aspect, worldHeight, 1);
  sprite.renderOrder = 10;
  sprite.userData.isBillboardLabel = true;
  sprite.userData.labelText = text;
  sprite.userData.labelTheme = options.theme;
  sprite.userData.labelWorldHeight = worldHeight;
  sprite.userData.labelWorldWidth = worldHeight * aspect;
  return sprite;
}

/**
 * Redraw a label's chip for a new theme. A label sprite bakes its theme into
 * the canvas it was drawn on, so one created at mount keeps a light chip on
 * a page that has since gone dark until it is redrawn here.
 */
export function rethemeLabel(sprite: THREE.Sprite, theme: StudioTheme): void {
  if (sprite.userData.labelTheme === theme) return;
  sprite.userData.labelTheme = theme;
  const text =
    typeof sprite.userData.labelText === "string" ? sprite.userData.labelText : "";
  const material = sprite.material;
  material.map?.dispose();
  const canvas = drawLabelCanvas(text, theme);
  material.map = canvas === null ? null : labelTexture(canvas);
  material.needsUpdate = true;
}

/** Redraw every label under `root` for the theme, after an engine's setTheme. */
export function rethemeLabels(root: THREE.Object3D, theme: StudioTheme): void {
  root.traverse((object) => {
    if (object instanceof THREE.Sprite && object.userData.isBillboardLabel === true) {
      rethemeLabel(object, theme);
    }
  });
}

export function markSpatialPart(
  object: THREE.Group,
  kind: string,
  label: string,
  anchor: THREE.Vector3,
  anchorTarget: THREE.Object3D,
  update?: (dt: number) => void,
): SpatialPart {
  object.userData.isSpatialPart = true;
  object.userData.spatialKind = kind;
  object.userData.label = label;
  object.userData.anchor = anchor.clone();
  object.userData.anchorTarget = anchorTarget;
  return update
    ? { object, anchor, label, update }
    : { object, anchor, label };
}

export interface BillboardOptions {
  text: string;
  position?: [number, number, number];
  height?: number;
  theme?: StudioTheme;
}

/**
 * A camera-facing label on its own: the part the other five hang their
 * names from.
 */
export function billboard(options: BillboardOptions): SpatialPart {
  const group = new THREE.Group();
  group.name = "billboard";
  const sprite = labelSprite(options.text, {
    theme: options.theme,
    height: options.height,
  });
  group.add(sprite);
  if (options.position) {
    group.position.set(
      options.position[0],
      options.position[1],
      options.position[2],
    );
  }
  const worldHeight = sprite.userData.labelWorldHeight as number;
  const anchor = new THREE.Vector3(0, -worldHeight / 2, 0);
  return markSpatialPart(group, "billboard", options.text, anchor, sprite);
}
