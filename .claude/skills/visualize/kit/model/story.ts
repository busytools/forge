import type { Mode, SceneManifest, SceneModule, Story } from "./types.ts";

/**
 * Every drawing primitive a scene may name. The names come from the kits:
 * engine-a's CAD parts, engine-c's tactile and editorial stage methods, and
 * the six general spatial parts. A scene's PRIMITIVES list is its claim on
 * the kit, so a name outside this set is a typo or a missing part.
 */
export const KNOWN_PRIMITIVES: ReadonlySet<string> = new Set([
  // engine-a
  "cutawayCylinder", "bladeRing", "shaft", "pipe", "spring", "gear",
  "combustorRing", "baseMount", "flowRibbon", "glassVessel", "liquidVolume",
  "pistonPlunger", "mistCone", "airVolume", "jetPlume", "boxPlate", "gasVolume",
  // engine-c tactile
  "strip", "track", "arcLink", "stageNode", "flowPipe",
  // engine-c editorial
  "upsertZone", "upsertNode", "upsertArrayRow", "upsertConnector", "upsertPacket",
  // spatial
  "nodeBlock", "link", "region", "lane", "stack", "billboard",
]);

/**
 * Every accent a step may name. The palette reserves these five tokens for
 * focus and invisible forces, and the engine reads the name as a token key,
 * so a name outside this set paints nothing.
 */
export const KNOWN_ACCENTS: ReadonlySet<string> = new Set([
  "orange", "cobalt", "ember", "teal", "gold",
]);

function mentions(text: string, phrase: string): boolean {
  return text.toLowerCase().includes(phrase.toLowerCase());
}

/** The primitive list one mode claims, checked against the kit's known parts. */
function validatePrimitives(mode: Mode, primitives: string[]): string[] {
  const problems: string[] = [];
  if (primitives.length === 0) {
    problems.push(`story: the "${mode}" scene declares no PRIMITIVES`);
    return problems;
  }
  for (const name of primitives) {
    if (!KNOWN_PRIMITIVES.has(name)) {
      problems.push(`story: the "${mode}" scene names the unknown primitive "${name}"`);
    }
  }
  return problems;
}

/**
 * Structural problems with a story: the declared modes have scenes built from
 * known primitives (from the loaded modules or the Node-safe manifest), the
 * steps run contiguously with at most two callouts and only the palette's
 * accents, a step does not override a variant's own params, claims and
 * coverage places point at real steps, a deferred core topic carries a why
 * and an about mention, and there is at least one variant and two steps. An
 * empty array means the story is structurally sound.
 */
export function validateStory(
  story: Story,
  scenes?: Partial<Record<Mode, SceneModule>>,
  manifest?: SceneManifest,
): string[] {
  const problems: string[] = [];

  if (story.modes.length === 0) problems.push("story: declare at least one mode");
  if (!/^[a-z0-9][a-z0-9-]*$/.test(story.sceneId)) {
    problems.push(
      `story: sceneId "${story.sceneId}" must be lowercase letters, digits and hyphens, starting with a letter or digit`,
    );
  }
  if (scenes !== undefined) {
    for (const mode of story.modes) {
      const scene = scenes[mode];
      if (scene === undefined) {
        problems.push(`story: mode "${mode}" is declared but no scene is provided`);
        continue;
      }
      problems.push(...validatePrimitives(mode, scene.PRIMITIVES));
    }
  }
  if (manifest !== undefined) {
    for (const mode of story.modes) {
      const scene = manifest.modes[mode];
      if (scene === undefined) {
        problems.push(`story: mode "${mode}" is declared but no scene is provided`);
        continue;
      }
      problems.push(...validatePrimitives(mode, scene.primitives));
    }
  }

  if (story.variants.length === 0) problems.push("story: at least one variant is required");
  for (const control of story.controls) {
    if (!Number.isFinite(control.min) || !Number.isFinite(control.max)) {
      problems.push(
        `story: control "${control.id}" has non-finite bounds (${control.min} to ${control.max}); the tune slider needs a real range`,
      );
    } else if (control.min > control.max) {
      problems.push(`story: control "${control.id}" has min ${control.min} above max ${control.max}`);
    }
  }
  if (story.steps.length < 2) {
    problems.push(`story: at least two steps are required, found ${story.steps.length}`);
  }
  story.steps.forEach((step, position) => {
    if (step.step !== position + 1) {
      problems.push(`story: steps must run contiguously from 1; position ${position + 1} is numbered ${step.step}`);
    }
    if (step.callouts.length > 2) {
      problems.push(
        `story: step ${step.step} has ${step.callouts.length} callouts; at most two fit on a step`,
      );
    }
    for (const [part, accent] of Object.entries(step.accents ?? {})) {
      if (!KNOWN_ACCENTS.has(accent)) {
        problems.push(
          `story: step ${step.step} accents paints "${part}" with the unknown accent "${accent}"; use ${[...KNOWN_ACCENTS].join(", ")}`,
        );
      }
      // The accent vocabulary is reserved for focus: a key outside the
      // step's focus can only be a typo, and the scene paints nothing for it.
      if (step.focus === null || !step.focus.includes(part)) {
        problems.push(
          `story: step ${step.step} accents paints "${part}", which the step does not focus; an accent marks a focused part`,
        );
      }
    }
  });

  const variantKeys = new Set<string>();
  for (const variant of story.variants) {
    for (const key of Object.keys(variant.defaults)) variantKeys.add(key);
  }
  for (const step of story.steps) {
    for (const key of Object.keys(step.params ?? {})) {
      if (variantKeys.has(key)) {
        problems.push(`story: step ${step.step} params names the variant key "${key}"; a variant key lives only in variants[].defaults`);
      }
    }
  }

  const stepNumbers = new Set(story.steps.map((step) => step.step));
  for (const claim of story.claims) {
    if (!stepNumbers.has(claim.step)) {
      problems.push(`story: claim "${claim.text}" names step ${claim.step}, which does not exist`);
    }
  }

  const topics = story.coverage.topics;
  if (topics.length === 0) problems.push("story: coverage has no topics");
  for (const topic of topics) {
    if (topic.where === "deferred") {
      if (topic.why === undefined || topic.why.trim().length === 0) {
        problems.push(`story: the deferred topic "${topic.topic}" has no why`);
      }
      if (topic.core !== false && !mentions(story.about, topic.topic)) {
        problems.push(`story: the deferred core topic "${topic.topic}" is not mentioned in the about text`);
      }
      continue;
    }
    if (topic.where === "challenge") continue;
    const match = /^step:(\d+)$/.exec(topic.where);
    if (match === null) {
      problems.push(`story: topic "${topic.topic}" is placed at "${topic.where}", which is not step:N, the challenge or deferred`);
      continue;
    }
    const number = Number(match[1]);
    if (!stepNumbers.has(number)) {
      problems.push(`story: topic "${topic.topic}" is placed at "${topic.where}", but there is no step ${number}`);
    }
  }

  return [...new Set(problems)];
}
