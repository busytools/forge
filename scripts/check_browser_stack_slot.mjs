#!/usr/bin/env node
// **A slot's driver must attach to exactly one page.** Playwright's browser
// session attaches to every target with `waitForDebuggerOnStart`, and under
// CEF a foreign popup target never answers
// `Runtime.runIfWaitingForDebugger`: the await inside
// CRPageSession._initialize never settles, so one popup muted the shared
// driver for every session and each retry opened another tab (row 0b2fdf19).
//
// This runs the patched guard AS IT SITS IN THE BUNDLE - sliced out between
// the markers the patch writes - against stub targets, and fails unless:
//   - the guard is inside the browser attach handler, before the
//     browserContextId assert and before any page object is made;
//   - a target that is not FORGE_BROWSER_TARGET is detached at once, through
//     its own child session, before anything else runs;
//   - the allowed target and an unset (or empty) variable fall through
//     untouched, which is upstream's behaviour.
//
// A bundle with no FORGE_SLOT_TARGET at all is the negative control: every
// stack vendored before this patch is one, and it must fail here rather than
// ship a driver that can wait on a foreign runtime.
//
// Usage: check_browser_stack_slot.mjs <stack dir>
//        check_browser_stack_slot.mjs --bundle <coreBundle.js>
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";

const args = process.argv.slice(2);
let bundle;
if (args[0] === "--bundle" && args[1]) {
  bundle = args[1];
} else if (args[0] && !args[0].startsWith("-")) {
  bundle = join(
    args[0],
    "playwright-mcp/node_modules/playwright-core/lib/coreBundle.js",
  );
} else {
  console.error(
    "usage: check_browser_stack_slot.mjs <stack dir> | --bundle <coreBundle.js>",
  );
  process.exit(2);
}
if (!existsSync(bundle)) {
  console.error(`[ERROR] no Playwright bundle at ${bundle}`);
  process.exit(1);
}

const source = readFileSync(bundle, "utf8");
const START = "// FORGE_SLOT_TARGET start";
const END = "// FORGE_SLOT_TARGET end";
const HANDLER = "_onAttachedToTarget({ targetInfo, sessionId, waitingForDebugger }) {";

function fail(why) {
  console.error(`[ERROR] ${why} (${bundle})`);
  process.exit(1);
}

const at = source.indexOf(START);
const to = source.indexOf(END, at < 0 ? 0 : at);
if (at < 0 || to < 0) {
  fail(
    "the bundle has no FORGE_SLOT_TARGET guard: a driver that attaches to " +
      "every target can wait on a foreign runtime and mute every session",
  );
}

const handlerAt = source.indexOf(HANDLER);
if (handlerAt < 0) {
  fail("the bundle has no browser attach handler this check knows");
}
// **The handler's end is the next sibling method when the bundle carries one**
// (a stack's real bundle does; a fixture cut at the assert may not), and the
// page-object line is checked only when the bundle carries it - the assert
// ordering already implies it, because page creation follows the assert.
const siblingAt = source.indexOf("_onDetachedFromTarget(payload) {", handlerAt);
const handlerEnd = siblingAt < 0 ? source.length : siblingAt;
if (at < handlerAt || at > handlerEnd) {
  fail("the slot-target guard is not inside the browser attach handler");
}
const assertAt = source.indexOf("assert(targetInfo.browserContextId", handlerAt);
if (assertAt < 0 || at > assertAt) {
  fail(
    "the slot-target guard runs after the attach's first assert; a foreign " +
      "target must be detached before it",
  );
}
const pageAt = source.indexOf("new CRPage(", handlerAt);
if (pageAt >= 0 && at > pageAt) {
  fail("the slot-target guard runs after a page object is made");
}

// **The browser target is never scoped**: the handler's own early return for
// it must stay in front of the guard.
const beforeGuard = source.slice(handlerAt, at);
if (!beforeGuard.includes('if (targetInfo.type === "browser")')) {
  fail("the guard sits before the attach handler's browser-target early return");
}

const guard = source.slice(at + START.length, to);
// **A sentinel after the guard catches a missing `return`**: a foreign target
// that is detached and then falls through would let upstream attach to it.
const make = new Function(
  "process",
  `return function(targetInfo, sessionId) {\n${guard}\n  return "fell-through";\n};`,
);

function run(envValue, targetInfo, sessionId = "S1") {
  const created = [];
  const detached = [];
  const handler = make({
    env: envValue === null ? {} : { FORGE_BROWSER_TARGET: envValue },
  });
  const self = {
    _session: {
      createChildSession(id) {
        created.push(id);
        return {
          detach() {
            detached.push(id);
            return Promise.resolve();
          },
        };
      },
    },
  };
  const reached = handler.call(self, targetInfo, sessionId);
  return { fellThrough: reached === "fell-through", created, detached };
}

// **A foreign target is detached at once, through its own session, and the
// handler returns**: the child is the event's session id, and the sentinel is
// never reached.
function mustDetachAtOnce(label, result, sessionId) {
  if (result.fellThrough) {
    fail(`${label} fell through after the guard instead of returning: ${JSON.stringify(result)}`);
  }
  if (
    result.created.length !== 1 ||
    result.created[0] !== sessionId ||
    result.detached.length !== 1 ||
    result.detached[0] !== sessionId
  ) {
    fail(`${label} was not detached at once through its own child session: ${JSON.stringify(result)}`);
  }
}

mustDetachAtOnce("a target that is not the driver's", run("ALLOWED", { targetId: "FOREIGN" }), "S1");
mustDetachAtOnce(
  "a foreign target under another session id",
  run("ALLOWED", { targetId: "FOREIGN" }, "S7"),
  "S7",
);

const allowed = run("T1", { targetId: "T1" });
if (!allowed.fellThrough || allowed.created.length !== 0 || allowed.detached.length !== 0) {
  // **The driver's own target falls through to upstream's attach**: a guard
  // that returns for it would leave the slot attached to nothing.
  fail(`the driver's own target must fall through to upstream untouched: ${JSON.stringify(allowed)}`);
}

for (const [label, value] of [
  ["an unset target", null],
  ["an empty target", ""],
]) {
  const result = run(value, { targetId: "FOREIGN" });
  // **Unset falls through to upstream's attach**, which the fixture does not
  // model: the sentinel is the proof the guard left it alone.
  if (!result.fellThrough || result.created.length !== 0 || result.detached.length !== 0) {
    fail(`${label} must leave upstream's attach alone: ${JSON.stringify(result)}`);
  }
}

console.log(`[OK] the slot-target guard detaches a foreign target before any page (${bundle})`);
