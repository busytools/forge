#!/usr/bin/env python3
"""Tests for refusing to build an install from a stale checkout. Run:
python3 scripts/test_require_main.py

`just release` publishes what the checkout holds, and its build steps are
`install` and the three client recipes. A checkout behind origin/main builds
yesterday's code while every artefact reports today's version - which is what
happened on 2026-11-07, when five merged fixes were "installed" from the
release commit because local main was five commits stale.

`require-main.sh` fast-forwards a clean main and refuses everything else. These
cases are that contract, each against a real remote and a real clone: a guard
tested against a stub of `git` would prove the stub.

Stdlib only, like the other script tests.
"""

import http.server
import os
import shlex
import subprocess
import tempfile
import threading
import time
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent / "require-main.sh"

GIT = ["git", "-c", "user.name=forge test", "-c", "user.email=test@forge.invalid"]


def run(cwd: Path, *args: str, check: bool = True) -> subprocess.CompletedProcess:
    return subprocess.run(
        [*GIT, *args], cwd=cwd, check=check, capture_output=True, text=True
    )


class RequireMain(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.home = self.root / "home"
        self.home.mkdir()
        self.origin = self.root / "origin.git"
        subprocess.run(
            ["git", "init", "--bare", "-b", "main", str(self.origin)],
            check=True,
            capture_output=True,
        )
        self.work = self.root / "work"
        subprocess.run(
            ["git", "clone", "--quiet", str(self.origin), str(self.work)],
            check=True,
            capture_output=True,
        )
        (self.work / "a.txt").write_text("one\n")
        run(self.work, "add", "a.txt")
        run(self.work, "commit", "--quiet", "-m", "first")
        run(self.work, "push", "--quiet", "origin", "main")
        # A second clone whose commit the work checkout has not seen yet.
        self.other = self.root / "other"
        subprocess.run(
            ["git", "clone", "--quiet", str(self.origin), str(self.other)],
            check=True,
            capture_output=True,
        )

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def push_upstream(self, name: str) -> str:
        (self.other / name).write_text(name + "\n")
        run(self.other, "add", name)
        run(self.other, "commit", "--quiet", "-m", name)
        run(self.other, "push", "--quiet", "origin", "main")
        return run(self.other, "rev-parse", "HEAD").stdout.strip()

    def guard(self, env=None, timeout=None) -> subprocess.CompletedProcess:
        return subprocess.run(
            ["bash", str(SCRIPT)],
            cwd=self.work,
            capture_output=True,
            text=True,
            env=env,
            timeout=timeout,
        )

    def env_clean(self, path: str, **overrides: str) -> dict[str, str]:
        # A built env, not the inherited one: the machine's git config,
        # proxies and askpass settings must not decide what a case proves.
        env = {
            "PATH": path,
            "HOME": str(self.home),
            "GIT_CONFIG_GLOBAL": os.devnull,
            "GIT_CONFIG_NOSYSTEM": "1",
        }
        env.update(overrides)
        return env

    def test_a_clean_main_behind_origin_is_fast_forwarded(self) -> None:
        upstream = self.push_upstream("b.txt")
        result = self.guard()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stderr, "", result.stderr)
        self.assertEqual(
            run(self.work, "rev-parse", "HEAD").stdout.strip(),
            upstream,
            "the build was allowed to run on a stale checkout",
        )
        self.assertIn("fast-forwarded", result.stdout)

    def test_a_clean_main_level_with_origin_is_allowed(self) -> None:
        result = self.guard()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stderr, "", result.stderr)
        self.assertIn("building from", result.stdout)

    def test_a_dirty_tree_is_refused(self) -> None:
        (self.work / "a.txt").write_text("changed and uncommitted\n")
        # A dead origin proves the refusal comes before any network call.
        run(self.work, "remote", "set-url", "origin", "http://127.0.0.1:1/repo.git")
        result = self.guard()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("dirty", result.stderr)
        self.assertNotIn("[ERROR] fetching origin/main", result.stderr)

    def test_another_branch_is_refused(self) -> None:
        run(self.work, "switch", "--quiet", "-c", "feature")
        run(self.work, "remote", "set-url", "origin", "http://127.0.0.1:1/repo.git")
        result = self.guard()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("not main", result.stderr)
        self.assertNotIn("[ERROR] fetching origin/main", result.stderr)

    def test_a_diverged_main_is_refused(self) -> None:
        self.push_upstream("b.txt")
        (self.work / "c.txt").write_text("local\n")
        run(self.work, "add", "c.txt")
        run(self.work, "commit", "--quiet", "-m", "local")
        result = self.guard()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("fast-forward", result.stderr)

    def test_a_tagged_commit_ahead_of_origin_is_allowed(self) -> None:
        # `just release` tags the version commit, then builds it, then pushes.
        (self.work / "release.txt").write_text("version bump\n")
        run(self.work, "add", "release.txt")
        run(self.work, "commit", "--quiet", "-m", "release v0.0.1")
        run(self.work, "tag", "-m", "v0.0.1", "v0.0.1")
        result = self.guard()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("v0.0.1", result.stdout)

    def test_a_stalled_fetch_is_bounded_and_named(self) -> None:
        class TricklingRemote(http.server.BaseHTTPRequestHandler):
            # 250 bytes every 0.5s is 500 B/s: below the 1000 B/s floor and
            # above a floor of 1, and it keeps sending past the 20s window so
            # an unbounded fetch cannot end inside the test's upper bound.
            def do_GET(self) -> None:
                self.send_response(200)
                self.send_header(
                    "Content-Type", "application/x-git-upload-pack-advertisement"
                )
                self.end_headers()
                try:
                    for _ in range(80):
                        self.wfile.write(b"x" * 250)
                        self.wfile.flush()
                        time.sleep(0.5)
                except (BrokenPipeError, ConnectionResetError):
                    pass

            def log_message(self, format: str, *args: object) -> None:
                pass

        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), TricklingRemote)
        server.daemon_threads = True
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            port = server.server_address[1]
            run(
                self.work,
                "remote",
                "set-url",
                "origin",
                f"http://127.0.0.1:{port}/repo.git",
            )
            started = time.monotonic()
            result = self.guard(
                env=self.env_clean(os.environ.get("PATH", "/usr/bin:/bin")),
                timeout=45,
            )
            elapsed = time.monotonic() - started
        finally:
            server.shutdown()
            server.server_close()
            thread.join()
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertGreaterEqual(elapsed, 19, f"gave up too eagerly ({elapsed:.1f}s)")
        self.assertLessEqual(elapsed, 30, f"the fetch was not bounded ({elapsed:.1f}s)")
        self.assertIn("Operation too slow", result.stderr)
        self.assertIn("[ERROR] fetching origin/main", result.stderr)

    def test_a_hanging_ssh_command_is_stopped_at_the_bound(self) -> None:
        bin_dir = self.root / "bin"
        bin_dir.mkdir()
        log = self.root / "ssh-argv.log"
        hanging = bin_dir / "ssh"
        hanging.write_text(
            "#!/usr/bin/env bash\n"
            f"printf '%s\\n' \"$@\" >> {shlex.quote(str(log))}\n"
            # Stderr goes back to the guard's capture pipe only once every
            # holder closes it, so hand it back here; stdout is git's protocol
            # channel and stays open, which is what keeps the fetch waiting.
            "exec 2>/dev/null\n"
            "sleep 45\n"
            "exit 255\n"
        )
        hanging.chmod(0o755)
        run(
            self.work,
            "remote",
            "set-url",
            "origin",
            "ssh://example.invalid/repo.git",
        )
        env = self.env_clean(
            os.pathsep.join(
                [str(bin_dir), os.environ.get("PATH", "/usr/bin:/bin")]
            ),
            GIT_SSH_COMMAND=str(hanging),
        )
        started = time.monotonic()
        result = self.guard(env=env, timeout=45)
        elapsed = time.monotonic() - started
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertGreaterEqual(elapsed, 28, f"stopped too eagerly ({elapsed:.1f}s)")
        self.assertLessEqual(elapsed, 40, f"the fetch was not stopped ({elapsed:.1f}s)")
        self.assertIn(
            "[ERROR] fetching origin/main did not finish within 30s", result.stderr
        )
        self.assertTrue(
            log.exists() and log.read_text().strip(),
            "the user's ssh command never ran",
        )

    def test_the_prompt_path_is_closed(self) -> None:
        class Unauthorized(http.server.BaseHTTPRequestHandler):
            def do_GET(self) -> None:
                self.send_response(401)
                self.send_header("WWW-Authenticate", 'Basic realm="forge"')
                self.end_headers()

            def log_message(self, format: str, *args: object) -> None:
                pass

        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Unauthorized)
        server.daemon_threads = True
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            port = server.server_address[1]
            run(
                self.work,
                "remote",
                "set-url",
                "origin",
                f"http://127.0.0.1:{port}/repo.git",
            )
            askpass_log = self.root / "askpass.log"
            askpass = self.root / "askpass"
            askpass.write_text(
                "#!/usr/bin/env bash\n"
                f"printf '%s\\n' called >> {shlex.quote(str(askpass_log))}\n"
                "exit 1\n"
            )
            askpass.chmod(0o755)
            result = self.guard(
                env=self.env_clean(
                    os.environ.get("PATH", "/usr/bin:/bin"),
                    GIT_ASKPASS=str(askpass),
                ),
                timeout=20,
            )
        finally:
            server.shutdown()
            server.server_close()
            thread.join()
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("terminal prompts disabled", result.stderr)
        self.assertIn("[ERROR] fetching origin/main", result.stderr)
        self.assertFalse(askpass_log.exists(), "the askpass helper ran")

    def test_the_ssh_policy_is_forges_and_the_users_are_left_alone(self) -> None:
        bin_dir = self.root / "bin"
        bin_dir.mkdir()
        log = self.root / "ssh-argv.log"
        fake_ssh = bin_dir / "ssh"
        fake_ssh.write_text(
            "#!/usr/bin/env bash\n"
            f"printf '%s\\n' \"$@\" >> {shlex.quote(str(log))}\n"
            "exit 255\n"
        )
        fake_ssh.chmod(0o755)
        # GIT_SSH names a program, not a command line, so its marker lives in
        # the script rather than in an argument.
        fake_user_ssh = bin_dir / "user-ssh"
        fake_user_ssh.write_text(
            "#!/usr/bin/env bash\n"
            f"printf '%s\\n' \"--forge-user-ssh\" >> {shlex.quote(str(log))}\n"
            "exit 255\n"
        )
        fake_user_ssh.chmod(0o755)
        run(
            self.work,
            "remote",
            "set-url",
            "origin",
            "ssh://example.invalid/repo.git",
        )

        forge_flags = (
            "BatchMode=yes",
            "ConnectTimeout=15",
            "ServerAliveInterval=10",
            "ServerAliveCountMax=3",
        )

        def clean_env(overrides):
            return self.env_clean(
                os.pathsep.join(
                    [str(bin_dir), os.environ.get("PATH", "/usr/bin:/bin")]
                ),
                **overrides,
            )

        def run_case(overrides):
            log.write_text("")
            result = self.guard(env=clean_env(overrides))
            recorded = log.read_text()
            self.assertEqual(result.returncode, 1, result.stderr)
            self.assertIn("[ERROR] fetching origin/main", result.stderr)
            self.assertTrue(recorded.strip(), "the fake ssh never ran")
            return recorded

        # Case A: nothing set - forge's own ssh command carries the bounds.
        recorded = run_case({})
        for flag in forge_flags:
            self.assertIn(flag, recorded)

        # Case B: GIT_SSH_COMMAND is the user's own - left alone and used.
        recorded = run_case({"GIT_SSH_COMMAND": f"{fake_ssh} --forge-user-env"})
        self.assertIn("--forge-user-env", recorded)
        for flag in forge_flags:
            self.assertNotIn(flag, recorded)

        # Case C: GIT_SSH is the user's own - left alone and used.
        recorded = run_case({"GIT_SSH": str(fake_user_ssh)})
        self.assertIn("--forge-user-ssh", recorded)
        for flag in forge_flags:
            self.assertNotIn(flag, recorded)

        # Case D: the repository's core.sshCommand is the user's own - left
        # alone and used.
        run(
            self.work,
            "config",
            "core.sshCommand",
            f"{fake_ssh} --forge-user-core",
        )
        recorded = run_case({})
        self.assertIn("--forge-user-core", recorded)
        for flag in forge_flags:
            self.assertNotIn(flag, recorded)

        # Case E: a whitespace-only core.sshCommand is git's own "unset", so
        # forge's command applies.
        run(self.work, "config", "core.sshCommand", "")
        recorded = run_case({})
        for flag in forge_flags:
            self.assertIn(flag, recorded)


if __name__ == "__main__":
    unittest.main(verbosity=2)
