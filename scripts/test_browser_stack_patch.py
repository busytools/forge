#!/usr/bin/env python3
"""Tests for the vendored Playwright patches. Run:
python3 scripts/test_browser_stack_patch.py

Playwright intercepts a page's file chooser for every tab, so CEF's own
dialog never fires while the driver is attached. The patch makes the driver
surface each chooser on the socket forge binds; the host then asks the
controlling person or answers with the agent's own paths, both through the
MCP tool that owns the captured chooser.

Its tab listing is also patched twice: the target id a call selects by is
cached per page so a listing never asks a renderer anything, and the select
arm takes that target instead of a position.

Every needle is exact for the pinned @playwright/mcp bundle: a version bump
must fail the patch at install time, not ship a driver that never surfaces a
chooser or holds every call behind one paused page. Stdlib only, like the
other script tests.
"""

import re
import subprocess
import tempfile
import unittest
from pathlib import Path

PATCHER = Path(__file__).resolve().parent / "patch_browser_stack.mjs"
TABS_CHECKER = Path(__file__).resolve().parent / "check_browser_stack_tabs.mjs"
SLOT_CHECKER = Path(__file__).resolve().parent / "check_browser_stack_slot.mjs"
FIXTURE = Path(__file__).resolve().parent / "playwright-mcp-0.0.83-filechooser.txt"
TABS_FIXTURE = Path(__file__).resolve().parent / "playwright-mcp-0.0.83-tabids.txt"
TABLIST_FIXTURE = Path(__file__).resolve().parent / "playwright-mcp-0.0.83-tablist.txt"
TABSELECT_FIXTURE = Path(__file__).resolve().parent / "playwright-mcp-0.0.83-tabselect.txt"
TABSCHEMA_FIXTURE = Path(__file__).resolve().parent / "playwright-mcp-0.0.83-tabschema.txt"
DIALOG_FIXTURE = Path(__file__).resolve().parent / "playwright-mcp-0.0.83-dialoganswer.txt"
SLOT_FIXTURE = Path(__file__).resolve().parent / "playwright-mcp-0.0.83-slottarget.txt"
VENDOR = Path(__file__).resolve().parent / "vendor_browser_stack.sh"
MARKER = "FORGE_FILE_CHOOSER_SOCKET"
TABS_MARKER = "FORGE_TAB_IDS_PATCH 3"
TABLIST_MARKER = "FORGE_TAB_LIST_READS 1"
TABSELECT_MARKER = "FORGE_SELECT_TARGET 2"
TABSCHEMA_MARKER = "FORGE_SELECT_TARGET_SCHEMA 1"
DIALOG_MARKER = "FORGE_DIALOG_ANSWER 1"
SLOT_MARKER = "FORGE_SLOT_TARGET 1"


def run_patcher(*args: str) -> "subprocess.CompletedProcess[str]":
    return subprocess.run(["node", str(PATCHER), *args], capture_output=True, text=True)


def printed(flag: str) -> str:
    result = run_patcher(flag)
    if result.returncode != 0:
        raise AssertionError(result.stderr)
    return result.stdout.rstrip("\n")


def needle() -> str:
    return printed("--print-needle")


def tabs_needle() -> str:
    return printed("--print-tabs-needle")


def tablist_needle() -> str:
    return printed("--print-tablist-needle")


def tabselect_needle() -> str:
    return printed("--print-tabselect-needle")


def tabschema_needle() -> str:
    return printed("--print-tabschema-needle")


def dialog_needle() -> str:
    return printed("--print-dialog-needle")


def slot_needle() -> str:
    return printed("--print-slottarget-needle")


def pinned_bundle() -> str:
    """A bundle carrying every excerpt the patch expects, in one file."""
    return (
        f"// before\n{needle()}\n{tabs_needle()}\n{tablist_needle()}\n"
        f"{tabselect_needle()}\n{tabschema_needle()}\n{dialog_needle()}\n"
        f"{slot_needle()}\n// after\n"
    )


