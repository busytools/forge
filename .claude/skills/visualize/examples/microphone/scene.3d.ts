import * as THREE from "three";
import {
  airVolume, baseMount, boxPlate, createStudioStage, cutawayCylinder, flowRibbon, spring,
  type AccentKey, type CameraPresetConfig, type StudioTheme,
} from "../../kit/engine-a/engine-a.ts";
import {
  billboard, labelSprite, registerSpatialPart, rethemeLabels, stack,
} from "../../kit/spatial/index.ts";
import type { SceneController, SceneModule } from "../../kit/model/types.ts";

/**
 * The 3D stage: a cutaway microphone on the X axis, with the sound wave in
 * front of the capsule, the diaphragm, coil and magnet inside, the ADC and
 * its signal ribbon to the right, and the PCM frame pile under the text.
 */

const HERO_CAMERA: CameraPresetConfig = {
  position: [-3.8, 3.0, 11.0], target: [-0.9, -0.1, 0], zoom: 0.9,
};

const CAMERA_PRESETS: Record<string, CameraPresetConfig> = {
  hero: HERO_CAMERA,
  wave: { position: [-6.2, 2.4, 9.0], target: [-4.2, 0.2, 0], zoom: 1.15 },
  diaphragm: { position: [-4.4, 2.0, 8.4], target: [-2.9, 0.2, 0], zoom: 1.5 },
  coil: { position: [-4.2, 2.2, 8.6], target: [-2.3, 0.2, 0], zoom: 1.4 },
  adc: { position: [0.8, 2.2, 9.0], target: [1.2, 0.2, 0], zoom: 1.3 },
  frames: { position: [2.6, 1.8, 9.2], target: [3.0, -0.8, 0], zoom: 1.25 },
  text: { position: [3.0, 2.8, 9.4], target: [3.1, 0.6, 0], zoom: 1.15 },
};

/**
 * A portrait frame gives the subtitle and the dock the bottom of the
 * screen, and the wide framing puts the wave off the left edge. The hero
 * and the model view recentre the machine and the frame pile in the band
 * that is still drawn.
 */
const NARROW_CAMERAS: Partial<Record<string, CameraPresetConfig>> = {
  hero: { position: [-4.3, 3.1, 12.0], target: [-3.5, 0.0, 0], zoom: 0.85 },
  frames: { position: [2.9, 1.75, 10.6], target: [3.0, -0.85, 0], zoom: 0.95 },
  text: { position: [3.1, 2.6, 11.6], target: [3.3, -0.15, 0], zoom: 0.66 },
};

const NARROW_WIDTH = 700;
const FRAME_PLATE_COUNT = 5;
const FRAME_LABEL_HEIGHT = 0.4;

