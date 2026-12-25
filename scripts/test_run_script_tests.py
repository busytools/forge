#!/usr/bin/env python3
"""Tests for scripts/run_script_tests.sh and scripts/run_client_test.sh.

Run: python3 scripts/test_run_script_tests.py

Every fixture is a temp git repo with copies of the scripts under test in its
own scripts/ dir, invoked with cwd inside the fixture so the runner resolves
its repo from $0. Fake suites log to a sentinel file under $FAKE_LOG and a
stub npm logs every call and answers --version with 10.0.0, so a cached hit
can be proved by the log not growing.
"""

import os
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
CHECK_CACHE = HERE / "check_cache.sh"
RUN_SCRIPT_TESTS = HERE / "run_script_tests.sh"
RUN_CLIENT_TEST = HERE / "run_client_test.sh"

CLEARED_ENV = (
    "CARGO_TARGET_DIR",
    "FORGE_CHECK_CACHE",
    "FORGE_CHECK_CACHE_WS",
    "FORGE_CHECK_CACHE_MAX_GB",
    "CI",
    "GITHUB_ACTIONS",
    "FORGE_NO_CHECK_CACHE",
    "RUSTFLAGS",
    "FORGE_SCRIPT_TEST_JOBS",
    "FAKE_LOG",
    "PCS_STUB_FAIL",
    "PCS_STUB_VITE",
    "PCS_NPM_VERSION",
    "PCS_BAD_RC_MODE",
)


def scratch_dir(prefix: str) -> tempfile.TemporaryDirectory[str]:
    base = "/private/tmp" if sys.platform == "darwin" else "/tmp"
    if not os.path.isdir(base):
        base = None
    return tempfile.TemporaryDirectory(prefix=prefix, dir=base)


def git_init_commit(root: Path) -> None:
    subprocess.run(
        ["git", "init", "-q", str(root)], check=True, capture_output=True, text=True
    )
    for args in (
        ("add", "-A"),
        (
            "-c",
            "user.name=forge-test",
            "-c",
            "user.email=forge-test@example.com",
            "commit",
            "-q",
            "-m",
            "fixture",
        ),
    ):
        result = subprocess.run(
            ["git", "-C", str(root), *args], capture_output=True, text=True
        )
        if result.returncode != 0:
            raise AssertionError(result.stdout + result.stderr)