class BrowserStackPatchTest(unittest.TestCase):
    def setUp(self) -> None:
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)

    def bundle(self, body: str) -> Path:
        path = self.root / "coreBundle.js"
        path.write_text(body)
        return path

    def test_the_needles_are_the_pinned_versions_excerpts(self) -> None:
        pin = re.search(r'^PLAYWRIGHT_MCP_VERSION="([^"]+)"', VENDOR.read_text(), re.MULTILINE)
        self.assertIsNotNone(pin, "the vendor script names its pin")
        self.assertEqual(pin.group(1), "0.0.83", "the fixtures below are that version's excerpts")
        fixture = FIXTURE.read_text().rstrip("\n")
        self.assertIn('"filechooser"', fixture)
        self.assertEqual(
            needle(),
            fixture,
            "the patcher's needle is the checked-in 0.0.83 listener, not a freehand string",
        )
        tabs_fixture = TABS_FIXTURE.read_text().rstrip("\n")
        self.assertIn("headerSnapshot", tabs_fixture)
        self.assertIn('join("\\n")', tabs_fixture, "the bundle's own escape, not a line break")
        self.assertEqual(
            tabs_needle(),
            tabs_fixture,
            "the patcher's tab needle is the checked-in 0.0.83 listing, not a freehand string",
        )
        tablist_fixture = TABLIST_FIXTURE.read_text().rstrip("\n")
        self.assertIn("ensureTab", tablist_fixture)
        self.assertEqual(
            tablist_needle(),
            tablist_fixture,
            "the patcher's list-arm needle is the checked-in 0.0.83 excerpt",
        )
        tabselect_fixture = TABSELECT_FIXTURE.read_text().rstrip("\n")
        self.assertIn("selectTab", tabselect_fixture)
        self.assertEqual(
            tabselect_needle(),
            tabselect_fixture,
            "the patcher's select-arm needle is the checked-in 0.0.83 excerpt",
        )
        tabschema_fixture = TABSCHEMA_FIXTURE.read_text().rstrip("\n")
        self.assertIn("z25.number()", tabschema_fixture)
        self.assertEqual(
            tabschema_needle(),
            tabschema_fixture,
            "the patcher's schema needle is the checked-in 0.0.83 excerpt",
        )
        dialog_fixture = DIALOG_FIXTURE.read_text().rstrip("\n")
        self.assertIn("dialogState.dialog.accept", dialog_fixture)
        self.assertEqual(
            dialog_needle(),
            dialog_fixture,
            "the patcher's dialog needle is the checked-in 0.0.83 excerpt",
        )
        slot_fixture = SLOT_FIXTURE.read_text().rstrip("\n")
        self.assertIn("_onAttachedToTarget({ targetInfo, sessionId, waitingForDebugger })", slot_fixture)
        self.assertIn('assert(targetInfo.browserContextId', slot_fixture)
        self.assertEqual(
            slot_needle(),
            slot_fixture,
            "the patcher's slot-target needle is the checked-in 0.0.83 attach handler",
        )

    def test_the_pinned_listener_is_patched_once_and_carries_the_socket(self) -> None:
        bundle = self.bundle(pinned_bundle())

        first = run_patcher("--bundle", str(bundle))
        self.assertEqual(first.returncode, 0, first.stderr)
        patched = bundle.read_text()
        self.assertIn(MARKER, patched)
        self.assertIn("FORGE_FILE_CHOOSER_PATCH 2", patched)
        self.assertIn('this.setModalState({', patched)
        self.assertIn('fileChooser: chooser,', patched)
        self.assertIn('chooser.isMultiple()', patched)
        self.assertEqual(
            patched.count('forgeNet.createConnection'),
            2,
            "one socket write in the chooser patch, one in the dialog answer",
        )

        second = run_patcher("--bundle", str(bundle))
        self.assertEqual(second.returncode, 0, second.stderr)
        self.assertIn("already applied", second.stdout)
        self.assertEqual(bundle.read_text(), patched, "a second run rewrites nothing")

    def test_a_version_1_patch_is_updated_in_place(self) -> None:
        old = run_patcher("--print-old").stdout.rstrip("\n")
        self.assertIn("FORGE_FILE_CHOOSER_SOCKET", old)
        self.assertNotIn("FORGE_FILE_CHOOSER_PATCH 2", old)
        bundle = self.bundle(f"// before\n{old}\n{pinned_bundle()}\n// after\n")

        updated = run_patcher("--bundle", str(bundle))
        self.assertEqual(updated.returncode, 0, updated.stderr)
        self.assertIn("updated", updated.stdout)
        patched = bundle.read_text()
        self.assertIn("FORGE_FILE_CHOOSER_PATCH 2", patched)
        self.assertIn("chooser.isMultiple(), current:", patched)

        again = run_patcher("--bundle", str(bundle))
        self.assertIn("already applied", again.stdout)

    def test_a_bundle_without_the_pinned_listener_fails_loudly(self) -> None:
        bundle = self.bundle("// a Playwright bundle this patch does not know\n")

        result = run_patcher("--bundle", str(bundle))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("does not carry the file chooser listener", result.stderr)
        self.assertEqual(bundle.read_text(), "// a Playwright bundle this patch does not know\n")

    def test_the_pinned_tab_listing_is_patched_once_and_reads_no_renderer(self) -> None:
        bundle = self.bundle(pinned_bundle())

        first = run_patcher("--bundle", str(bundle))
        self.assertEqual(first.returncode, 0, first.stderr)
        patched = bundle.read_text()
        self.assertEqual(patched.count(TABS_MARKER), 1, "the tab patch marker appears once")
        self.assertEqual(patched.count("FORGE-TABS "), 1, "the export line appears once")
        self.assertEqual(
            patched.count("Target.getTargetInfo"),
            2,
            "one bounded read in the listing's cache fill, one in the select heal",
        )
        self.assertIn("forgeTab.forgeTarget = forgeTarget", patched, "the id is cached on the tab")
        self.assertIn("forgeTargetAt", patched, "a failed read is retried after a window")
        self.assertNotIn("_guid", patched, "the driver no longer exports a page guid")
        self.assertNotIn("headerSnapshot", patched, "a listing reads no title from the page")

        second = run_patcher("--bundle", str(bundle))
        self.assertEqual(second.returncode, 0, second.stderr)
        self.assertIn("already applied", second.stdout)
        self.assertEqual(bundle.read_text(), patched, "a second run rewrites nothing")

    def test_a_version_2_tab_listing_is_updated_in_place(self) -> None:
        # The version-2 block, as an older stack carries it.
        version_2 = (
            "        const forgeOpenTabs = context.tabs();\n"
            "        const tabHeaders = await Promise.all(forgeOpenTabs.map((tab2) => tab2.headerSnapshot()));\n"
            "        const result2 = renderTabsMarkdown(tabHeaders);\n"
            "        // FORGE_TAB_IDS_PATCH 2: the guid names the tab, the target id is\n"
            "        // where CDP drives it right now.\n"
            "        const forgeRows = [];\n"
            "        for (let i = 0; i < forgeOpenTabs.length; i++) {\n"
            "          const forgeTab = forgeOpenTabs[i];\n"
            '          let forgeTarget = "";\n'
            "          try {\n"
            "            const forgeSession = await forgeTab.page.context().newCDPSession(forgeTab.page);\n"
            '            const forgeInfo = await forgeSession.send("Target.getTargetInfo");\n'
            '            forgeTarget = (forgeInfo && forgeInfo.targetInfo && forgeInfo.targetInfo.targetId) || "";\n'
            "            await forgeSession.detach().catch(() => {});\n"
            "          } catch (forgeWhy) {\n"
            '            forgeTarget = "";\n'
            "          }\n"
            "          forgeRows.push({\n"
            "            i,\n"
            '            id: forgeTab.page._guid || "",\n'
            "            target: forgeTarget,\n"
            "            title: tabHeaders[i].title,\n"
            "            url: tabHeaders[i].url,\n"
            "            current: tabHeaders[i].current\n"
            "          });\n"
            "        }\n"
            '        response2.addTextResult("FORGE-TABS " + JSON.stringify(forgeRows) + "\\n" + result2.join("\\n"));'
        )
        bundle = self.bundle(
            f"// before\n{needle()}\n{version_2}\n{tablist_needle()}\n"
            f"{tabselect_needle()}\n{tabschema_needle()}\n{dialog_needle()}\n"
            f"{slot_needle()}\n// after\n"
        )

        updated = run_patcher("--bundle", str(bundle))
        self.assertEqual(updated.returncode, 0, updated.stderr)
        self.assertIn("updated", updated.stdout)
        self.assertIn("FORGE_TAB_IDS_PATCH 3", bundle.read_text())

        again = run_patcher("--bundle", str(bundle))
        self.assertIn("already applied", again.stdout)

    def test_the_select_arm_takes_a_target(self) -> None:
        bundle = self.bundle(pinned_bundle())

        first = run_patcher("--bundle", str(bundle))
        self.assertEqual(first.returncode, 0, first.stderr)
        patched = bundle.read_text()
        self.assertIn(TABSELECT_MARKER, patched)
        self.assertIn("params2.target !== void 0", patched)
        self.assertIn("findIndex((tab2) => tab2.forgeTarget === params2.target)", patched)
        self.assertIn(TABSCHEMA_MARKER, patched)
        self.assertIn(
            'target: z25.string().optional().describe("CDP target id of the tab to select.")',
            patched,
        )

        second = run_patcher("--bundle", str(bundle))
        self.assertIn("already applied", second.stdout)
        self.assertEqual(bundle.read_text(), patched, "a second run rewrites nothing")

    def test_a_version_1_select_arm_is_updated_in_place(self) -> None:
        # The version-1 select arm, as a stack vendored before the heal carries
        # it: it selects by target but never reads a failed target again.
        version_1 = (
            '          case "select": {\n'
            "            // FORGE_SELECT_TARGET 1: a target names the page, not a position.\n"
            "            if (params2.target !== void 0) {\n"
            "              const forgeAt = context.tabs().findIndex((tab2) => tab2.forgeTarget === params2.target);\n"
            "              if (forgeAt < 0)\n"
            "                throw new Error(`Tab ${params2.target} is not one the driver can name`);\n"
            "              await context.selectTab(forgeAt);\n"
            "              break;\n"
            "            }\n"
            "            if (params2.index === void 0)\n"
            '              throw new Error("Tab index is required");\n'
            "            await context.selectTab(params2.index);\n"
            "            break;\n"
            "          }"
        )
        bundle = self.bundle(
            f"// before\n{needle()}\n{tabs_needle()}\n{tablist_needle()}\n"
            f"{version_1}\n{tabschema_needle()}\n{dialog_needle()}\n"
            f"{slot_needle()}\n// after\n"
        )

        updated = run_patcher("--bundle", str(bundle))
        self.assertEqual(updated.returncode, 0, updated.stderr)
        self.assertIn("updated", updated.stdout)
        patched = bundle.read_text()
        self.assertIn("FORGE_SELECT_TARGET 2", patched)
        self.assertIn("let forgeAt", patched, "the heal re-assigns the lookup")
        self.assertIn("read again here", patched)

    def test_the_tabs_checker_fails_a_listing_that_reads_a_renderer(self) -> None:
        # **The checker needs a negative control in the repo**: CI only runs it
        # against the already-patched bundle, where it is green by
        # construction. A stub bundle whose listing awaits every tab's CDP
        # attach is the shape version 2 shipped.
        stub = (
            "const tools = { browserTools: [{ schema: { name: \"browser_tabs\" },"
            " handle: async (context, params, response) => {\n"
            "  for (const tab of context.tabs()) {\n"
            "    const session = await tab.page.context().newCDPSession(tab.page);\n"
            "    await session.send(\"Target.getTargetInfo\");\n"
            "  }\n"
            "  response.addTextResult(\"FORGE-TABS []\\n\");\n"
            "} }] };\n"
            "module.exports = { tools };\n"
        )
        bundle = self.bundle(stub)

        result = subprocess.run(
            ["node", str(TABS_CHECKER), "--bundle", str(bundle)],
            capture_output=True,
            text=True,
        )

        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn("did not answer within", result.stderr)
        self.assertIn("paused page held it", result.stderr)

    def test_the_dialog_tool_answers_through_forge(self) -> None:
        bundle = self.bundle(pinned_bundle())

        first = run_patcher("--bundle", str(bundle))
        self.assertEqual(first.returncode, 0, first.stderr)
        patched = bundle.read_text()
        self.assertIn(DIALOG_MARKER, patched)
        self.assertIn("process.env.FORGE_DIALOG_SOCKET", patched)
        self.assertIn("if (forgeAnswered) return;", patched, "a forge answer skips the CDP call")
        # The CDP fallback stays for a socket that cannot be reached.
        self.assertIn("dialogState.dialog.accept(params2.promptText)", patched)

        second = run_patcher("--bundle", str(bundle))
        self.assertIn("already applied", second.stdout)
        self.assertEqual(bundle.read_text(), patched, "a second run rewrites nothing")

    def test_the_pinned_list_arm_lists_without_creating_a_page(self) -> None:
        bundle = self.bundle(pinned_bundle())

        first = run_patcher("--bundle", str(bundle))
        self.assertEqual(first.returncode, 0, first.stderr)
        patched = bundle.read_text()
        self.assertEqual(patched.count(TABLIST_MARKER), 1, "the list patch marker appears once")
        self.assertNotIn(
            "await context.ensureTab();",
            patched,
            "a listing creates no page; ensureTab makes one when the driver has none",
        )
        self.assertEqual(
            patched.count("await context.ensureBrowserContext();"),
            1,
            "the listing still builds the driver's context, which is what arms the chooser",
        )

        second = run_patcher("--bundle", str(bundle))
        self.assertEqual(second.returncode, 0, second.stderr)
        self.assertIn("already applied", second.stdout)
        self.assertEqual(bundle.read_text(), patched, "a second run rewrites nothing")

    def test_a_bundle_without_the_pinned_list_arm_fails_loudly(self) -> None:
        body = (
            f"// before\n{needle()}\n{tabs_needle()}\n{tabselect_needle()}\n"
            f"{tabschema_needle()}\n{dialog_needle()}\n// after\n"
        )
        bundle = self.bundle(body)

        result = run_patcher("--bundle", str(bundle))

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("does not carry the tab list arm", result.stderr)
        self.assertNotIn(
            "[OK]",
            result.stdout,
            "a patch the file never got is not reported as applied",
        )
        self.assertEqual(bundle.read_text(), body, "nothing is written when a needle is missing")

    def test_a_bundle_without_the_pinned_select_arm_fails_loudly(self) -> None:
        body = (
            f"// before\n{needle()}\n{tabs_needle()}\n{tablist_needle()}\n"
            f"{dialog_needle()}\n// after\n"
        )
        bundle = self.bundle(body)

        result = run_patcher("--bundle", str(bundle))

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("does not carry the select arm", result.stderr)
        self.assertEqual(bundle.read_text(), body, "nothing is written when a needle is missing")

    def test_a_bundle_without_the_pinned_tab_listing_fails_loudly(self) -> None:
        body = f"// before\n{needle()}\n// after\n"
        bundle = self.bundle(body)

        result = run_patcher("--bundle", str(bundle))

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("does not carry the tab listing", result.stderr)
        self.assertEqual(bundle.read_text(), body, "nothing is written when a needle is missing")

    def test_the_attach_handler_is_scoped_to_the_slots_target(self) -> None:
        bundle = self.bundle(pinned_bundle())

        first = run_patcher("--bundle", str(bundle))
        self.assertEqual(first.returncode, 0, first.stderr)
        patched = bundle.read_text()
        self.assertEqual(patched.count(SLOT_MARKER), 1, "the slot-target marker appears once")
        self.assertIn("process.env.FORGE_BROWSER_TARGET", patched)
        self.assertIn("forgeForeign.detach().catch(() => {});", patched)
        # **The detach is before the browserContextId assert**: a foreign
        # target that lacks one must be detached, not tripped over.
        guard = patched.index("FORGE_SLOT_TARGET start")
        tripped = patched.index("assert(targetInfo.browserContextId")
        self.assertLess(guard, tripped, "the scope guard runs before the assert")

        second = run_patcher("--bundle", str(bundle))
        self.assertEqual(second.returncode, 0, second.stderr)
        self.assertIn("already applied", second.stdout)
        self.assertEqual(bundle.read_text(), patched, "a second run rewrites nothing")

    def test_a_bundle_without_the_attach_handler_fails_loudly(self) -> None:
        body = (
            f"// before\n{needle()}\n{tabs_needle()}\n{tablist_needle()}\n"
            f"{tabselect_needle()}\n{tabschema_needle()}\n{dialog_needle()}\n// after\n"
        )
        bundle = self.bundle(body)

        result = run_patcher("--bundle", str(bundle))

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("does not carry the attach handler", result.stderr)
        self.assertEqual(bundle.read_text(), body, "nothing is written when a needle is missing")

    def test_the_slot_checker_detaches_a_foreign_target_and_keeps_the_allowed_one(self) -> None:
        bundle = self.bundle(pinned_bundle())
        applied = run_patcher("--bundle", str(bundle))
        self.assertEqual(applied.returncode, 0, applied.stderr)

        result = subprocess.run(
            ["node", str(SLOT_CHECKER), "--bundle", str(bundle)],
            capture_output=True,
            text=True,
        )

        self.assertEqual(result.returncode, 0, result.stderr)

    def test_the_manifest_patch_count_is_the_patchers_own(self) -> None:
        # **The vendor manifest records what the patcher says it applies**,
        # not a number kept in step by hand: the count equals the markers a
        # fully patched pinned bundle carries.
        count = int(printed("--print-patch-count"))
        bundle = self.bundle(pinned_bundle())
        applied = run_patcher("--bundle", str(bundle))
        self.assertEqual(applied.returncode, 0, applied.stderr)
        patched = bundle.read_text()
        markers = [
            MARKER,
            TABS_MARKER,
            TABLIST_MARKER,
            TABSELECT_MARKER,
            TABSCHEMA_MARKER,
            DIALOG_MARKER,
            SLOT_MARKER,
        ]
        self.assertEqual(
            count,
            sum(1 for marker in markers if marker in patched),
            "the manifest's count is the patches actually applied",
        )

    def test_the_slot_checker_fails_an_unscoped_attach_handler(self) -> None:
        # **The negative control**: a bundle carrying the pinned handler with
        # no scope guard is what every stack before this patch is, and the
        # checker must fail it rather than pass a driver that still waits on
        # a foreign target (row 0b2fdf19).
        bundle = self.bundle(f"// before\n{slot_needle()}\n// after\n")

        result = subprocess.run(
            ["node", str(SLOT_CHECKER), "--bundle", str(bundle)],
            capture_output=True,
            text=True,
        )

        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn("no FORGE_SLOT_TARGET", result.stderr)

    def slot_bundle(self, guard: str, early_return: bool = True) -> Path:
        """A bundle carrying one hand-written guard where the patch's sits."""
        browser = (
            '        if (targetInfo.type === "browser")\n          return;\n'
            if early_return
            else ""
        )
        return self.bundle(
            "// before\n"
            "      _onAttachedToTarget({ targetInfo, sessionId, waitingForDebugger }) {\n"
            f"{browser}"
            "        // FORGE_SLOT_TARGET start\n"
            f"{guard}"
            "        // FORGE_SLOT_TARGET end\n"
            "        const session2 = this._session.createChildSession(sessionId);\n"
            '        assert(targetInfo.browserContextId, "targetInfo");\n'
            "      }\n"
            "      _onDetachedFromTarget(payload) {\n"
            "      }\n"
            "// after\n"
        )

    def test_the_slot_checker_fails_a_guard_that_does_not_return(self) -> None:
        # **A guard that detaches and falls through is the mute wearing the
        # patch**: upstream would attach to the foreign target next.
        guard = (
            "        const forgeScoped = process.env.FORGE_BROWSER_TARGET;\n"
            '        if (forgeScoped !== void 0 && forgeScoped !== "" && '
            "targetInfo.targetId !== forgeScoped) {\n"
            "          const forgeForeign = this._session.createChildSession(sessionId);\n"
            "          forgeForeign.detach().catch(() => {});\n"
            "        }\n"
        )
        result = subprocess.run(
            ["node", str(SLOT_CHECKER), "--bundle", str(self.slot_bundle(guard))],
            capture_output=True,
            text=True,
        )

        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn("fell through", result.stderr)

    def test_the_slot_checker_fails_a_guard_that_detaches_the_wrong_session(self) -> None:
        # **The detach must be the event's own child session**, not the
        # target id: a guard that closes over the wrong name leaves the real
        # session attached.
        guard = (
            "        const forgeScoped = process.env.FORGE_BROWSER_TARGET;\n"
            '        if (forgeScoped !== void 0 && forgeScoped !== "" && '
            "targetInfo.targetId !== forgeScoped) {\n"
            "          const forgeForeign = "
            "this._session.createChildSession(targetInfo.targetId);\n"
            "          forgeForeign.detach().catch(() => {});\n"
            "          return;\n"
            "        }\n"
        )
        result = subprocess.run(
            ["node", str(SLOT_CHECKER), "--bundle", str(self.slot_bundle(guard))],
            capture_output=True,
            text=True,
        )

        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn("own child session", result.stderr)

    def test_the_slot_checker_fails_a_guard_that_holds_the_allowed_target(self) -> None:
        # **The allowed target must fall through to upstream's attach**: a
        # guard that returns for it leaves the slot attached to nothing.
        guard = (
            "        const forgeScoped = process.env.FORGE_BROWSER_TARGET;\n"
            '        if (forgeScoped !== void 0 && forgeScoped !== "" && '
            "targetInfo.targetId !== forgeScoped) {\n"
            "          const forgeForeign = this._session.createChildSession(sessionId);\n"
            "          forgeForeign.detach().catch(() => {});\n"
            "          return;\n"
            "        }\n"
            '        if (forgeScoped !== void 0 && forgeScoped !== "") return;\n'
        )
        result = subprocess.run(
            ["node", str(SLOT_CHECKER), "--bundle", str(self.slot_bundle(guard))],
            capture_output=True,
            text=True,
        )

        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn("fall through", result.stderr)

    def test_the_slot_checker_fails_a_guard_without_the_browser_early_return(self) -> None:
        guard = (
            "        const forgeScoped = process.env.FORGE_BROWSER_TARGET;\n"
            '        if (forgeScoped !== void 0 && forgeScoped !== "" && '
            "targetInfo.targetId !== forgeScoped) {\n"
            "          const forgeForeign = this._session.createChildSession(sessionId);\n"
            "          forgeForeign.detach().catch(() => {});\n"
            "          return;\n"
            "        }\n"
        )
        result = subprocess.run(
            [
                "node",
                str(SLOT_CHECKER),
                "--bundle",
                str(self.slot_bundle(guard, early_return=False)),
            ],
            capture_output=True,
            text=True,
        )

        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn("browser-target early return", result.stderr)


if __name__ == "__main__":
    unittest.main()
