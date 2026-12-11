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

export interface LaneOptions {
  label: string;
  position?: [number, number, number];
  slots?: number;
  length?: number;
  width?: number;
  height?: number;
  theme?: StudioTheme;
}

/**
 * An ordered channel: a milled rail with numbered slot plates. The callout
 * anchor is the centre of the first slot's top face.
 */
export function lane(options: LaneOptions): SpatialPart {
  const slots = Math.max(1, Math.round(options.slots ?? 4));
  const length = options.length ?? 3.8;
  const width = options.width ?? 1.2;
  const height = options.height ?? 0.28;

  const group = new THREE.Group();
  group.name = "lane";

  const rail = new THREE.Mesh(
    new THREE.BoxGeometry(length, height, width),
    createClayMaterial("clayMid"),
  );
  rail.name = "lane_rail";
  addArchitecturalEdges(rail, 18);
  group.add(rail);

  const slotWidth = (length / slots) * 0.72;
  const slotDepth = width * 0.72;
  const slotHeight = 0.12;
  let firstSlot: THREE.Mesh | null = null;

  for (let index = 0; index < slots; index += 1) {
    const x = -length / 2 + (index + 0.5) * (length / slots);
    const slot = new THREE.Mesh(
      new THREE.BoxGeometry(slotWidth, slotHeight, slotDepth),
      createClayMaterial(index % 2 === 0 ? "clayLight" : "clayDark"),
    );
    slot.name = `lane_slot_${index}`;
    slot.position.set(x, height / 2 + slotHeight / 2, 0);
    addArchitecturalEdges(slot, 18);
    group.add(slot);
    if (firstSlot === null) firstSlot = slot;

    const numeral = labelSprite(String(index + 1), {
      theme: options.theme,
      height: 0.24,
    });
    numeral.position.set(x, height / 2 + slotHeight + 0.2, 0);
    group.add(numeral);
  }

  if (firstSlot === null) {
    throw new Error("lane() could not build its first slot.");
  }

  const labelHeight = 0.4;
  const label = labelSprite(options.label, {
    theme: options.theme,
    height: labelHeight,
  });
  label.position.set(0, height / 2 + slotHeight + 0.62, 0);
  group.add(label);

  if (options.position) {
    group.position.set(
      options.position[0],
      options.position[1],
      options.position[2],
    );
  }

  const anchor = new THREE.Vector3(
    firstSlot.position.x,
    firstSlot.position.y + slotHeight / 2,
    0,
  );
  return markSpatialPart(group, "lane", options.label, anchor, firstSlot);
}
