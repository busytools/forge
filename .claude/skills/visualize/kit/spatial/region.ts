import * as THREE from "three";
import {
  addArchitecturalEdges,
  createClayMaterial,
  type StudioTheme,
} from "../engine-a/engine-a.ts";
import {
  labelSprite,
  markSpatialPart,
  type SpatialPart,
} from "./billboard.ts";

export interface RegionOptions {
  label: string;
  position?: [number, number, number];
  size?: [number, number, number];
  theme?: StudioTheme;
}

/**
 * A translucent container with contour edges and an eyebrow label. The
 * callout anchor is the centre of the top face.
 */
export function region(options: RegionOptions): SpatialPart {
  const size = options.size ?? [3.0, 1.8, 1.6];
  const group = new THREE.Group();
  group.name = "region";

  const material = createClayMaterial("clayMid", {
    roughness: 0.92,
    metalness: 0.02,
    side: THREE.DoubleSide,
  });
  material.transparent = true;
  material.opacity = 0.16;
  material.depthWrite = false;
  material.userData.baseOpacity = 0.16;
  material.userData.baseTransparent = true;

  const container = new THREE.Mesh(
    new THREE.BoxGeometry(size[0], size[1], size[2]),
    material,
  );
  container.name = "region_container";
  addArchitecturalEdges(container, 18, { opacity: 0.32 });
  group.add(container);

  const labelHeight = 0.38;
  const label = labelSprite(options.label, {
    theme: options.theme,
    height: labelHeight,
  });
  const labelWidth = label.userData.labelWorldWidth as number;
  label.position.set(
    -size[0] / 2 + labelWidth / 2,
    size[1] / 2 + 0.14 + labelHeight / 2,
    size[2] / 2,
  );
  group.add(label);

  if (options.position) {
    group.position.set(
      options.position[0],
      options.position[1],
      options.position[2],
    );
  }

  const anchor = new THREE.Vector3(0, size[1] / 2, 0);
  return markSpatialPart(group, "region", options.label, anchor, container);
}
