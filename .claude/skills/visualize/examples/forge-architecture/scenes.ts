import type { Mode, SceneModule } from "../../kit/model/types.ts";
import scene2d from "./scene.2d.ts";
import scene3d from "./scene.3d.ts";

const scenes: Partial<Record<Mode, SceneModule>> = {
  "2d": scene2d,
  "3d": scene3d,
};

export default scenes;
