#!/usr/bin/env python3
"""Tests for stage-browser-host.sh's signing guard.

Run: python3 scripts/test_stage_browser_host.py

The contract install.md makes is that the stage refuses to ship an ad-hoc
host: with no Developer ID identity and no ``FORGE_BROWSER_ADHOC=1`` it exits
3 before a bundle is installed, and with an identity it signs and reads the
TeamIdentifier back. Every CI invocation of the script takes the ad-hoc
opt-in, so without this test a regression that dropped or inverted either
guard would ship an ad-hoc host with no signal.

The script is run unchanged on a Linux runner: ``uname``, ``security`` and
``codesign`` are stood in on PATH, so no macOS host, Developer ID or CEF
distribution is needed. The CEF "framework" and the host executable are empty
stand-ins for the layout checks.
"""

import os
import subprocess
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("stage-browser-host.sh")
IDENTITY = "Developer ID Application: Example Corp (TEAM123456)"
APPLE_IDENTITY = "Developer ID Application: Apple Corp (APPLE123456)"
MACHINE_IDENTITY = "Developer ID Application: Machine Corp (MACH123456)"
TEAM = "TEAM123456"


class StageBrowserHostTests(unittest.TestCase):
    def setUp(self) -> None:
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.tools = self.root / "tools"
        self.tools.mkdir()
        self.cef = self.root / "cef"
        framework = self.cef / "Chromium Embedded Framework.framework"
        (framework / "Libraries").mkdir(parents=True)
        (framework / "Libraries" / "libtest.dylib").write_text("dylib")
        self.binary = self.root / "forge-browser"
        self.binary.write_text("#!/bin/sh\nexit 0\n")
        self.binary.chmod(0o755)
        self.host_dir = self.root / "host"
        self.log = self.root / "codesign.log"

        self.write_tool("uname", "#!/bin/sh\necho Darwin\n")
        self.write_tool(
            "security",
            "#!/bin/sh\n"
            'printf "%s\\n" "$SECURITY_OUTPUT"\n'
            'exit "$SECURITY_EXIT"\n',
        )
        # codesign logs each invocation one argument per line, split on a
        # marker. A -dv read answers CODESIGN_TEAM, or CODESIGN_NESTED_TEAM
        # when the path matches CODESIGN_MISMATCH_TARGET.
        self.write_tool(
            "codesign",
            "#!/bin/sh\n"
            'printf "%s\\n" "---" >> "$CODESIGN_LOG"\n'
            'for arg in "$@"; do printf "%s\\n" "$arg" >> "$CODESIGN_LOG"; done\n'
            'case " $* " in\n'
            '  *" -dv "*)\n'
            "    mismatch=0\n"
            '    if [ -n "$CODESIGN_MISMATCH_TARGET" ]; then\n'
            '      case "$*" in\n'
            '        *"$CODESIGN_MISMATCH_TARGET"*) mismatch=1 ;;\n'
            "      esac\n"
            "    fi\n"
            '    if [ "$mismatch" = 1 ]; then\n'
            '      printf "TeamIdentifier=%s\\n" "$CODESIGN_NESTED_TEAM" >&2\n'
            "    else\n"
            '      printf "TeamIdentifier=%s\\n" "$CODESIGN_TEAM" >&2\n'
            "    fi ;;\n"
            "esac\n"
            "exit 0\n",
        )

    def write_tool(self, name: str, body: str) -> None:
        tool = self.tools / name
        tool.write_text(body)
        tool.chmod(0o755)

    def workspace_version(self) -> str:
        for line in (SCRIPT.parent.parent / "Cargo.toml").read_text().splitlines():
            if line.startswith("version = "):
                return line.split('"')[1]
        raise AssertionError("the workspace Cargo.toml carries no version")

    def run_stage(self, **env: str) -> "subprocess.CompletedProcess[str]":
        environ = {
            **os.environ,
            "PATH": f"{self.tools}{os.pathsep}{os.environ.get('PATH', '')}",
            "CEF_DIR": str(self.cef),
            "FORGE_BROWSER_BIN": str(self.binary),
            "FORGE_BROWSER_HOST_DIR": str(self.host_dir),
            "CODESIGN_LOG": str(self.log),
            "CODESIGN_TEAM": TEAM,
            "CODESIGN_NESTED_TEAM": TEAM,
            "CODESIGN_MISMATCH_TARGET": "",
            "SECURITY_OUTPUT": "",
            "SECURITY_EXIT": "1",
        }
        # The developer's own identity environment must not decide a test.
        for key in ("FORGE_SIGN_IDENTITY", "APPLE_SIGNING_IDENTITY", "FORGE_BROWSER_ADHOC"):
            environ.pop(key, None)
        environ.update(env)
        return subprocess.run(
            ["bash", str(SCRIPT)], capture_output=True, text=True, env=environ
        )

    def codesign_calls(self) -> "list[list[str]]":
        """Each codesign invocation's argv, split on the stub's marker."""
        if not self.log.exists():
            return []
        invocations = []
        current = []
        for line in self.log.read_text().splitlines():
            if line == "---":
                if current:
                    invocations.append(current)
                current = []
            else:
                current.append(line)
        if current:
            invocations.append(current)
        return invocations

    def sign_calls(self) -> "list[tuple[str, str, list[str]]]":
        """Each signing call as (target, identity, argv)."""
        calls = []
        for call in self.codesign_calls():
            if "--sign" in call:
                calls.append((call[-1], call[call.index("--sign") + 1], call))
        return calls

    def signed_with(self) -> "list[str]":
        """The identity each signing call passed to --sign."""
        return [identity for _, identity, _ in self.sign_calls()]

    def read_paths(self) -> "list[str]":
        """The bundle path each -dv read named."""
        return [call[-1] for call in self.codesign_calls() if "-dv" in call]

    def staged_bundle(self) -> Path:
        return (
            self.host_dir
            / self.workspace_version()
            / "Forge Browser.app"
        )

    def test_no_identity_and_no_opt_in_is_refused(self) -> None:
        result = self.run_stage()

        self.assertEqual(result.returncode, 3, result.stderr)
        self.assertIn("no Developer ID identity", result.stderr)
        self.assertFalse(self.host_dir.exists(), "an ad-hoc host was installed")

    def test_the_adhoc_opt_in_stages_without_an_identity(self) -> None:
        # The control for the refusal above: the same machine with the opt-in
        # stages, so the exit 3 comes from the identity guard and not from a
        # broken fixture.
        result = self.run_stage(FORGE_BROWSER_ADHOC="1")

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(self.staged_bundle().is_dir())
        self.assertTrue(self.signed_with(), "nothing was signed")
        self.assertEqual(set(self.signed_with()), {"-"}, "the opt-in did not sign ad-hoc")

    def test_a_named_identity_signs_and_the_read_back_passes(self) -> None:
        result = self.run_stage(FORGE_SIGN_IDENTITY=IDENTITY)

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(set(self.signed_with()), {IDENTITY})
        self.assertIn(f"TeamIdentifier {TEAM}", result.stdout)
        # The read-back visits the bundle and every nested object, not just
        # the outer bundle.
        self.assertEqual(
            [Path(path).name for path in self.read_paths()],
            [
                "Forge Browser.app",
                "Chromium Embedded Framework.framework",
                "Forge Browser Helper (GPU).app",
                "Forge Browser Helper (Renderer).app",
                "Forge Browser Helper (Plugin).app",
                "Forge Browser Helper (Alerts).app",
                "Forge Browser Helper.app",
            ],
        )

    def test_the_framework_and_every_helper_are_signed_before_the_bundle(self) -> None:
        # A dropped or reordered nested sign is invisible to an identity-only
        # assertion: the bundle alone satisfies it, the seal then covers
        # unsigned nested code, and the host dies at launch under library
        # validation.
        result = self.run_stage(FORGE_SIGN_IDENTITY=IDENTITY)

        self.assertEqual(result.returncode, 0, result.stderr)
        calls = self.sign_calls()
        self.assertEqual(
            [Path(target).name for target, _, _ in calls],
            [
                "libtest.dylib",
                "Chromium Embedded Framework.framework",
                "Forge Browser Helper (GPU).app",
                "Forge Browser Helper (Renderer).app",
                "Forge Browser Helper (Plugin).app",
                "Forge Browser Helper (Alerts).app",
                "Forge Browser Helper.app",
                "Forge Browser.app",
            ],
        )
        # The framework and its library take no entitlements; the helpers and
        # the bundle carry the JIT pair, and the bundle is signed last.
        for _, _, call in calls[:2]:
            self.assertNotIn("--entitlements", call)
        for _, _, call in calls[2:]:
            self.assertIn("--entitlements", call)
        self.assertTrue(calls[-1][0].endswith("/Forge Browser.app"))

    def test_forge_sign_identity_wins_over_apple_signing_identity(self) -> None:
        result = self.run_stage(
            FORGE_SIGN_IDENTITY=IDENTITY,
            APPLE_SIGNING_IDENTITY=APPLE_IDENTITY,
            SECURITY_EXIT="0",
            SECURITY_OUTPUT=f'  1) 0123456789ABCDEF "{MACHINE_IDENTITY}"',
        )

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(set(self.signed_with()), {IDENTITY})

    def test_apple_signing_identity_is_next(self) -> None:
        result = self.run_stage(
            APPLE_SIGNING_IDENTITY=APPLE_IDENTITY,
            SECURITY_EXIT="0",
            SECURITY_OUTPUT=f'  1) 0123456789ABCDEF "{MACHINE_IDENTITY}"',
        )

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(set(self.signed_with()), {APPLE_IDENTITY})

    def test_the_machines_first_developer_id_is_the_last_resort(self) -> None:
        result = self.run_stage(
            SECURITY_EXIT="0",
            SECURITY_OUTPUT=(
                '  1) 0123456789ABCDEF "Apple Development: Someone (APPLE12345)"\n'
                f'  2) 0123456789ABCDEF "{MACHINE_IDENTITY}"'
            ),
        )

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(set(self.signed_with()), {MACHINE_IDENTITY})

    def test_every_nested_object_on_another_team_is_refused(self) -> None:
        # The outer bundle's own read-back cannot see this: a nested object
        # signed by something else passes the seal but library validation
        # refuses it. The whole population is checked, not one fixture, so a
        # dropped object or a typo in a suffix cannot stay green.
        for fragment in (
            "Chromium Embedded Framework.framework",
            "Forge Browser Helper (GPU).app",
            "Forge Browser Helper (Renderer).app",
            "Forge Browser Helper (Plugin).app",
            "Forge Browser Helper (Alerts).app",
            "Forge Browser Helper.app",
        ):
            with self.subTest(object=fragment):
                self.log.unlink(missing_ok=True)
                result = self.run_stage(
                    FORGE_SIGN_IDENTITY=IDENTITY,
                    CODESIGN_MISMATCH_TARGET=fragment,
                    CODESIGN_NESTED_TEAM="OTHER123456",
                )

                self.assertEqual(result.returncode, 3, f"{fragment}: {result.stderr}")
                self.assertIn("expected " + TEAM, result.stderr)
                self.assertFalse(
                    self.staged_bundle().is_dir(), f"{fragment}: a mismatched host was installed"
                )

    def test_a_nested_object_with_an_empty_team_is_refused(self) -> None:
        # The outer bundle and the framework read back a team; one helper
        # reads back an empty TeamIdentifier. This has to fail through the
        # nested branch's own wording, which no other case reaches: the
        # ad-hoc case fails on the outer bundle first, and a team mismatch
        # has its own message.
        result = self.run_stage(
            FORGE_SIGN_IDENTITY=IDENTITY,
            CODESIGN_MISMATCH_TARGET="Forge Browser Helper (GPU).app",
            CODESIGN_NESTED_TEAM="",
        )

        self.assertEqual(result.returncode, 3, result.stderr)
        self.assertIn(
            "Forge Browser Helper (GPU).app did not read back a TeamIdentifier",
            result.stderr,
        )
        self.assertFalse(
            self.staged_bundle().is_dir(), "a host with an unreadable helper was installed"
        )

    def test_the_adhoc_opt_in_beats_a_present_identity(self) -> None:
        # The dev-stack stages a scratch look with the opt-in on a machine
        # that holds an identity; the opt-in has to win, or the look pays a
        # timestamp round-trip and can fail on a locked keychain.
        result = self.run_stage(
            FORGE_BROWSER_ADHOC="1",
            FORGE_SIGN_IDENTITY=IDENTITY,
            SECURITY_EXIT="0",
            SECURITY_OUTPUT=f'  1) 0123456789ABCDEF "{MACHINE_IDENTITY}"',
        )

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(set(self.signed_with()), {"-"})
        for _, _, call in self.sign_calls():
            self.assertNotIn("--options", call, "the opt-in still used the hardened runtime")

    def test_a_still_adhoc_signature_fails_the_read_back(self) -> None:
        # The read-back is the second guard: signing reported success, but the
        # bundle still carries no team, so the install must stop.
        result = self.run_stage(FORGE_SIGN_IDENTITY=IDENTITY, CODESIGN_TEAM="not set")

        self.assertEqual(result.returncode, 3, result.stderr)
        self.assertIn("did not read back a TeamIdentifier", result.stderr)
        self.assertFalse(self.staged_bundle().is_dir(), "an ad-hoc host was installed")


if __name__ == "__main__":
    unittest.main()
