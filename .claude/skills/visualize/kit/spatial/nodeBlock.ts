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

export interface NodeBlockOptions {
  label: string;
  position?: [number, number, number];
  size?: [number, number, number];
  tone?: MonochromeKey;
  theme?: StudioTheme;
}

/**
 * A single architectural plate with contour edges and a billboard label.
 * The callout anchor is the centre of the top face.
 */
export function nodeBlock(options: NodeBlockOptions): SpatialPart {
  const size = options.size ?? [2.4, 0.7, 1.4];
  const group = new THREE.Group();
  group.name = "nodeBlock";

  const plate = new THREE.Mesh(
    new THREE.BoxGeometry(size[0], size[1], size[2]),
    createClayMaterial(options.tone ?? "clayLight"),
  );
  plate.name = "nodeBlock_plate";
  addArchitecturalEdges(plate, 18);
  group.add(plate);

  const labelHeight = 0.42;
  const label = labelSprite(options.label, {
    theme: options.theme,
    height: labelHeight,
  });
  label.position.set(0, size[1] / 2 + 0.16 + labelHeight / 2, 0);
  group.add(label);

  if (options.position) {
    group.position.set(
      options.position[0],
      options.position[1],
      options.position[2],
    );
  }

  const anchor = new THREE.Vector3(0, size[1] / 2, 0);
  return markSpatialPart(group, "nodeBlock", options.label, anchor, plate);
}
