import type { SceneManifest } from "../../kit/model/types.ts";

/**
 * The Node-safe claim about this page's scenes: both modes, and the kit
 * primitives each one names. Plain data, so a build validates the story
 * without loading the drawing engines.
 */
const manifest: SceneManifest = {
  modes: {
    "2d": { primitives: ["stageNode", "flowPipe", "strip", "track", "arcLink"] },
    "3d": { primitives: ["nodeBlock", "link", "region", "billboard"] },
  },
};

export default manifest;
