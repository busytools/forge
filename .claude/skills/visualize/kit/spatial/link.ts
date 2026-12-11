import * as THREE from "three";
import {
  ACCENT_TOKENS,
  createClayMaterial,
  flowRibbon,
  type AccentKey,
  type MonochromeKey,
  type StudioTheme,
} from "../engine-a/engine-a.ts";
import {
  labelSprite,
  markSpatialPart,
  type SpatialPart,
} from "./billboard.ts";

export interface LinkOptions {
  from: [number, number, number];
  to: [number, number, number];
  label?: string;
  radius?: number;
  tone?: MonochromeKey;
  packets?: number;
  flow?: boolean;
  flowColor?: AccentKey;
  theme?: StudioTheme;
}

/**
 * A link between two anchors: a clay tube by default, or the vendored
 * flow ribbon when the force is invisible. Packets ride the tube; the
 * callout anchor is the midpoint raised onto the surface.
 */
export function link(options: LinkOptions): SpatialPart {
  const from = new THREE.Vector3(
    options.from[0],
    options.from[1],
    options.from[2],
  );
  const to = new THREE.Vector3(options.to[0], options.to[1], options.to[2]);
  const direction = to.clone().sub(from);
  if (direction.lengthSq() < 1e-9) {
    throw new Error("link() requires two distinct anchors.");
  }
  const axis = direction.clone().normalize();
  const up = new THREE.Vector3(0, 1, 0);
  const perpendicular = up.clone().addScaledVector(axis, -axis.dot(up));
  if (perpendicular.lengthSq() < 1e-6) perpendicular.set(1, 0, 0);
  perpendicular.normalize();

  const radius = options.radius ?? 0.14;
  const mid = from.clone().add(to).multiplyScalar(0.5);
  const group = new THREE.Group();
  group.name = "link";

  let anchorTarget: THREE.Object3D;
  let anchorOffset = radius;
  let update: ((dt: number) => void) | undefined;

  if (options.flow) {
    const handle = flowRibbon({
      curves: [
        [
          [from.x, from.y, from.z],
          [
            mid.x + perpendicular.x * 0.35,
            mid.y + perpendicular.y * 0.35,
            mid.z + perpendicular.z * 0.35,
          ],
          [to.x, to.y, to.z],
        ],
      ],
      radius: radius * 1.6,
      color: options.flowColor ?? "teal",
      opacity: 0.3,
      speed: 0.4,
    });
    handle.group.name = "link_flow";
    handle.group.userData.paletteFlow = true;
    group.add(handle.group);
    anchorTarget = handle.group;
    anchorOffset = radius * 1.6;
    update = (dt: number) => {
      handle.update(dt);
    };
  } else {
    const curve = new THREE.LineCurve3(from, to);
    const tube = new THREE.Mesh(
      new THREE.TubeGeometry(curve, 24, radius, 12, false),
      createClayMaterial(options.tone ?? "clayMid", { roughness: 0.5 }),
    );
    tube.name = "link_tube";
    group.add(tube);
    anchorTarget = tube;

    const packetCount = Math.max(0, Math.round(options.packets ?? 0));
    if (packetCount > 0) {
      const packetMaterial = new THREE.MeshBasicMaterial({
        color: ACCENT_TOKENS[options.flowColor ?? "teal"],
      });
      const packets: THREE.Mesh[] = [];
      const phases: number[] = [];
      for (let index = 0; index < packetCount; index += 1) {
        const packet = new THREE.Mesh(
          new THREE.SphereGeometry(radius * 0.9, 16, 12),
          packetMaterial,
        );
        packet.name = `link_packet_${index}`;
        packet.userData.isFlowPrimitive = true;
        packet.userData.paletteFlow = true;
        phases.push((index + 0.5) / packetCount);
        packets.push(packet);
        group.add(packet);
      }
      let elapsed = 0;
      update = (dt: number) => {
        elapsed += dt;
        for (let index = 0; index < packets.length; index += 1) {
          const packet = packets[index];
          const phase = phases[index];
          if (!packet || phase === undefined) continue;
          const t = (phase + elapsed * 0.18) % 1;
          packet.position.lerpVectors(from, to, t);
        }
      };
    }
  }

  const labelText =
    options.label && options.label.trim().length > 0 ? options.label : "link";
  const label = labelSprite(labelText, {
    theme: options.theme,
    height: 0.34,
  });
  label.position
    .copy(mid)
    .addScaledVector(perpendicular, radius + 0.34);
  group.add(label);

  const anchor = mid
    .clone()
    .addScaledVector(perpendicular, anchorOffset);
  return markSpatialPart(group, "link", labelText, anchor, anchorTarget, update);
}
