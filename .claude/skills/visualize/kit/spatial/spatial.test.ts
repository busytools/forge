import { describe, it } from "node:test";
import assert from "node:assert/strict";
import * as THREE from "three";
import {
  billboard,
  lane,
  link,
  nodeBlock,
  region,
  stack,
  type SpatialPart,
} from "./index.ts";
import { classifyPalette, scenePaletteNodes } from "../gallery/palette.ts";

type Theme = "light" | "dark";

function buildParts(theme: Theme): Record<string, SpatialPart> {
  return {
    nodeBlock: nodeBlock({
      label: "Node",
      position: [-10, 0, 0],
      size: [2.2, 0.7, 1.2],
      theme,
    }),
    link: link({
      label: "Link",
      from: [-7.4, 0, 0],
      to: [-5.0, 0, 0],
      radius: 0.16,
      theme,
    }),
    region: region({
      label: "Region",
      position: [-2, 0, 0],
      size: [2.6, 1.6, 1.4],
      theme,
    }),
    lane: lane({
      label: "Lane",
      position: [3, 0, 0],
      slots: 4,
      length: 3.6,
      width: 1.2,
      height: 0.3,
      theme,
    }),
    stack: stack({
      label: "Stack",
      position: [7, 0, 0],
      count: 4,
      size: [1.6, 0.22, 1.2],
      theme,
    }),
    billboard: billboard({
      text: "Billboard",
      position: [10, 0.4, 0],
      height: 0.5,
      theme,
    }),
  };
}

function assembled(parts: Record<string, SpatialPart>): THREE.Group {
  const group = new THREE.Group();
  for (const part of Object.values(parts)) group.add(part.object);
  group.updateMatrixWorld(true);
  return group;
}

function labelSprites(part: SpatialPart): THREE.Sprite[] {
  const sprites: THREE.Sprite[] = [];
  part.object.traverse((object) => {
    if (object instanceof THREE.Sprite) sprites.push(object);
  });
  return sprites;
}

describe("spatial: labels", () => {
  for (const theme of ["light", "dark"] as const) {
    it(`every part carries a non-empty billboard label in ${theme}`, () => {
      const parts = buildParts(theme);
      for (const [id, part] of Object.entries(parts)) {
        assert.ok(part.label.trim().length > 0, `${id}: label is empty`);
        assert.equal(part.object.userData.label, part.label, `${id}: userData`);
        const sprites = labelSprites(part);
        assert.ok(sprites.length > 0, `${id}: no label sprite`);
        const labelled = sprites.find(
          (sprite) => sprite.userData.isBillboardLabel === true,
        );
        assert.ok(labelled, `${id}: no billboard label`);
        assert.equal(
          typeof labelled.userData.labelText,
          "string",
          `${id}: labelText type`,
        );
        assert.ok(
          String(labelled.userData.labelText).trim().length > 0,
          `${id}: labelText is empty`,
        );
      }
    });
  }

  it("the billboard part is a camera-facing sprite", () => {
    const part = billboard({ text: "Facing", height: 0.5 });
    const sprite = part.object.children.find(
      (child) => child instanceof THREE.Sprite,
    );
    assert.ok(sprite instanceof THREE.Sprite);
  });
});

describe("spatial: anchors", () => {
  it("every anchor sits on the surface of its solid", () => {
    const parts = buildParts("light");
    assembled(parts);
    const epsilon = 1e-4;
    for (const [id, part] of Object.entries(parts)) {
      const target = part.object.userData.anchorTarget;
      assert.ok(target instanceof THREE.Object3D, `${id}: no anchor target`);
      const box = new THREE.Box3().setFromObject(target);
      assert.equal(box.isEmpty(), false, `${id}: empty target bounds`);
      const point = part.object.localToWorld(part.anchor.clone());
      const min = box.min;
      const max = box.max;
      const inside =
        point.x >= min.x - epsilon &&
        point.x <= max.x + epsilon &&
        point.y >= min.y - epsilon &&
        point.y <= max.y + epsilon &&
        point.z >= min.z - epsilon &&
        point.z <= max.z + epsilon;
      const onFace =
        Math.abs(point.x - min.x) <= epsilon ||
        Math.abs(point.x - max.x) <= epsilon ||
        Math.abs(point.y - min.y) <= epsilon ||
        Math.abs(point.y - max.y) <= epsilon ||
        Math.abs(point.z - min.z) <= epsilon ||
        Math.abs(point.z - max.z) <= epsilon;
      assert.ok(
        inside && onFace,
        `${id}: anchor (${point.x}, ${point.y}, ${point.z}) is not on the solid surface`,
      );
    }
  });
});

describe("spatial: rest bounds", () => {
  it("the six parts occupy disjoint bounds at rest", () => {
    const parts = buildParts("light");
    assembled(parts);
    const boxes = Object.entries(parts).map(([id, part]) => ({
      id,
      box: new THREE.Box3().setFromObject(part.object),
    }));
    for (const entry of boxes) {
      assert.equal(entry.box.isEmpty(), false, `${entry.id}: empty bounds`);
    }
    for (let left = 0; left < boxes.length; left += 1) {
      for (let right = left + 1; right < boxes.length; right += 1) {
        const a = boxes[left];
        const b = boxes[right];
        if (!a || !b) continue;
        assert.equal(
          a.box.intersectsBox(b.box),
          false,
          `${a.id} and ${b.id} overlap at rest`,
        );
      }
    }
  });
});

describe("spatial: mono-only structure", () => {
  for (const theme of ["light", "dark"] as const) {
    it(`the six parts pass the palette classifier in ${theme}`, () => {
      const parts = buildParts(theme);
      const nodes = scenePaletteNodes(assembled(parts));
      assert.ok(nodes.length > 0, "no palette nodes collected");
      assert.deepEqual(classifyPalette(nodes), []);
    });
  }

  it("a link's packets are flow, so their accent is exempt", () => {
    const part = link({
      from: [-1, 0, 0],
      to: [1, 0, 0],
      packets: 3,
    });
    const nodes = scenePaletteNodes(assembled({ link: part }));
    assert.ok(nodes.some((node) => node.flow), "no flow node collected");
    assert.deepEqual(classifyPalette(nodes), []);
  });

  it("an invisible force uses the vendored flow ribbon", () => {
    const part = link({
      from: [-1, 0, 0],
      to: [1, 0, 0],
      flow: true,
      flowColor: "teal",
    });
    assert.equal(part.object.userData.paletteFlow, undefined);
    const flow = part.object.getObjectByName("link_flow");
    assert.ok(flow, "no flow ribbon group");
    assert.equal(flow.userData.paletteFlow, true);
    assert.equal(flow.userData.isFlowRibbon, true);
    const nodes = scenePaletteNodes(assembled({ link: part }));
    assert.ok(nodes.some((node) => node.flow), "no flow node collected");
    assert.deepEqual(classifyPalette(nodes), []);
  });
});
