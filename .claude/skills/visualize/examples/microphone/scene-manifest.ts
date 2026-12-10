import type { SceneManifest } from "../../kit/model/types.ts";

/**
 * The Node-safe claim about this page's scene: the one mode it draws and the
 * kit primitives it names. Plain data, so a build validates the story
 * without loading the drawing engine.
 */
const manifest: SceneManifest = {
  modes: {
    "3d": {
      primitives: [
        "cutawayCylinder",
        "boxPlate",
        "spring",
        "airVolume",
        "flowRibbon",
        "stack",
        "baseMount",
        "billboard",
      ],
    },
  },
};

export default manifest;
