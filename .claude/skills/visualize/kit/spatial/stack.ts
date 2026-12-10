import * as THREE from "three";
import {
  addArchitecturalEdges,
  createClayMaterial,
  type MonochromeKey,
  type StudioTheme,
} from "../engine-a/engine-a.ts";
import {
  labelSprite,
  markSpatialPart,
  type SpatialPart,
} from "./billboard.ts";

export interface StackOptions {
  label: string;
  position?: [number, number, number];
  count?: number;
  size?: [number, number, number];
  theme?: StudioTheme;
}

const STACK_TONES: readonly MonochromeKey[] = [
  "clayLight",
  "clayMid",
  "clayDark",
];

/**
 * An ordered pile of plates with the count in its label. The callout
 * anchor is the centre of the top plate's top face.
 */
export function stack(options: StackOptions): SpatialPart {
  const count = Math.max(1, Math.round(options.count ?? 3));
  const size = options.size ?? [1.8, 0.22, 1.2];
  const gap = 0.06;
  const totalHeight = count * size[1] + (count - 1) * gap;

  const group = new THREE.Group();
  group.name = "stack";
  let topPlate: THREE.Mesh | null = null;

  for (let index = 0; index < count; index += 1) {
    const y = -totalHeight / 2 + size[1] / 2 + index * (size[1] + gap);
    const tone = STACK_TONES[index % STACK_TONES.length] ?? "clayLight";
    const plate = new THREE.Mesh(
      new THREE.BoxGeometry(size[0], size[1], size[2]),
      createClayMaterial(tone),
    );
    plate.name = `stack_plate_${index}`;
    plate.position.set(0, y, 0);
    addArchitecturalEdges(plate, 18);
    group.add(plate);
    topPlate = plate;
  }

  if (topPlate === null) {
    throw new Error("stack() could not build its top plate.");
  }

  const labelText = `${options.label} (${count})`;
  const labelHeight = 0.42;
  const label = labelSprite(labelText, {
    theme: options.theme,
    height: labelHeight,
  });
  label.position.set(0, totalHeight / 2 + 0.16 + labelHeight / 2, 0);
  group.add(label);

  if (options.position) {
    group.position.set(
      options.position[0],
      options.position[1],
      options.position[2],
    );
  }

  const anchor = new THREE.Vector3(0, totalHeight / 2, 0);
  return markSpatialPart(group, "stack", labelText, anchor, topPlate);
}
