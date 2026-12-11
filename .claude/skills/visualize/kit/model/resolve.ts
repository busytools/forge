import type {
  Explanation,
  ExplanationSpec,
  Params,
  Rendered,
  ResolvedStep,
  SceneManifest,
  Sim,
  Step,
  Story,
  Texts,
} from "./types.ts";
import { renderText } from "./slots.ts";
import { validateStory } from "./story.ts";

/** One variant of the story, as the resolver reads it. */
type Variant = Story["variants"][number];

function messageOf(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/**
 * Resolve one step for one variant: merge the variant's defaults with the
 * step's own params, evaluate the model at the step's `at` (0 when absent),
 * then render every text through the slot pass. `slotCount` counts the slot
 * occurrences across the step's title, narration, callouts, telemetry and
 * challenge.
 */
export function resolveStep(
  story: Story,
  simModel: ExplanationSpec["simModel"],
  step: Step,
  variant: Variant,
): ResolvedStep {
  const params: Params = { ...variant.defaults, ...step.params };
  const sim = simModel({ ...params }, variant.name, step.at ?? 0);
  let slotCount = 0;

  const render = (raw: string): string => {
    const rendered = renderText(raw, sim);
    slotCount += rendered.slotCount;
    return rendered.text;
  };

  const narration = renderText(step.narration, sim);
  slotCount += narration.slotCount;
  const title = render(step.title);
  const callouts = step.callouts.map((callout) => ({
    target: callout.target,
    label: render(callout.label),
  }));
  const telemetry = story.telemetry.map((entry) => ({
    id: entry.id,
    label: render(entry.label),
    text: render(entry.format(sim, params, variant.name)),
  }));
  const challenge = step.tryOut === undefined ? null : render(step.tryOut.prompt);

  const texts: Texts = {
    title,
    narration: narration.text,
    callouts,
    telemetry,
    challenge,
    voiceLinks: narration.links,
  };
  return { step: step.step, variant: variant.name, params, sim, texts, slotCount };
}

/**
 * Validate the story, then resolve every step against every variant.
 * A structurally invalid story throws with every problem on its own line;
 * a slot naming a missing path throws naming the path.
 */
export function renderExplanation(
  explanation: ExplanationSpec & { scenes?: Explanation["scenes"] },
  manifest?: SceneManifest,
): Rendered {
  const problems = validateStory(explanation.story, explanation.scenes, manifest);
  if (problems.length > 0) throw new Error(problems.join("\n"));
  const steps: ResolvedStep[] = [];
  for (const step of explanation.story.steps) {
    for (const variant of explanation.story.variants) {
      steps.push(resolveStep(explanation.story, explanation.simModel, step, variant));
    }
  }
  return {
    sceneId: explanation.story.sceneId,
    modes: [...explanation.story.modes],
    variants: explanation.story.variants.map((variant) => variant.name),
    steps,
    slotCount: steps.reduce((total, step) => total + step.slotCount, 0),
  };
}

function deepEqual(a: unknown, b: unknown): boolean {
  if (Object.is(a, b)) return true;
  if (typeof a !== "object" || typeof b !== "object" || a === null || b === null) return false;
  const aArray = Array.isArray(a);
  const bArray = Array.isArray(b);
  if (aArray !== bArray) return false;
  if (aArray && bArray) {
    if (a.length !== b.length) return false;
    return a.every((value, index) => deepEqual(value, b[index]));
  }
  const aObject = a as Record<string, unknown>;
  const bObject = b as Record<string, unknown>;
  const aKeys = Object.keys(aObject).sort();
  const bKeys = Object.keys(bObject).sort();
  if (aKeys.length !== bKeys.length) return false;
  return aKeys.every((key, index) => key === bKeys[index] && deepEqual(aObject[key], bObject[key]));
}

class ImpureError extends Error {}

const FS_READS = [
  "readFileSync", "readFile", "readdirSync", "readdir", "statSync", "stat",
  "lstatSync", "existsSync", "openSync", "createReadStream", "writeFileSync",
  "appendFileSync", "mkdirSync", "unlinkSync",
] as const;
const FSP_READS = ["readFile", "readdir", "stat", "open", "writeFile", "mkdir", "unlink"] as const;
const CHILD_READS = ["execSync", "spawnSync", "exec", "spawn"] as const;

/**
 * Prove the model is pure: evaluate it twice with identical inputs and
 * deep-equal the results, with the clock, the random source and the
 * process's own I/O traps armed. Any read of `Date.now`, `Math.random`,
 * `performance.now`, `node:fs` or `node:child_process` marks the model
 * impure even when the read does not change the output, because a value
 * that comes from outside the inputs is not a value the page can trust.
 * Synchronous file reads that return stable data are the one shape a
 * re-evaluation alone cannot see; the traps close that gap.
 */
export function purity(explanation: ExplanationSpec): string[] {
  const problems: string[] = [];
  const steps = explanation.story.steps;
  const variants = explanation.story.variants;
  if (steps.length === 0 || variants.length === 0) return problems;

  const moduleBuiltin = process.getBuiltinModule("node:module");
  const fsModule = process.getBuiltinModule("node:fs") as unknown as Record<string, unknown>;
  const fspModule = process.getBuiltinModule("node:fs/promises") as unknown as Record<string, unknown>;
  const childModule = process.getBuiltinModule("node:child_process") as unknown as Record<string, unknown>;

  const realNow = Date.now;
  const realRandom = Math.random;
  const realPerformanceNow = performance.now;
  const realDate = globalThis.Date;
  const processRecord = process as unknown as Record<string, unknown>;
  const realHrtime = processRecord["hrtime"];
  const envDescriptor = Object.getOwnPropertyDescriptor(process, "env");
  const saved: { target: Record<string, unknown>; name: string; value: unknown }[] = [];
  let touched: string | null = null;

  const trap = (target: Record<string, unknown>, name: string, label: string): void => {
    const value = target[name];
    if (typeof value !== "function") return;
    saved.push({ target, name, value });
    target[name] = () => {
      touched = touched ?? label;
      throw new ImpureError(label);
    };
  };

  for (const name of FS_READS) trap(fsModule, name, `fs.${name}`);
  for (const name of FSP_READS) trap(fspModule, name, `fs/promises.${name}`);
  for (const name of CHILD_READS) trap(childModule, name, `child_process.${name}`);
  Date.now = () => {
    touched = touched ?? "Date.now";
    return 1000;
  };
  Math.random = () => {
    touched = touched ?? "Math.random";
    return 0.25;
  };
  performance.now = () => {
    touched = touched ?? "performance.now";
    return 1;
  };
  globalThis.Date = new Proxy(realDate, {
    construct(target, args, newTarget) {
      if (args.length === 0) {
        touched = touched ?? "new Date";
        throw new ImpureError("new Date");
      }
      return Reflect.construct(target, args, newTarget);
    },
    apply() {
      // Date called as a function reads the clock whatever it is passed: the
      // function-call form ignores its arguments and answers the current time.
      touched = touched ?? "Date()";
      throw new ImpureError("Date()");
    },
  });
  const hrtimeTrap = ((): never => {
    touched = touched ?? "process.hrtime";
    throw new ImpureError("process.hrtime");
  }) as unknown as typeof process.hrtime;
  hrtimeTrap.bigint = (): never => {
    touched = touched ?? "process.hrtime";
    throw new ImpureError("process.hrtime");
  };
  processRecord["hrtime"] = hrtimeTrap;
  // The sync walks the CJS builtins and can read process.env; it must run
  // before the env getter is installed, or its own read would throw and
  // leave every trap in place for the rest of the process.
  try {
    moduleBuiltin.syncBuiltinESMExports();
  } catch {
    // Sync is best-effort; the traps are already installed on the objects.
  }
  if (envDescriptor !== undefined) {
    Object.defineProperty(process, "env", {
      configurable: true,
      get() {
        touched = touched ?? "process.env";
        throw new ImpureError("process.env");
      },
    });
  }

  const evaluate = (params: Params, variant: string, t: number): Sim =>
    explanation.simModel({ ...params }, variant, t);

  const note = (step: number, variant: string, text: string): void => {
    problems.push(`model: not pure at step ${step} variant ${variant}; ${text}`);
  };

  try {
    outer: for (const step of steps) {
      for (const variant of variants) {
        const params: Params = { ...variant.defaults, ...step.params };
        const t = step.at ?? 0;
        let first: Sim | null = null;
        try {
          first = evaluate(params, variant.name, t);
        } catch (error) {
          if (error instanceof ImpureError) {
            note(step.step, variant.name, `it calls ${touched ?? "I/O"}`);
          } else {
            problems.push(`model: threw at step ${step.step} variant ${variant.name}: ${messageOf(error)}`);
          }
          break outer;
        }
        if (touched !== null) {
          note(step.step, variant.name, `it reads ${touched}`);
          break outer;
        }
        Date.now = () => 2000;
        Math.random = () => 0.75;
        performance.now = () => 2;
        let second: Sim | null = null;
        try {
          second = evaluate(params, variant.name, t);
        } catch (error) {
          if (error instanceof ImpureError) {
            note(step.step, variant.name, `it calls ${touched ?? "I/O"}`);
          } else {
            problems.push(`model: threw at step ${step.step} variant ${variant.name}: ${messageOf(error)}`);
          }
          break outer;
        }
        if (touched !== null) {
          note(step.step, variant.name, `it reads ${touched}`);
          break outer;
        }
        if (first === null || second === null || !deepEqual(first, second)) {
          note(step.step, variant.name, "two evaluations with the same inputs differ");
          break outer;
        }
      }
    }
  } finally {
    globalThis.Date = realDate;
    Date.now = realNow;
    Math.random = realRandom;
    performance.now = realPerformanceNow;
    processRecord["hrtime"] = realHrtime;
    if (envDescriptor !== undefined) Object.defineProperty(process, "env", envDescriptor);
    for (const entry of saved) entry.target[entry.name] = entry.value;
    try {
      moduleBuiltin.syncBuiltinESMExports();
    } catch {
      // Restoration must not throw.
    }
  }

  return problems;
}
