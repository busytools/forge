import type { AccentKey, StudioStage } from "../engine-a/engine-a.ts";
import type { SpatialPart } from "./billboard.ts";

export * from "./billboard.ts";
export * from "./nodeBlock.ts";
export * from "./link.ts";
export * from "./region.ts";
export * from "./lane.ts";
export * from "./stack.ts";

export interface RegisterSpatialOptions {
  accent?: AccentKey;
}

/**
 * Register a part with the engine-a stage and carry its callout anchor
 * across. The palette id lets the color-lock walker map drawn meshes back
 * to the part the story focuses.
 */
export function registerSpatialPart(
  stage: StudioStage,
  id: string,
  part: SpatialPart,
  options: RegisterSpatialOptions = {},
): void {
  part.object.userData.paletteId = id;
  const registerOptions: {
    anchor: [number, number, number];
    accent?: AccentKey;
  } = {
    anchor: [part.anchor.x, part.anchor.y, part.anchor.z],
  };
  if (options.accent) registerOptions.accent = options.accent;
  stage.registerPart(id, part.object, registerOptions);
}
