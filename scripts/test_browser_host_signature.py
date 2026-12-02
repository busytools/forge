#!/usr/bin/env python3
"""Tests for browser_host_signature.sh, the read-back that keeps an ad-hoc
browser host from being installed beside a Developer ID one.

Run: python3 scripts/test_browser_host_signature.py

The script shells out to codesign for the bundle's team; the tests stand a
fake codesign in ``CODESIGN`` and feed it the output a real signed or ad-hoc
bundle produces, so neither a macOS host nor a Developer ID is needed.

**The fixtures mirror `codesign -dv --verbose=4` output measured on macOS
2026-12-02** - an ad-hoc bundle prints `Signature=adhoc` and
`TeamIdentifier=not set`, a Developer ID bundle prints the Authority chain
and `TeamIdentifier=<TEAM>`. This test runs on Linux too, so a change to that
output format would not be seen here; the stage's read-back against the real
bundle is the production guard, and this pins the shapes it relies on.
"""

import os
import subprocess
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("browser_host_signature.sh")
TEAM = "KALKD5L7NF"

DEVELOPER_ID = f"""\
Executable=/tmp/Forge Browser.app/Contents/MacOS/Forge Browser
Identifier=dev.vedhavyas.forge.browser-host
CodeDirectory v=20500 size=3609 flags=0x10000(runtime) hashes=106+3 location=embedded
Authority=Developer ID Application: Sphere Consulting Group LLC ({TEAM})
Authority=Developer ID Certification Authority
Authority=Apple Root CA
TeamIdentifier={TEAM}
"""

ADHOC = """\
Executable=/tmp/Forge Browser.app/Contents/MacOS/Forge Browser
Identifier=dev.vedhavyas.forge.browser-host
CodeDirectory v=20400 size=3609 flags=0x2(adhoc) hashes=106+3 location=embedded
Signature=adhoc
TeamIdentifier=not set
"""

NO_TEAM_LINE = """\
Executable=/tmp/Forge Browser.app/Contents/MacOS/Forge Browser
Identifier=dev.vedhavyas.forge.browser-host
Signature=adhoc
"""


class BrowserHostSignatureTests(unittest.TestCase):
    def setUp(self) -> None:
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.codesign = self.root / "codesign"
        self.bundle = self.root / "Forge Browser.app"
        self.bundle.mkdir()

    def write_codesign(self, output: str, exit_code: int = 0) -> None:
        # codesign prints -dv detail on stderr.
        self.codesign.write_text(
            "#!/bin/sh\n"
            f"cat <<'SIGNATURE' >&2\n{output}SIGNATURE\n"
            f"exit {exit_code}\n"
        )
        self.codesign.chmod(0o755)

    def run_check(self) -> "subprocess.CompletedProcess[str]":
        return subprocess.run(
            ["bash", str(SCRIPT), str(self.bundle)],
            capture_output=True,
            text=True,
            env={**os.environ, "CODESIGN": str(self.codesign)},
        )

    def test_a_developer_id_bundle_prints_its_team(self) -> None:
        self.write_codesign(DEVELOPER_ID)

        result = self.run_check()

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.strip(), TEAM)

    def test_an_ad_hoc_bundle_is_refused(self) -> None:
        self.write_codesign(ADHOC)

        result = self.run_check()

        self.assertNotEqual(result.returncode, 0, "an ad-hoc bundle passed")
        self.assertIn("[ERROR]", result.stderr)
        # The distinct phrase, not the word TeamIdentifier the missing-line
        # case also prints: the two branches must not collapse.
        self.assertIn("not set", result.stderr)
        self.assertIn("ad-hoc", result.stderr)

    def test_a_signature_with_no_team_line_is_refused(self) -> None:
        # A verbose read that stopped printing TeamIdentifier= is not an ad-hoc
        # signature; passing it would skip the guard entirely.
        self.write_codesign(NO_TEAM_LINE)

        result = self.run_check()

        self.assertNotEqual(result.returncode, 0, "a signature with no team line passed")
        self.assertIn("no TeamIdentifier line", result.stderr)

    def test_a_codesign_failure_is_refused(self) -> None:
        self.write_codesign("code object is not signed at all\n", exit_code=1)

        result = self.run_check()

        self.assertNotEqual(result.returncode, 0, "an unreadable signature passed")
        self.assertIn("[ERROR]", result.stderr)


if __name__ == "__main__":
    unittest.main()