const scene: SceneModule = {
  PRIMITIVES: [
    "cutawayCylinder", "boxPlate", "spring", "airVolume",
    "flowRibbon", "stack", "baseMount", "billboard",
  ],
  mount(canvas, ctx) {
    const stage = createStudioStage(canvas, {
      theme: ctx.theme, frustumSize: 9.5, cameraPresets: CAMERA_PRESETS,
      initialCamera: "hero", pixelRatioCap: 2,
    });
    let currentTheme: StudioTheme = ctx.theme;
    stage.root.add(baseMount({ y: -2.4, radius: 6.4 }));

    const capsule = new THREE.Group();
    capsule.name = "capsule_part";
    capsule.position.y = 0.1;
    capsule.add(cutawayCylinder({
      x0: -3.5, length: 2.1, rOuter: 1.05, rInner: 0.92, openDeg: 150,
      tone: "clayLight", roughness: 0.7, metalness: 0.08, segments: 88,
    }));
    const wave = airVolume({
      x0: -5.8, length: 2.3, rInner: 0.42, rOuter: 1.0, intakeFlare: 0.2,
      color: "cobalt", secondaryColor: 0x60a5fa, opacity: 0.34, speed: 0.7,
      puffCount: 80, swirl: 0.8,
    });
    capsule.add(wave.group);
    stage.registerPart("capsule", capsule, {
      anchor: [-2.45, 1.05, 0.55], accent: "cobalt",
    });

    const diaphragm = new THREE.Group();
    diaphragm.name = "diaphragm_part";
    diaphragm.position.set(-3.0, 0.1, 0);
    diaphragm.add(cutawayCylinder({
      length: 0.08, rOuter: 0.88, rInner: 0.02, openDeg: 0, tone: "clayLight",
      roughness: 0.55, segments: 64, edgeThresholdDeg: 30,
    }));
    stage.registerPart("diaphragm", diaphragm, {
      anchor: [0, 0.88, 0.1], accent: "teal",
    });

    const coil = new THREE.Group();
    coil.name = "coil_part";
    coil.position.set(-2.4, 0.1, 0);
    coil.add(spring({ r: 0.36, length: 0.55, turns: 6, axis: "x", tone: "graphite" }));
    stage.registerPart("coil", coil, { anchor: [0, 0.42, 0.3], accent: "orange" });

    const magnet = new THREE.Group();
    magnet.name = "magnet_part";
    magnet.position.set(-1.9, 0.1, 0);
    magnet.add(boxPlate({ w: 0.5, h: 1.1, d: 1.1, tone: "clayDark", metalness: 0.3 }));
    stage.registerPart("magnet", magnet, { anchor: [0, 0.55, 0.4], accent: "gold" });

    const signal = flowRibbon({
      curves: [[
        [-2.2, 0.55, 0.25], [-1.5, 1.0, 0.4], [-0.5, 0.95, 0.45],
        [0.5, 0.65, 0.35], [0.85, 0.4, 0.25],
      ]],
      radius: 0.055, color: "teal", speed: 0.8, particleCount: 18, opacity: 0.5,
    });
    stage.registerPart("signal", signal.group, {
      anchor: [-0.5, 1.05, 0.5], accent: "teal",
    });

    const adc = new THREE.Group();
    adc.name = "adc_part";
    adc.position.set(1.55, 0.1, 0);
    adc.add(boxPlate({ w: 1.3, h: 0.9, d: 1.1, tone: "clayMid" }));
    stage.registerPart("adc", adc, { anchor: [0, 0.45, 0.35], accent: "cobalt" });

    const frames = stack({
      label: "frames", position: [3.3, -1.5, 0], count: FRAME_PLATE_COUNT,
      size: [0.9, 0.22, 0.7], theme: ctx.theme,
    });

    // The stack labels its schematic plate count, which sits beside the
    // sim's real frame count and contradicts it. Drop that label and draw
    // the count the model reports instead; the plates stay a schematic.
    let frameLabelY = 1.04;
    const stockLabel = frames.object.children.find(
      (child) => child.userData["isBillboardLabel"] === true,
    );
    if (stockLabel !== undefined) {
      frameLabelY = stockLabel.position.y;
      frames.object.remove(stockLabel);
      if (stockLabel instanceof THREE.Sprite) {
        stockLabel.material.map?.dispose();
        stockLabel.material.dispose();
      }
    }

    let frameLabel: THREE.Sprite | null = null;
    let frameLabelText = "";
    function setFrameLabel(text: string): void {
      if (frameLabel !== null && text === frameLabelText) return;
      if (frameLabel !== null) {
        frameLabel.removeFromParent();
        frameLabel.material.map?.dispose();
        frameLabel.material.dispose();
      }
      frameLabelText = text;
      frameLabel = labelSprite(text, { theme: currentTheme, height: FRAME_LABEL_HEIGHT });
      frameLabel.position.set(0, frameLabelY, 0);
      frames.object.add(frameLabel);
    }

    registerSpatialPart(stage, "frames", frames, { accent: "gold" });

    // Sits low enough that the fixed challenge card clears the whole chip in
    // the portrait text framing, where the label projects into its band.
    const text = billboard({
      text: "the text", position: [3.3, 1.2, 0], height: 0.5, theme: ctx.theme,
    });
    registerSpatialPart(stage, "text", text, { accent: "orange" });

    let lastPreset = "hero";
    let lastZoom: number | undefined;
    function applyCamera(): void {
      const narrow = canvas.clientWidth > 0 && canvas.clientWidth < NARROW_WIDTH;
      const base = CAMERA_PRESETS[lastPreset] ?? HERO_CAMERA;
      const narrowPreset = narrow ? NARROW_CAMERAS[lastPreset] : undefined;
      const preset = narrowPreset ?? base;
      let zoom: number;
      if (lastZoom !== undefined) zoom = lastZoom;
      else if (narrowPreset !== undefined) zoom = narrowPreset.zoom ?? 1;
      else if (narrow) zoom = (base.zoom ?? 1) * 0.88;
      else zoom = base.zoom ?? 1;
      stage.setCameraPreset(lastPreset, preset);
      stage.goToCamera(lastPreset, zoom);
      if (narrow) {
        // A step cut from a portrait view arrives too late for a glide to
        // read: settle at once so the step's own framing is what is drawn.
        stage.camera.position.set(...preset.position);
        stage.controls.target.set(...preset.target);
        stage.camera.zoom = zoom;
        stage.camera.updateProjectionMatrix();
        stage.controls.update();
      }
    }
    let elapsed = 0;

    const controller: SceneController = {
      setFocus(ids, accents) {
        // The story types accents as plain strings; their values are the
        // engine's own AccentKey set, which is the vocabulary a scene speaks.
        stage.setFocus(ids, accents as Record<string, AccentKey> | undefined);
      },
      setReveal(ids) { stage.setReveal(ids); },
      setCamera(preset, zoom) { lastPreset = preset; lastZoom = zoom; applyCamera(); },
      resetCamera() { stage.resetCamera(); },
      settle() { stage.settle(); },
      appliedTarget() { return stage.getAppliedTarget(); },
      drawn() { return stage.getDrawnCount(); },
      setTheme(theme) {
        currentTheme = theme;
        stage.setTheme(theme);
        rethemeLabels(stage.root, theme);
      },
      resize() { stage.resize(); applyCamera(); },
      getCalloutPos(id) { return stage.projectAnchor(id); },
      update(dt, sim, _params, _step) {
        const safeDt = Number.isFinite(dt) ? Math.max(0, Math.min(0.1, dt)) : 0.016;
        elapsed += safeDt;
        const wobble = Math.sin(elapsed * 9) * 0.02;
        diaphragm.position.x = -3.0 + wobble;
        coil.position.x = -2.4 + wobble;
        const framesFact = sim["frames"];
        if (framesFact !== undefined) {
          setFrameLabel(`${Math.round(framesFact.value)} frames`);
        }
        wave.update(safeDt);
        signal.update(safeDt);
        stage.render(safeDt);
      },
      dispose() { stage.dispose(); },
    };
    return controller;
  },
};

export default scene;