class RunScriptTestsTest(unittest.TestCase):
    def setUp(self) -> None:
        self._scratch = scratch_dir("rst-")
        self.addCleanup(self._scratch.cleanup)
        self.scratch = Path(self._scratch.name)
        self.root = self.scratch / "repo"
        self.cache = self.scratch / "cache"
        self.log = self.scratch / "fake.log"
        self.log.write_text("")
        scripts = self.root / "scripts"
        scripts.mkdir(parents=True)
        (self.root / "docs" / "book").mkdir(parents=True)
        (self.root / "crates" / "forge-env" / "src").mkdir(parents=True)
        (self.root / "crates" / "forge-browser" / "src").mkdir(parents=True)
        (self.root / "justfile").write_text("default:\n    echo ok\n")
        (self.root / "Cargo.toml").write_text("[workspace]\nmembers = []\n")
        (self.root / "rust-toolchain.toml").write_text(
            '[toolchain]\nchannel = "nightly"\n'
        )
        (self.root / ".gitignore").write_text("target/\n")
        (self.root / "docs" / "book" / "ui-word-count.sh").write_text(
            "#!/usr/bin/env bash\nexit 0\n"
        )
        (self.root / "crates" / "forge-env" / "src" / "git_command.rs").write_text(
            "// git command probe\n"
        )
        (self.root / "crates" / "forge-browser" / "src" / "host.rs").write_text(
            "// browser host\n"
        )
        (
            self.root
            / "crates"
            / "forge-browser"
            / "src"
            / "client_application.rs"
        ).write_text("// browser client application\n")
        for source, name in (
            (CHECK_CACHE, "check_cache.sh"),
            (RUN_SCRIPT_TESTS, "run_script_tests.sh"),
        ):
            dest = scripts / name
            shutil.copy2(source, dest)
            dest.chmod(0o755)
        (scripts / "fake_ok.py").write_text(
            "import os\n"
            'with open(os.environ["FAKE_LOG"], "a", encoding="utf-8") as f:\n'
            '    f.write("fake_ok\\n")\n'
            'print("fake_ok: ran")\n'
        )
        (scripts / "fake_slow.py").write_text(
            "import os\n"
            "import time\n"
            'with open(os.environ["FAKE_LOG"], "a", encoding="utf-8") as f:\n'
            '    f.write("fake_slow start\\n")\n'
            "time.sleep(2)\n"
            'with open(os.environ["FAKE_LOG"], "a", encoding="utf-8") as f:\n'
            '    f.write("fake_slow end\\n")\n'
            'print("fake_slow: done")\n'
        )
        (scripts / "fake_fail.py").write_text(
            'print("fake_fail: boom")\nraise SystemExit(2)\n'
        )
        (scripts / "fake_fail2.py").write_text(
            'print("fake_fail2: boom")\nraise SystemExit(3)\n'
        )
        (scripts / "fake_signal.py").write_text(
            "import signal\n"
            "ignored = [\n"
            "    name\n"
            "    for name, sig in (\n"
            '        ("SIGINT", signal.SIGINT),\n'
            '        ("SIGQUIT", signal.SIGQUIT),\n'
            "    )\n"
            "    if signal.getsignal(sig) == signal.SIG_IGN\n"
            "]\n"
            "if ignored:\n"
            '    print("fake_signal: ignored " + ",".join(ignored))\n'
            "    raise SystemExit(2)\n"
            'print("fake_signal: ok")\n'
        )
        git_init_commit(self.root)

    def env(self, extra: dict[str, str] | None = None) -> dict[str, str]:
        env = {k: v for k, v in os.environ.items() if k not in CLEARED_ENV}
        env["FORGE_CHECK_CACHE"] = str(self.cache)
        env["FAKE_LOG"] = str(self.log)
        if extra:
            env.update(extra)
        return env

    def run_suites(
        self, *suites: str, extra: dict[str, str] | None = None
    ) -> "subprocess.CompletedProcess[str]":
        return subprocess.run(
            [str(self.root / "scripts" / "run_script_tests.sh"), *suites],
            cwd=str(self.root),
            env=self.env(extra),
            capture_output=True,
            text=True,
        )

    def log_lines(self) -> list[str]:
        return self.log.read_text().splitlines() if self.log.exists() else []

    def markers(self) -> list[Path]:
        directory = self.cache / "results" / "script-tests"
        if not directory.is_dir():
            return []
        return sorted(directory.glob("*.ok"))

    def test_1_all_pass_prints_output_and_writes_one_marker(self) -> None:
        result = self.run_suites("fake_ok", "fake_ok")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(result.stdout.count("fake_ok: ran"), 2, result.stdout)
        self.assertEqual(self.log_lines(), ["fake_ok", "fake_ok"])
        markers = self.markers()
        self.assertEqual(len(markers), 1, markers)
        marker = markers[0]
        parts = marker.read_text().split()
        self.assertGreaterEqual(len(parts), 3, marker.read_text())
        self.assertEqual(parts[1], marker.stem)

    def test_2_unchanged_inputs_hit_and_altered_marker_key_misses(self) -> None:
        first = self.run_suites("fake_ok")
        self.assertEqual(first.returncode, 0, first.stdout + first.stderr)
        self.assertEqual(self.log_lines(), ["fake_ok"])
        self.assertEqual(len(self.markers()), 1)

        started = time.monotonic()
        second = self.run_suites("fake_ok")
        elapsed = time.monotonic() - started
        self.assertEqual(second.returncode, 0, second.stdout + second.stderr)
        self.assertLess(elapsed, 1.0, f"cached hit took {elapsed:.2f}s")
        self.assertIn(
            "[OK] script-tests: cached - exact inputs unchanged since",
            second.stdout,
        )
        self.assertEqual(self.log_lines(), ["fake_ok"], "cached hit ran a suite")

        marker = self.markers()[0]
        parts = marker.read_text().split()
        changed = list(parts)
        changed[1] = "f" * len(parts[1])
        marker.write_text(" ".join(changed) + "\n")

        third = self.run_suites("fake_ok")
        self.assertEqual(third.returncode, 0, third.stdout + third.stderr)
        self.assertNotIn("script-tests: cached", third.stdout)
        self.assertEqual(self.log_lines(), ["fake_ok", "fake_ok"])
        self.assertEqual(len(self.markers()), 1)
        self.assertEqual(
            self.markers()[0].read_text().split()[1],
            self.markers()[0].stem,
            "marker was not rewritten after the miss",
        )

    def test_3_each_keyed_input_change_misses(self) -> None:
        first = self.run_suites("fake_ok")
        self.assertEqual(first.returncode, 0, first.stdout + first.stderr)
        seen_keys = {marker.stem for marker in self.markers()}
        self.assertEqual(len(seen_keys), 1)
        changes = [
            ("scripts/fake_ok.py", "\n# suite change\n"),
            ("justfile", "\n# justfile change\n"),
            ("Cargo.toml", "\n# manifest change\n"),
            ("rust-toolchain.toml", "\n# toolchain change\n"),
            ("docs/book/ui-word-count.sh", "\n# word count change\n"),
            ("crates/forge-env/src/git_command.rs", "\n// source change\n"),
            ("crates/forge-browser/src/host.rs", "\n// source change\n"),
            (
                "crates/forge-browser/src/client_application.rs",
                "\n// source change\n",
            ),
        ]
        for rel, addition in changes:
            with self.subTest(input=rel):
                path = self.root / rel
                path.write_text(path.read_text() + addition)
                before_log = len(self.log_lines())
                result = self.run_suites("fake_ok")
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertNotIn(
                    "script-tests: cached", result.stdout, f"{rel} did not miss"
                )
                self.assertEqual(len(self.log_lines()), before_log + 1)
                markers = self.markers()
                keys = {marker.stem for marker in markers}
                new_keys = keys - seen_keys
                self.assertEqual(len(new_keys), 1, f"{rel} did not write one new marker")
                seen_keys = keys

    def test_4_unrelated_non_keyed_file_does_not_miss(self) -> None:
        first = self.run_suites("fake_ok")
        self.assertEqual(first.returncode, 0, first.stdout + first.stderr)
        self.assertIn("fake_ok", self.log_lines())
        unrelated = self.root / "crates" / "forge-primitives" / "src" / "lib.rs"
        unrelated.parent.mkdir(parents=True)
        unrelated.write_text("pub fn unrelated() {}\n")
        second = self.run_suites("fake_ok")
        self.assertEqual(second.returncode, 0, second.stdout + second.stderr)
        self.assertIn(
            "[OK] script-tests: cached - exact inputs unchanged since",
            second.stdout,
        )
        self.assertEqual(self.log_lines(), ["fake_ok"])

    def test_5_failing_suite_exits_nonzero_last_line_and_no_marker(self) -> None:
        result = self.run_suites("fake_ok", "fake_fail")
        self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
        lines = result.stdout.strip().splitlines()
        self.assertEqual(lines[-1], "[ERROR] script-tests: fake_fail failed")
        self.assertIn("fake_ok: ran", result.stdout)
        self.assertEqual(self.markers(), [])

    def test_6_bypass_env_runs_serially_and_writes_no_marker(self) -> None:
        green = self.run_suites("fake_ok")
        self.assertEqual(green.returncode, 0, green.stdout + green.stderr)
        self.assertEqual(self.log_lines(), ["fake_ok"])
        markers = self.markers()
        self.assertEqual(len(markers), 1)
        marker_text = markers[0].read_text()
        marker_mtime = markers[0].stat().st_mtime_ns

        for var, value in (
            ("FORGE_NO_CHECK_CACHE", "1"),
            ("CI", "true"),
            ("GITHUB_ACTIONS", "true"),
        ):
            with self.subTest(env=var):
                before = len(self.log_lines())
                result = self.run_suites("fake_ok", extra={var: value})
                self.assertEqual(
                    result.returncode, 0, result.stdout + result.stderr
                )
                self.assertNotIn("script-tests: cached", result.stdout)
                self.assertEqual(len(self.log_lines()), before + 1)
                self.assertEqual(len(self.markers()), 1)
                self.assertEqual(markers[0].read_text(), marker_text)
                self.assertEqual(markers[0].stat().st_mtime_ns, marker_mtime)

        before = len(self.log_lines())
        serial = self.run_suites(
            "fake_slow", "fake_ok", extra={"GITHUB_ACTIONS": "true"}
        )
        self.assertEqual(serial.returncode, 0, serial.stdout + serial.stderr)
        self.assertNotIn("script-tests: cached", serial.stdout)
        self.assertEqual(
            self.log_lines()[before:],
            ["fake_slow start", "fake_slow end", "fake_ok"],
        )
        self.assertEqual(len(self.markers()), 1)
        self.assertEqual(markers[0].read_text(), marker_text)

    def test_7_parallel_run_overlaps(self) -> None:
        result = self.run_suites(
            "fake_slow", "fake_slow", extra={"FORGE_SCRIPT_TEST_JOBS": "2"}
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        lines = self.log_lines()
        starts = [i for i, line in enumerate(lines) if line == "fake_slow start"]
        ends = [i for i, line in enumerate(lines) if line == "fake_slow end"]
        self.assertEqual(len(starts), 2, lines)
        self.assertEqual(len(ends), 2, lines)
        self.assertLess(max(starts), min(ends), lines)

    def test_9_tool_version_change_misses(self) -> None:
        first = self.run_suites("fake_ok")
        self.assertEqual(first.returncode, 0, first.stdout + first.stderr)
        old_keys = {marker.stem for marker in self.markers()}
        self.assertEqual(len(old_keys), 1)

        shim_dir = self.scratch / "shim-bin"
        shim_dir.mkdir()
        node = shim_dir / "node"
        node.write_text(
            "#!/usr/bin/env bash\n"
            'if [ "${1:-}" = "--version" ]; then\n'
            "  printf 'v99.0.0\\n'\n"
            "  exit 0\n"
            "fi\n"
            "exit 0\n"
        )
        node.chmod(0o755)

        second = self.run_suites(
            "fake_ok",
            extra={"PATH": f"{shim_dir}:{os.environ.get('PATH', '')}"},
        )
        self.assertEqual(second.returncode, 0, second.stdout + second.stderr)
        self.assertNotIn("script-tests: cached", second.stdout)
        self.assertEqual(self.log_lines(), ["fake_ok", "fake_ok"])
        keys = {marker.stem for marker in self.markers()}
        self.assertEqual(len(keys - old_keys), 1)

    def test_10_suite_list_change_misses_and_fails(self) -> None:
        first = self.run_suites("fake_ok")
        self.assertEqual(first.returncode, 0, first.stdout + first.stderr)
        self.assertEqual(self.log_lines(), ["fake_ok"])
        self.assertEqual(len(self.markers()), 1)

        second = self.run_suites("fake_ok", "fake_fail")
        self.assertEqual(second.returncode, 2, second.stdout + second.stderr)
        self.assertNotIn("script-tests: cached", second.stdout)
        self.assertEqual(self.log_lines(), ["fake_ok", "fake_ok"])
        self.assertEqual(
            second.stdout.strip().splitlines()[-1],
            "[ERROR] script-tests: fake_fail failed",
        )
        self.assertEqual(len(self.markers()), 1)

    def test_11_env_change_misses(self) -> None:
        first = self.run_suites("fake_ok")
        self.assertEqual(first.returncode, 0, first.stdout + first.stderr)
        seen_keys = {marker.stem for marker in self.markers()}
        alt_tmp = self.scratch / "alt-tmp"
        alt_tmp.mkdir()
        lang = (
            "fr_FR.UTF-8"
            if os.environ.get("LANG") != "fr_FR.UTF-8"
            else "de_DE.UTF-8"
        )
        for label, extra in (
            ("LANG", {"LANG": lang}),
            ("TMPDIR", {"TMPDIR": str(alt_tmp)}),
        ):
            with self.subTest(env=label):
                before = len(self.log_lines())
                result = self.run_suites("fake_ok", extra=extra)
                self.assertEqual(
                    result.returncode, 0, result.stdout + result.stderr
                )
                self.assertNotIn(
                    "script-tests: cached", result.stdout, f"{label} did not miss"
                )
                self.assertEqual(len(self.log_lines()), before + 1)
                keys = {marker.stem for marker in self.markers()}
                new_keys = keys - seen_keys
                self.assertEqual(len(new_keys), 1, f"{label} wrote no new key")
                seen_keys = keys

    def test_13_invalid_suite_rc_is_a_failure(self) -> None:
        shim_dir = self.scratch / "cat-bin"
        shim_dir.mkdir()
        cat = shim_dir / "cat"
        cat.write_text(
            "#!/usr/bin/env bash\n"
            'case "${1:-}" in\n'
            "  *.rc)\n"
            '    case "${PCS_BAD_RC_MODE:-}" in\n'
            "      empty) exit 0 ;;\n"
            "      nonnumeric) printf 'bogus' ; exit 0 ;;\n"
            "      unreadable) exit 1 ;;\n"
            "    esac ;;\n"
            "    ;;\n"
            "esac\n"
            "exec /bin/cat \"$@\"\n"
        )
        cat.chmod(0o755)
        path = f"{shim_dir}:{os.environ.get('PATH', '')}"
        for mode in ("empty", "nonnumeric", "unreadable"):
            with self.subTest(mode=mode):
                self.log.unlink(missing_ok=True)
                result = self.run_suites(
                    "fake_ok",
                    extra={"PATH": path, "PCS_BAD_RC_MODE": mode},
                )
                self.assertNotEqual(
                    result.returncode,
                    0,
                    f"{mode} rc counted as pass\n{result.stdout}{result.stderr}",
                )
                self.assertEqual(
                    result.stdout.strip().splitlines()[-1],
                    "[ERROR] script-tests: fake_ok failed",
                )
                self.assertEqual(self.markers(), [])

    def test_14_interrupt_cleans_up_suites_and_temp_state(self) -> None:
        tmp = self.scratch / "interrupt-tmp"
        tmp.mkdir()
        proc = subprocess.Popen(
            [str(self.root / "scripts" / "run_script_tests.sh"), "fake_slow"],
            cwd=str(self.root),
            env=self.env(
                {"TMPDIR": str(tmp), "FORGE_SCRIPT_TEST_JOBS": "2"}
            ),
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        started = False
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            if "fake_slow start" in self.log_lines():
                started = True
                break
            if proc.poll() is not None:
                break
            time.sleep(0.05)
        if not started:
            proc.kill()
            out, err = proc.communicate()
            self.fail(f"suite did not start: {out}{err}")

        proc.send_signal(signal.SIGINT)
        try:
            out, err = proc.communicate(timeout=15)
        except subprocess.TimeoutExpired:
            proc.kill()
            out, err = proc.communicate()
            self.fail(f"runner did not exit after SIGINT: {out}{err}")
        self.assertNotEqual(proc.returncode, 0, out + err)
        self.assertEqual(list(tmp.glob("script-tests.*")), [])
        self.assertEqual(self.markers(), [])
        time.sleep(2.3)
        self.assertNotIn("fake_slow end", self.log_lines(), "suite child survived")

    def test_15_runs_from_script_repo_ignoring_cwd(self) -> None:
        other = self.scratch / "other"
        (other / "scripts").mkdir(parents=True)
        (other / "justfile").write_text("default:\n    echo other\n")
        (other / "scripts" / "fake_ok.py").write_text(
            "import os\n"
            'with open(os.environ["FAKE_LOG"], "a", encoding="utf-8") as f:\n'
            '    f.write("other\\n")\n'
        )
        for cwd in (self.scratch, other):
            with self.subTest(cwd=str(cwd)):
                self.log.unlink(missing_ok=True)
                shutil.rmtree(self.cache, ignore_errors=True)
                result = subprocess.run(
                    [
                        str(self.root / "scripts" / "run_script_tests.sh"),
                        "fake_ok",
                    ],
                    cwd=str(cwd),
                    env=self.env(),
                    capture_output=True,
                    text=True,
                )
                self.assertEqual(
                    result.returncode, 0, result.stdout + result.stderr
                )
                self.assertEqual(self.log_lines(), ["fake_ok"])
                self.assertEqual(len(self.markers()), 1)

    def test_16_pool_suites_get_default_sigint_and_sigquit(self) -> None:
        result = self.run_suites(
            "fake_signal", extra={"FORGE_SCRIPT_TEST_JOBS": "2"}
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("fake_signal: ok", result.stdout)

    def test_12_serial_failure_stops_at_first_failed_suite(self) -> None:
        result = self.run_suites(
            "fake_fail", "fake_ok", extra={"FORGE_NO_CHECK_CACHE": "1"}
        )
        self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
        self.assertEqual(
            result.stdout.strip().splitlines()[-1],
            "[ERROR] script-tests: fake_fail failed",
        )
        self.assertNotIn("fake_ok: ran", result.stdout)
        self.assertEqual(self.log_lines(), [])

        two = self.run_suites(
            "fake_fail", "fake_fail2", extra={"FORGE_NO_CHECK_CACHE": "1"}
        )
        self.assertEqual(two.returncode, 2, two.stdout + two.stderr)
        self.assertEqual(
            two.stdout.strip().splitlines()[-1],
            "[ERROR] script-tests: fake_fail failed",
        )
        self.assertIn("fake_fail: boom", two.stdout)
        self.assertNotIn("fake_fail2", two.stdout)

    def test_8_unusable_cache_root_bypasses_gate(self) -> None:
        self.cache.write_text("not a directory\n")

        result = self.run_suites("fake_ok")

        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertNotIn("script-tests: cached", result.stdout)
        self.assertEqual(self.log_lines(), ["fake_ok"])
        self.assertEqual(self.markers(), [])


class RunClientTestGateTest(unittest.TestCase):
    def setUp(self) -> None:
        self._scratch = scratch_dir("rcg-")
        self.addCleanup(self._scratch.cleanup)
        self.scratch = Path(self._scratch.name)
        self.root = self.scratch / "repo"
        self.cache = self.scratch / "cache"
        scripts = self.root / "scripts"
        scripts.mkdir(parents=True)
        (self.root / "client" / "src").mkdir(parents=True)
        (self.root / "justfile").write_text("default:\n    echo ok\n")
        (self.root / "client" / "package.json").write_text(
            '{"name": "fixture"}\n'
        )
        (self.root / "client" / "package-lock.json").write_text(
            '{"lockfileVersion": 3}\n'
        )
        (self.root / "client" / "src" / "main.ts").write_text(
            "export const x = 1;\n"
        )
        for source, name in (
            (CHECK_CACHE, "check_cache.sh"),
            (RUN_CLIENT_TEST, "run_client_test.sh"),
        ):
            dest = scripts / name
            shutil.copy2(source, dest)
            dest.chmod(0o755)
        git_init_commit(self.root)

        bin_dir = self.scratch / "bin"
        bin_dir.mkdir()
        self.npm_log = self.scratch / "npm.log"
        npm = bin_dir / "npm"
        npm.write_text(
            "#!/usr/bin/env bash\n"
            f'printf \'%s\\n\' "$*" >> "{self.npm_log}"\n'
            'if [ "${1:-}" = "--version" ]; then\n'
            '  printf \'%s\\n\' "${PCS_NPM_VERSION:-10.0.0}"\n'
            "  exit 0\n"
            "fi\n"
            'if [ "$*" = "--prefix client run test" ]; then\n'
            '  if [ "${PCS_STUB_FAIL:-}" = "1" ]; then exit 1; fi\n'
            '  if [ "${PCS_STUB_VITE:-}" = "1" ]; then\n'
            "    mkdir -p client/node_modules/.vite client/node_modules/.vite-temp \\\n"
            "      client/node_modules/.vitest-tmp client/node_modules/.cache\n"
            "  fi\n"
            "  exit 0\n"
            "fi\n"
            "exit 0\n"
        )
        npm.chmod(0o755)

    def env(self, extra: dict[str, str] | None = None) -> dict[str, str]:
        env = {k: v for k, v in os.environ.items() if k not in CLEARED_ENV}
        env["FORGE_CHECK_CACHE"] = str(self.cache)
        env["PATH"] = f"{self.scratch / 'bin'}:{env.get('PATH', '')}"
        if extra:
            env.update(extra)
        return env

    def run_client(
        self, extra: dict[str, str] | None = None
    ) -> "subprocess.CompletedProcess[str]":
        return subprocess.run(
            [str(self.root / "scripts" / "run_client_test.sh")],
            cwd=str(self.root),
            env=self.env(extra),
            capture_output=True,
            text=True,
        )

    def npm_calls(self) -> list[str]:
        if not self.npm_log.exists():
            return []
        return self.npm_log.read_text().splitlines()

    def client_run_calls(self) -> list[str]:
        return [
            call for call in self.npm_calls() if call == "--prefix client run test"
        ]

    def markers(self) -> list[Path]:
        directory = self.cache / "results" / "client-test"
        if not directory.is_dir():
            return []
        return sorted(directory.glob("*.ok"))

    def test_1_unchanged_inputs_hit_without_running_npm(self) -> None:
        first = self.run_client()
        self.assertEqual(first.returncode, 0, first.stdout + first.stderr)
        self.assertEqual(len(self.client_run_calls()), 1)
        self.assertEqual(len(self.markers()), 1)
        before_calls = len(self.npm_calls())

        started = time.monotonic()
        second = self.run_client()
        elapsed = time.monotonic() - started
        self.assertEqual(second.returncode, 0, second.stdout + second.stderr)
        self.assertLess(elapsed, 1.0, f"cached hit took {elapsed:.2f}s")
        self.assertIn(
            "[OK] client-test: cached - exact inputs unchanged since",
            second.stdout,
        )
        self.assertEqual(len(self.client_run_calls()), 1, "cached hit ran npm test")
        self.assertEqual(len(self.markers()), 1)
        new_calls = self.npm_calls()[before_calls:]
        self.assertTrue(
            all(not call.startswith("--prefix client run test") for call in new_calls),
            new_calls,
        )

    def test_2_changed_inputs_miss_and_call_npm_again(self) -> None:
        first = self.run_client()
        self.assertEqual(first.returncode, 0, first.stdout + first.stderr)
        self.assertEqual(len(self.client_run_calls()), 1)
        old_keys = {marker.stem for marker in self.markers()}
        self.assertEqual(len(old_keys), 1)

        justfile = self.root / "justfile"
        justfile.write_text(justfile.read_text() + "# edited\n")
        second = self.run_client()
        self.assertEqual(second.returncode, 0, second.stdout + second.stderr)
        self.assertNotIn("client-test: cached", second.stdout)
        self.assertEqual(len(self.client_run_calls()), 2)
        keys = {marker.stem for marker in self.markers()}
        self.assertEqual(len(keys), 2)
        self.assertEqual(len(keys - old_keys), 1)

        untracked = self.root / "client" / "notes.txt"
        untracked.write_text("notes\n")
        third = self.run_client()
        self.assertEqual(third.returncode, 0, third.stdout + third.stderr)
        self.assertNotIn("client-test: cached", third.stdout)
        self.assertEqual(len(self.client_run_calls()), 3)
        self.assertEqual(len(self.markers()), 3)

    def test_3_red_run_writes_no_marker_then_green_and_edit_miss(self) -> None:
        red = self.run_client(extra={"PCS_STUB_FAIL": "1"})
        self.assertNotEqual(red.returncode, 0, red.stdout + red.stderr)
        self.assertEqual(len(self.client_run_calls()), 1)
        self.assertEqual(self.markers(), [])
        self.assertNotIn("client-test: cached", red.stdout)

        green = self.run_client()
        self.assertEqual(green.returncode, 0, green.stdout + green.stderr)
        self.assertEqual(len(self.client_run_calls()), 2)
        self.assertEqual(len(self.markers()), 1)

        main = self.root / "client" / "src" / "main.ts"
        main.write_text(main.read_text() + "export const y = 2;\n")
        missed = self.run_client()
        self.assertEqual(missed.returncode, 0, missed.stdout + missed.stderr)
        self.assertNotIn("client-test: cached", missed.stdout)
        self.assertEqual(len(self.client_run_calls()), 3)
        self.assertEqual(len(self.markers()), 2)

    def test_4_bypass_env_calls_npm_directly_without_marker(self) -> None:
        green = self.run_client()
        self.assertEqual(green.returncode, 0, green.stdout + green.stderr)
        self.assertEqual(len(self.client_run_calls()), 1)
        markers = self.markers()
        self.assertEqual(len(markers), 1)
        marker_text = markers[0].read_text()
        marker_mtime = markers[0].stat().st_mtime_ns

        for var, value in (
            ("GITHUB_ACTIONS", "true"),
            ("CI", "true"),
            ("FORGE_NO_CHECK_CACHE", "1"),
        ):
            with self.subTest(env=var):
                before = len(self.npm_calls())
                before_runs = len(self.client_run_calls())
                result = self.run_client(extra={var: value})
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                new_calls = self.npm_calls()[before:]
                self.assertEqual(new_calls, ["--prefix client run test"])
                self.assertNotIn("client-test: cached", result.stdout)
                self.assertEqual(len(self.client_run_calls()), before_runs + 1)
                self.assertEqual(len(self.markers()), 1)
                self.assertEqual(markers[0].read_text(), marker_text)
                self.assertEqual(markers[0].stat().st_mtime_ns, marker_mtime)

    def test_8_client_test_key_inputs_miss(self) -> None:
        first = self.run_client()
        self.assertEqual(first.returncode, 0, first.stdout + first.stderr)
        self.assertEqual(len(self.client_run_calls()), 1)
        seen = {marker.stem for marker in self.markers()}
        self.assertEqual(len(seen), 1)

        def expect_miss(
            label: str, extra: dict[str, str] | None = None
        ) -> None:
            nonlocal seen
            before_runs = len(self.client_run_calls())
            result = self.run_client(extra=extra)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertNotIn("client-test: cached", result.stdout, label)
            self.assertEqual(len(self.client_run_calls()), before_runs + 1, label)
            keys = {marker.stem for marker in self.markers()}
            self.assertEqual(len(keys - seen), 1, f"{label} wrote no new key")
            seen = keys

        commit = subprocess.run(
            [
                "git",
                "-C",
                str(self.root),
                "-c",
                "user.name=forge-test",
                "-c",
                "user.email=forge-test@example.com",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "empty",
            ],
            capture_output=True,
            text=True,
        )
        self.assertEqual(commit.returncode, 0, commit.stdout + commit.stderr)
        expect_miss("git HEAD")

        expect_miss("npm version", extra={"PCS_NPM_VERSION": "11.0.0"})

        lang = (
            "fr_FR.UTF-8"
            if os.environ.get("LANG") != "fr_FR.UTF-8"
            else "de_DE.UTF-8"
        )
        expect_miss("LANG", extra={"LANG": lang})
        tz = "UTC" if os.environ.get("TZ") != "UTC" else "Asia/Tokyo"
        expect_miss("TZ", extra={"TZ": tz})

        shim_dir = self.scratch / "uname-bin"
        shim_dir.mkdir()
        uname = shim_dir / "uname"
        uname.write_text(
            "#!/usr/bin/env bash\n"
            'case "${1:-}" in\n'
            "  -s) printf 'FakeOS\\n' ;;\n"
            "  -m) printf 'fake-arch\\n' ;;\n"
            "  *) exit 1 ;;\n"
            "esac\n"
        )
        uname.chmod(0o755)
        expect_miss("uname", extra={"PATH": f"{shim_dir}:{self.env()['PATH']}"})

    def test_5_node_modules_marker_and_manifest_changes_miss(self) -> None:
        nm = self.root / "client" / "node_modules"
        (nm / "vitest").mkdir(parents=True)

        first = self.run_client()
        self.assertEqual(first.returncode, 0, first.stdout + first.stderr)
        self.assertEqual(len(self.client_run_calls()), 1)
        old_keys = {marker.stem for marker in self.markers()}
        self.assertEqual(len(old_keys), 1)

        (nm / ".forge-deps-key").write_text("stale-key\n")
        second = self.run_client()
        self.assertEqual(second.returncode, 0, second.stdout + second.stderr)
        self.assertNotIn("client-test: cached", second.stdout)
        self.assertEqual(len(self.client_run_calls()), 2)
        keys = {marker.stem for marker in self.markers()}
        self.assertEqual(len(keys - old_keys), 1)

        (nm / ".forge-deps-key").write_text("other-key\n")
        third = self.run_client()
        self.assertEqual(third.returncode, 0, third.stdout + third.stderr)
        self.assertNotIn("client-test: cached", third.stdout)
        self.assertEqual(len(self.client_run_calls()), 3)
        keys2 = {marker.stem for marker in self.markers()}
        self.assertEqual(len(keys2 - keys), 1)

        shutil.rmtree(nm / "vitest")
        fourth = self.run_client()
        self.assertEqual(fourth.returncode, 0, fourth.stdout + fourth.stderr)
        self.assertNotIn("client-test: cached", fourth.stdout)
        self.assertEqual(len(self.client_run_calls()), 4)
        keys3 = {marker.stem for marker in self.markers()}
        self.assertEqual(len(keys3 - keys2), 1)

    def test_6_fingerprint_and_head_failures_bypass_gate(self) -> None:
        first = self.run_client()
        self.assertEqual(first.returncode, 0, first.stdout + first.stderr)
        self.assertEqual(len(self.client_run_calls()), 1)
        markers = self.markers()
        self.assertEqual(len(markers), 1)
        marker_text = markers[0].read_text()
        before_calls = len(self.npm_calls())

        missing_tmp = self.scratch / "missing-tmp"
        fingerprint_failed = self.run_client(
            extra={"TMPDIR": str(missing_tmp)}
        )
        self.assertEqual(
            fingerprint_failed.returncode,
            0,
            fingerprint_failed.stdout + fingerprint_failed.stderr,
        )
        self.assertNotIn("client-test: cached", fingerprint_failed.stdout)
        self.assertEqual(
            self.npm_calls()[before_calls:], ["--prefix client run test"]
        )
        self.assertEqual(len(self.markers()), 1)
        self.assertEqual(markers[0].read_text(), marker_text)

        ref = subprocess.run(
            ["git", "-C", str(self.root), "symbolic-ref", "HEAD"],
            check=True,
            capture_output=True,
            text=True,
        ).stdout.strip()
        (self.root / ".git" / ref).unlink()
        before_calls = len(self.npm_calls())
        head_failed = self.run_client()
        self.assertEqual(
            head_failed.returncode, 0, head_failed.stdout + head_failed.stderr
        )
        self.assertNotIn("client-test: cached", head_failed.stdout)
        self.assertEqual(
            self.npm_calls()[before_calls:], ["--prefix client run test"]
        )
        self.assertEqual(len(self.markers()), 1)
        self.assertEqual(markers[0].read_text(), marker_text)

    def test_7_unusable_cache_root_bypasses_gate(self) -> None:
        self.cache.write_text("not a directory\n")

        result = self.run_client()

        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertNotIn("client-test: cached", result.stdout)
        self.assertEqual(self.client_run_calls(), ["--prefix client run test"])
        self.assertEqual(self.markers(), [])
        self.assertTrue(self.cache.is_file())

    def test_17_client_gate_ignores_vitest_cache_dirs(self) -> None:
        (self.root / "client" / "node_modules").mkdir(parents=True)
        volatile_dirs = (".vite", ".vite-temp", ".vitest-tmp", ".cache")

        first = self.run_client(extra={"PCS_STUB_VITE": "1"})
        self.assertEqual(first.returncode, 0, first.stdout + first.stderr)
        self.assertEqual(len(self.client_run_calls()), 1)
        self.assertEqual(len(self.markers()), 1)
        for name in volatile_dirs:
            self.assertTrue(
                (self.root / "client" / "node_modules" / name).is_dir(),
                f"stub did not create {name}",
            )

        second = self.run_client(extra={"PCS_STUB_VITE": "1"})
        self.assertEqual(second.returncode, 0, second.stdout + second.stderr)
        self.assertIn(
            "[OK] client-test: cached - exact inputs unchanged since",
            second.stdout,
        )
        self.assertEqual(len(self.client_run_calls()), 1, "cached hit ran npm test")
        self.assertEqual(len(self.markers()), 1)


if __name__ == "__main__":
    unittest.main()
