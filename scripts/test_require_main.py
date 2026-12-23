#!/usr/bin/env python3
"""Tests for refusing to build an install from a stale checkout. Run:
python3 scripts/test_require_main.py

`just release` publishes what the checkout holds, and its build steps are
`install` and the three client recipes. A checkout behind origin/main builds
yesterday's code while every artefact reports today's version - which is what
happened on 2026-11-07, when five merged fixes were "installed" from the
release commit because local main was five commits stale.

`require-main.sh` fast-forwards a clean main and refuses everything else. Each
case that runs the guard does so in a real clone created from a real
repository; most repoint origin at a test server or a fake ssh host, the ssh
cases stub the helper, and some wrap `git`, because the guard's own handling
is what is being proven.

Stdlib only, like the other script tests.
"""

import http.server
import os
import re
import shlex
import shutil
import signal
import subprocess
import sys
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


def alive_pid(pid: int) -> bool:
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    return True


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

    def guard(self, env=None, timeout=None, bash=None) -> subprocess.CompletedProcess:
        return subprocess.run(
            [bash or "bash", str(SCRIPT)],
            cwd=self.work,
            capture_output=True,
            text=True,
            env=env,
            timeout=timeout,
        )

    def bashes(self) -> list[str]:
        # The one on PATH and the system 3.2, deduped by real path: on Linux
        # /usr/bin/bash and /bin/bash are one file, and the process cases
        # would run twice for no extra coverage.
        found: list[str] = []
        seen: set[str] = set()
        for candidate in (shutil.which("bash"), "/bin/bash"):
            if candidate and Path(candidate).exists():
                real = os.path.realpath(candidate)
                if real not in seen:
                    seen.add(real)
                    found.append(candidate)
        return found

    def install_sleep_shim(self, bin_dir: Path, hit=None) -> Path:
        # The guard settles 0.05 s after the root's TERM and 0.25 s before
        # the KILL pass; the shim turns those fixed waits into rendezvous
        # with the fixture (the paths ride the environment) and touches the
        # hit file for the 0.05 s gate, plus .late for the 0.25 s gate, so a
        # case can prove which settle the shim met. Waits are bounded by the
        # wall clock at 15 s - well under the guard's 60 s call timeout, so a
        # helper that never starts leaves the guard able to return and the
        # case free to retry or skip - and not by a count, so load cannot
        # expire them early.
        hit_line = f"touch {shlex.quote(str(hit))}" if hit else ":"
        late_line = (
            f"touch {shlex.quote(str(hit) + '.late')}" if hit else ":"
        )
        shim = bin_dir / "sleep"
        shim.write_text(
            "#!/bin/bash\n"
            'if [ "$1" = "0.05" ] && [ -n "$FORGE_TEST_READY" ]; then\n'
            f"    {hit_line}\n"
            "    start=$SECONDS\n"
            '    while [ ! -e "$FORGE_TEST_READY" ] && [ $((SECONDS - start)) -lt 15 ]; do\n'
            "        /bin/sleep 0.05\n"
            "    done\n"
            "    exit 0\n"
            "fi\n"
            'if [ "$1" = "0.25" ] && { [ -n "$FORGE_TEST_LATE" ] || [ -n "$FORGE_TEST_DROP_MARKER" ] || [ -n "$FORGE_TEST_GRACE" ]; }; then\n'
            f"    {late_line}\n"
            '    if [ -n "$FORGE_TEST_GRACE" ]; then\n'
            '        : > "$FORGE_TEST_GRACE"\n'
            "    fi\n"
            '    if [ -n "$FORGE_TEST_DROP_MARKER" ]; then\n'
            '        set -- "$TMPDIR"/forge-fetch-stop.*\n'
            '        if [ -e "$1" ]; then\n'
            '            rm -f "$TMPDIR"/forge-fetch-stop.*\n'
            '            : > "$FORGE_TEST_DROP_HIT"\n'
            "        fi\n"
            "    fi\n"
            "    start=$SECONDS\n"
            '    while [ ! -e "$FORGE_TEST_LATE" ] && [ -n "$FORGE_TEST_LATE" ] && [ $((SECONDS - start)) -lt 15 ]; do\n'
            "        /bin/sleep 0.05\n"
            "    done\n"
            "    exit 0\n"
            "fi\n"
            'exec /bin/sleep "$@"\n'
        )
        shim.chmod(0o755)
        return shim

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

    def test_a_non_mapping_fetch_refspec_does_not_pass_a_stale_ref(self) -> None:
        # A checkout whose remote.origin.fetch does not map main would leave
        # origin/main stale under a plain `fetch origin main`, and the guard
        # would print OK on it. It must advance the ref or refuse.
        upstream = self.push_upstream("b.txt")
        run(
            self.work,
            "config",
            "remote.origin.fetch",
            "+refs/heads/other:refs/remotes/origin/other",
        )
        result = self.guard(
            env=self.env_clean(os.environ.get("PATH", "/usr/bin:/bin"))
        )
        if result.returncode == 0:
            self.assertEqual(
                run(self.work, "rev-parse", "origin/main").stdout.strip(),
                upstream,
                "the guard allowed a build from a stale origin/main",
            )
            self.assertEqual(
                run(self.work, "rev-parse", "HEAD").stdout.strip(),
                upstream,
                "the guard allowed a build from the stale local main",
            )
        else:
            self.assertIn("[ERROR]", result.stderr)

    def test_a_clean_main_behind_origin_is_fast_forwarded(self) -> None:
        upstream = self.push_upstream("b.txt")
        # A built env, not the inherited one: a caller's GIT_TRACE must not
        # decide what the empty-stderr assertion proves.
        result = self.guard(
            env=self.env_clean(os.environ.get("PATH", "/usr/bin:/bin"))
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stderr, "", result.stderr)
        self.assertEqual(
            run(self.work, "rev-parse", "HEAD").stdout.strip(),
            upstream,
            "the build was allowed to run on a stale checkout",
        )
        self.assertIn("fast-forwarded", result.stdout)

    def test_a_clean_main_level_with_origin_is_allowed(self) -> None:
        result = self.guard(
            env=self.env_clean(os.environ.get("PATH", "/usr/bin:/bin"))
        )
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

    def test_a_stranded_ref_lock_is_named_on_failure(self) -> None:
        # A lock left by a killed fetch reads as a network or credential
        # failure unless the guard names it: git's own line alone sends the
        # operator round the same loop.
        self.push_upstream("b.txt")
        lock = self.work / ".git" / "refs" / "remotes" / "origin" / "main.lock"
        lock.parent.mkdir(parents=True, exist_ok=True)
        lock.write_text("")
        result = self.guard()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("cannot lock ref", result.stderr)
        # A lock failure is a failed fetch, not a timed-out one: the generic
        # line proves the stop marker's non-empty test is what decides.
        self.assertIn(
            "[ERROR] fetching origin/main failed - git's line above says why",
            result.stderr,
        )
        # The guard's own line, not git's: git's error already carries the
        # path, so an assertion on the path alone would pass without a hint.
        self.assertRegex(
            result.stderr,
            r"\[ERROR\] .*refs/remotes/origin/main\.lock exists - "
            r"remove it once no other git runs, then retry",
        )

    def test_a_failed_fetch_names_the_agent_socket_when_set(self) -> None:
        # `just sync-main` defaults SSH_AUTH_SOCK to ~/.ssh/agent.sock; a
        # failed fetch must name the socket so a stale agent is diagnosable
        # from the failure line alone. The unset case keeps the old wording.
        run(
            self.work,
            "remote",
            "set-url",
            "origin",
            "http://127.0.0.1:1/repo.git",
        )
        path = os.environ.get("PATH", "/usr/bin:/bin")
        failed = self.guard(
            env=self.env_clean(path, SSH_AUTH_SOCK="/tmp/forge-agent.sock"),
            timeout=20,
        )
        self.assertNotEqual(failed.returncode, 0)
        self.assertIn(
            "[ERROR] fetching origin/main failed - git's line above says why",
            failed.stderr,
        )
        self.assertIn(
            "the agent socket (/tmp/forge-agent.sock)", failed.stderr
        )
        unset = self.guard(env=self.env_clean(path), timeout=20)
        self.assertNotEqual(unset.returncode, 0)
        self.assertIn(
            "[ERROR] fetching origin/main failed - git's line above says why; "
            "check the network, a credential, or the host key, then retry",
            unset.stderr,
        )
        self.assertNotIn("agent socket", unset.stderr)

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
                timeout=60,
            )
            elapsed = time.monotonic() - started
        finally:
            server.shutdown()
            server.server_close()
            thread.join()
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertGreaterEqual(elapsed, 19, f"gave up too eagerly ({elapsed:.1f}s)")
        # A margin over the 20 s low-speed window: a loaded machine can delay
        # the abort a few seconds without the guard being wrong.
        self.assertLessEqual(elapsed, 40, f"the fetch was not bounded ({elapsed:.1f}s)")
        # Either bound may name it: git's own low-speed abort, or the guard's
        # wall-clock backstop.
        self.assertTrue(
            "Operation too slow" in result.stderr
            or "did not finish within" in result.stderr,
            result.stderr,
        )
        self.assertIn("[ERROR] fetching origin/main", result.stderr)

    def test_a_slow_but_healthy_fetch_completes(self) -> None:
        # A real fetch paced at 5 KB/s, above git's 1000 B/s floor, and slower
        # than the 30 s wall clock the original guard kept: a working
        # transfer must be left alone and finish.
        rate = 5000  # bytes per second, five times the low-speed floor
        root = self.root
        (self.other / "big.bin").write_bytes(os.urandom(180_000))
        run(self.other, "add", "big.bin")
        run(self.other, "commit", "--quiet", "-m", "big")
        run(self.other, "push", "--quiet", "origin", "main")

        class PacedGit(http.server.BaseHTTPRequestHandler):
            def _serve(self) -> None:
                path_info, _, query = self.path.partition("?")
                length = int(self.headers.get("Content-Length", "0") or 0)
                body = self.rfile.read(length) if length else b""
                env = {
                    **os.environ,
                    "GIT_PROJECT_ROOT": str(root),
                    "GIT_HTTP_EXPORT_ALL": "1",
                    "PATH_INFO": path_info,
                    "QUERY_STRING": query,
                    "REQUEST_METHOD": self.command,
                    "CONTENT_TYPE": self.headers.get("Content-Type", ""),
                    "CONTENT_LENGTH": str(length),
                    "REMOTE_USER": "",
                    "REMOTE_ADDR": "127.0.0.1",
                    "HTTP_GIT_PROTOCOL": self.headers.get("Git-Protocol", ""),
                }
                proc = subprocess.run(
                    ["git", "http-backend"], input=body, capture_output=True, env=env
                )
                head, _, payload = proc.stdout.partition(b"\r\n\r\n")
                status = "200 OK"
                headers = []
                for line in head.split(b"\r\n"):
                    if not line:
                        continue
                    name, _, value = line.partition(b":")
                    if name.strip().lower() == b"status":
                        status = value.strip().decode()
                    else:
                        headers.append((name.strip().decode(), value.strip().decode()))
                self.wfile.write(f"HTTP/1.1 {status}\r\n".encode())
                if not any(n.lower() == "content-length" for n, _ in headers):
                    headers.append(("Content-Length", str(len(payload))))
                for name, value in headers:
                    self.wfile.write(f"{name}: {value}\r\n".encode())
                self.wfile.write(b"\r\n")
                # One second of transfer per write: many small sleeps cost far
                # more than their nominal time on this machine (0.1 s often
                # measured 0.23 s), which ate the case's margin.
                chunk = rate
                for i in range(0, len(payload), chunk):
                    self.wfile.write(payload[i : i + chunk])
                    self.wfile.flush()
                    time.sleep(1.0)

            do_GET = _serve
            do_POST = _serve

            def log_message(self, format: str, *args: object) -> None:
                pass

        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), PacedGit)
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
                f"http://127.0.0.1:{port}/origin.git",
            )
            started = time.monotonic()
            result = self.guard(
                env=self.env_clean(os.environ.get("PATH", "/usr/bin:/bin")),
                timeout=120,
            )
            elapsed = time.monotonic() - started
        finally:
            server.shutdown()
            server.server_close()
            thread.join()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertGreater(
            elapsed, 30, f"the transfer was not slow enough ({elapsed:.1f}s)"
        )
        self.assertLessEqual(
            elapsed, 90, f"the healthy fetch did not finish ({elapsed:.1f}s)"
        )
        self.assertIn("fast-forwarded", result.stdout)

    def test_a_hanging_ssh_command_is_stopped_at_the_bound(self) -> None:
        bin_dir = self.root / "bin"
        bin_dir.mkdir()
        log = self.root / "ssh-argv.log"
        pidfile = self.root / "ssh.pid"
        hanging = bin_dir / "ssh"
        hanging.write_text(
            "#!/usr/bin/env bash\n"
            f"printf '%s\\n' \"$@\" >> {shlex.quote(str(log))}\n"
            f"echo $$ > {shlex.quote(str(pidfile))}\n"
            # Both streams stay inherited, as a real helper's would: they are
            # the caller's pipes, and a helper left alive holds them open.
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
            # The ssh helper must be up before the bound can be the verdict,
            # so this case gets twice the headroom; the assertion below names
            # the bound actually in force.
            FORGE_FETCH_BOUND="10",
        )
        for bash in self.bashes():
            with self.subTest(bash=bash):
                result = None
                elapsed = 0.0
                started_ok = False
                for _attempt in range(2):
                    pidfile.unlink(missing_ok=True)
                    started = time.monotonic()
                    try:
                        result = self.guard(env=env, timeout=20, bash=bash)
                    except subprocess.TimeoutExpired:
                        result = None
                        continue
                    elapsed = time.monotonic() - started
                    for _ in range(200):
                        if pidfile.exists() and pidfile.read_text().strip():
                            break
                        time.sleep(0.05)
                    if pidfile.exists():
                        started_ok = True
                        break
                # The bound must be proven enforced before a missing helper
                # can be a skip: only then is the missing pid the one thing
                # left unexplained.
                if result is None:
                    self.fail("the hanging guard never finished")
                self.assertEqual(result.returncode, 1, result.stderr)
                # The declared bound is what was waited: a short deadline
                # with the long bound's message is not the bound.
                self.assertGreaterEqual(
                    elapsed, 8, f"the bound was not waited ({elapsed:.1f}s)"
                )
                self.assertLessEqual(
                    elapsed, 16, f"the caller waited past the bound ({elapsed:.1f}s)"
                )
                self.assertIn(
                    "[ERROR] fetching origin/main did not finish within 10s",
                    result.stderr,
                )
                if not started_ok:
                    self.skipTest("the ssh helper did not start under load")
                self.assertTrue(
                    log.exists() and log.read_text().strip(),
                    "the user's ssh command never ran",
                )
                helper_pid = int(pidfile.read_text().strip())
                for _ in range(40):
                    try:
                        os.kill(helper_pid, 0)
                    except ProcessLookupError:
                        break
                    time.sleep(0.05)
                else:
                    self.fail(f"the ssh helper {helper_pid} survived the guard")

    def test_forge_fetch_bound_is_decimal_and_validated(self) -> None:
        # A leading zero must be decimal: bash reads 010 as octal and fails
        # 08 and 09 outright, which left the bound unenforced - a silent
        # pass. Values that are no bound at all are refused by name before
        # any fetch: 0, and values bash arithmetic wraps (2^64 wraps to 0, a
        # long value wraps to something else).
        # A dead origin proves the refusal comes before any network call.
        run(
            self.work,
            "remote",
            "set-url",
            "origin",
            "http://127.0.0.1:1/repo.git",
        )
        for bad in (
            "abc",
            "0",
            "86401",
            "99999",
            "18446744073709551616",
            "99999999999999999999",
        ):
            with self.subTest(bad=bad):
                invalid = self.guard(
                    env=self.env_clean(
                        os.environ.get("PATH", "/usr/bin:/bin"),
                        FORGE_FETCH_BOUND=bad,
                    ),
                    timeout=30,
                )
                self.assertEqual(invalid.returncode, 1, invalid.stderr)
                self.assertIn(
                    "FORGE_FETCH_BOUND must be a whole number of seconds "
                    "between 1 and 86400",
                    invalid.stderr,
                )
                self.assertNotIn("[ERROR] fetching origin/main", invalid.stderr)
                # git's own transport line would also be missing if the
                # guard had already started a fetch.
                self.assertNotIn("unable to access", invalid.stderr)
                self.assertNotIn("Failed to connect", invalid.stderr)
        # The top of the range is accepted: the guard goes on to the dead
        # origin and fails there, not on validation.
        accepted = self.guard(
            env=self.env_clean(
                os.environ.get("PATH", "/usr/bin:/bin"), FORGE_FETCH_BOUND="86400"
            ),
            timeout=30,
        )
        self.assertEqual(accepted.returncode, 1, accepted.stderr)
        self.assertNotIn("between 1 and 86400", accepted.stderr)
        self.assertIn("[ERROR] fetching origin/main", accepted.stderr)
        bin_dir = self.root / "bin"
        bin_dir.mkdir()
        hanging = bin_dir / "ssh"
        hanging.write_text("#!/bin/bash\nsleep 60\n")
        hanging.chmod(0o755)
        run(
            self.work,
            "remote",
            "set-url",
            "origin",
            "ssh://example.invalid/repo.git",
        )
        for bash in self.bashes():
            with self.subTest(bash=bash):
                env = self.env_clean(
                    os.pathsep.join(
                        [str(bin_dir), os.environ.get("PATH", "/usr/bin:/bin")]
                    ),
                    GIT_SSH_COMMAND=str(hanging),
                    FORGE_FETCH_BOUND="08",
                )
                started = time.monotonic()
                result = subprocess.run(
                    [bash, str(SCRIPT)],
                    cwd=self.work,
                    capture_output=True,
                    text=True,
                    env=env,
                    timeout=30,
                )
                elapsed = time.monotonic() - started
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertIn("did not finish within 8s", result.stderr)
                self.assertLessEqual(
                    elapsed, 15, f"the bound was not enforced ({elapsed:.1f}s)"
                )

    @unittest.skipUnless(shutil.which("script"), "the pty case needs script(1)")
    def test_a_tty_prompting_helper_is_not_stopped(self) -> None:
        # A helper that prompts on the terminal must run in the foreground
        # group; when the fetch sat in a background group it stopped with
        # SIGTTIN and the guard reported a transfer problem. Run under a pty
        # on every bash bashes() yields.
        for index, bash in enumerate(self.bashes()):
            with self.subTest(bash=bash):
                # Unique per iteration: the bashes share the name bash, so a
                # shared log would let one bash's answer satisfy the other's
                # assertion. The log starts empty for the same reason.
                log = self.root / f"tty-{index}.log"
                stub = self.root / f"tty-ssh-{index}"
                log.write_text("")
                stub.write_text(
                    "#!/bin/bash\n"
                    f"printf 'tty-ask\\n' >> {shlex.quote(str(log))}\n"
                    "if IFS= read -r answer < /dev/tty; then\n"
                    f"    printf 'tty-answer:%s\\n' \"$answer\" >> {shlex.quote(str(log))}\n"
                    "fi\n"
                    "exit 255\n"
                )
                stub.chmod(0o755)
                run(
                    self.work,
                    "remote",
                    "set-url",
                    "origin",
                    "ssh://example.invalid/repo.git",
                )
                # Pin the ssh variant: without it git probes the command with a
                # second invocation, so a single answer would be a race.
                env = self.env_clean(
                    os.environ.get("PATH", "/usr/bin:/bin"),
                    GIT_SSH_COMMAND=str(stub),
                    GIT_SSH_VARIANT="ssh",
                    FORGE_FETCH_BOUND="5",
                    TERM=os.environ.get("TERM", "xterm-256color"),
                )
                # script(1) spells the same request differently on macOS and
                # util-linux; both give the child a pty as its terminal.
                if sys.platform == "darwin":
                    pty_cmd = ["script", "-q", "/dev/null", bash, str(SCRIPT)]
                else:
                    # util-linux returns the child's status only with -e.
                    pty_cmd = [
                        "script",
                        "-q",
                        "-e",
                        "-c",
                        shlex.join([bash, str(SCRIPT)]),
                        "/dev/null",
                    ]
                proc = subprocess.Popen(
                    pty_cmd,
                    cwd=self.work,
                    stdin=subprocess.PIPE,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    env=env,
                    text=True,
                )
                started = time.monotonic()
                try:
                    time.sleep(1.0)
                    try:
                        proc.stdin.write("hello\n")
                        proc.stdin.flush()
                    except (BrokenPipeError, OSError):
                        # The guard may have exited already; the log
                        # assertion below is the verdict either way.
                        pass
                    proc.wait(timeout=20)
                    elapsed = time.monotonic() - started
                    output = proc.stdout.read() + proc.stderr.read()
                finally:
                    if proc.poll() is None:
                        proc.kill()
                        proc.wait()
                    if proc.stdin and not proc.stdin.closed:
                        proc.stdin.close()
                self.assertEqual(proc.returncode, 1, output)
                self.assertIn("tty-answer:hello", log.read_text())
                self.assertNotIn("did not finish within", output)
                self.assertLess(
                    elapsed, 5, f"the guard hit the bound ({elapsed:.1f}s)"
                )

    def test_a_helper_that_ignores_term_is_killed_at_the_bound(self) -> None:
        # A helper, and the git that runs it, can ignore TERM. Only the KILL
        # escalation ends them at the bound: delete it and this case fails.
        real_git = shutil.which("git")
        self.assertIsNotNone(real_git)
        bin_dir = self.root / "bin"
        bin_dir.mkdir()
        wrapper = bin_dir / "git"
        wrapper.write_text(
            "#!/usr/bin/env bash\n"
            # The ignored disposition survives exec, so the fetch's git and
            # everything it starts ignore TERM.
            "trap '' TERM\n"
            f'exec {shlex.quote(str(real_git))} "$@"\n'
        )
        wrapper.chmod(0o755)
        stub = self.root / "ssh"
        stub.write_text(
            "#!/usr/bin/env bash\n"
            "trap '' TERM\n"
            "sleep 45\n"
            "exit 255\n"
        )
        stub.chmod(0o755)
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
            GIT_SSH_COMMAND=str(stub),
            FORGE_FETCH_BOUND="5",
        )
        for bash in self.bashes():
            with self.subTest(bash=bash):
                started = time.monotonic()
                result = self.guard(env=env, timeout=30, bash=bash)
                elapsed = time.monotonic() - started
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertIn(
                    "[ERROR] fetching origin/main did not finish within 5s",
                    result.stderr,
                )
                self.assertLessEqual(
                    elapsed, 15, f"the kill did not end the fetch ({elapsed:.1f}s)"
                )

    def test_a_term_ignoring_helper_of_a_dead_root_is_killed(self) -> None:
        # git dies on TERM; a child that ignored it reparents, so a walk
        # rooted at git can no longer see it. The pids seen while the root
        # was alive are what the KILL pass must use.
        bin_dir = self.root / "bin"
        bin_dir.mkdir()
        pidfile = self.root / "helper.pid"
        stub = bin_dir / "ssh"
        stub.write_text(
            "#!/bin/bash\n"
            "trap '' TERM\n"
            f"echo $$ > {shlex.quote(str(pidfile))}\n"
            "sleep 45\n"
            "exit 255\n"
        )
        stub.chmod(0o755)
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
            GIT_SSH_COMMAND=str(stub),
            # The stub must be up before the bound can be the verdict, so
            # this case gets twice the headroom.
            FORGE_FETCH_BOUND="10",
        )
        # The guard's stderr goes to a file, so a regression fails on the named
        # assertion rather than on a pipe a surviving helper holds open.
        for index, bash in enumerate(self.bashes()):
            with self.subTest(bash=bash):
                rc = 1
                errfile = self.root / f"guard-{index}.err"
                for _attempt in range(2):
                    pidfile.unlink(missing_ok=True)
                    started = time.monotonic()
                    with errfile.open("w") as err:
                        proc = subprocess.Popen(
                            [bash, str(SCRIPT)],
                            cwd=self.work,
                            stdin=subprocess.DEVNULL,
                            stdout=subprocess.DEVNULL,
                            stderr=err,
                            env=env,
                        )
                        try:
                            rc = proc.wait(timeout=20)
                        finally:
                            if proc.poll() is None:
                                proc.kill()
                                proc.wait()
                    elapsed = time.monotonic() - started
                    stderr_text = errfile.read_text()
                    if pidfile.exists():
                        break
                # The bound must be proven enforced before a missing helper
                # can be a skip: only then is the missing pid the one thing
                # left unexplained.
                self.assertEqual(rc, 1, stderr_text)
                self.assertIn("did not finish within 10s", stderr_text)
                self.assertGreaterEqual(
                    elapsed, 8, f"the bound was not waited ({elapsed:.1f}s)"
                )
                self.assertLessEqual(
                    elapsed,
                    16,
                    f"the caller waited past the bound ({elapsed:.1f}s)",
                )
                if not pidfile.exists():
                    self.skipTest("the ssh helper did not start under load")
                helper = int(pidfile.read_text().strip())
                try:
                    for _ in range(40):
                        try:
                            os.kill(helper, 0)
                        except ProcessLookupError:
                            break
                        time.sleep(0.05)
                    else:
                        self.fail(f"the helper outlived the dead root ({helper})")
                finally:
                    if helper > 0:
                        try:
                            os.kill(helper, signal.SIGKILL)
                        except ProcessLookupError:
                            pass

    def test_a_late_fork_of_a_seen_helper_is_killed(self) -> None:
        # A seen helper forks a TERM-ignoring child during the take-down's
        # grace, after the last tree walk. Only walking under the helper's
        # pid before killing it reaches that child; a plain kill loses it.
        real_git = shutil.which("git")
        self.assertIsNotNone(real_git)
        run(
            self.work,
            "remote",
            "set-url",
            "origin",
            "ssh://example.invalid/repo.git",
        )
        for index, bash in enumerate(self.bashes()):
            with self.subTest(bash=bash):
                bin_dir = self.root / f"bin-{index}"
                bin_dir.mkdir()
                helper_pidfile = self.root / f"helper-{index}.pid"
                wrapper_pidfile = self.root / f"wrapper-{index}.pid"
                child_pidfile = self.root / f"child-{index}.pid"
                ready = self.root / f"ready-{index}"
                late = self.root / f"late-{index}"
                grace = self.root / f"grace-{index}"
                hit = self.root / f"shim-hit-{index}"
                fifo = self.root / f"hold-{index}.fifo"
                os.mkfifo(fifo)
                self.install_sleep_shim(bin_dir, hit=hit)
                helper = self.root / f"helper-{index}.sh"
                helper.write_text(
                    "#!/bin/bash\n"
                    # The fork waits for the grace, which the take-down's
                    # 0.25 s settle creates only after its re-walk has
                    # ended, so no walk can see the child.
                    "trap 'start=$SECONDS; while [ ! -e "
                    + shlex.quote(str(grace))
                    + " ] && [ $((SECONDS - start)) -lt 15 ]; do /bin/sleep 0.01; done; ( trap \"\" TERM; exec sleep 45 ) </dev/null >/dev/null 2>&1 & echo $! > "
                    + str(child_pidfile)
                    + "; touch "
                    + shlex.quote(str(late))
                    + "' TERM\n"
                    f"exec 4<> {shlex.quote(str(fifo))}\n"
                    f"touch {shlex.quote(str(ready))}\n"
                    "while :; do read -r x <&4; done\n"
                )
                helper.chmod(0o755)
                wrapper = bin_dir / "git"
                wrapper.write_text(
                    "#!/bin/bash\n"
                    'for arg in "$@"; do\n'
                    '    if [ "$arg" = "fetch" ]; then\n'
                    f"        exec 3<> {shlex.quote(str(fifo))}\n"
                    f"        echo $$ > {shlex.quote(str(wrapper_pidfile))}\n"
                    # The root forks the helper on its own TERM and outlives
                    # the re-walk (0.4 s) so the walk sees the helper.
                    "        trap 'if [ ! -s "
                    + str(helper_pidfile)
                    + " ]; then "
                    + shlex.quote(str(helper))
                    + " </dev/null >/dev/null 2>&1 & echo $! > "
                    + str(helper_pidfile)
                    + "; fi; sleep 10; exit 1' TERM\n"
                    "        while :; do read -r x <&3; done\n"
                    "    fi\n"
                    "done\n"
                    f'exec {shlex.quote(str(real_git))} "$@"\n'
                )
                wrapper.chmod(0o755)
                env = self.env_clean(
                    os.pathsep.join(
                        [str(bin_dir), os.environ.get("PATH", "/usr/bin:/bin")]
                    ),
                    FORGE_FETCH_BOUND="5",
                    FORGE_TEST_READY=str(ready),
                    FORGE_TEST_LATE=str(late),
                    FORGE_TEST_GRACE=str(grace),
                )

                def kill_file(path: Path) -> None:
                    if path.exists():
                        try:
                            os.kill(
                                int(path.read_text().strip()), signal.SIGKILL
                            )
                        except (ProcessLookupError, ValueError):
                            pass

                started_ok = False
                for _attempt in range(2):
                    for path in (
                        helper_pidfile,
                        child_pidfile,
                        ready,
                        late,
                        grace,
                        hit,
                        Path(str(hit) + ".late"),
                    ):
                        path.unlink(missing_ok=True)
                    try:
                        result = self.guard(env=env, timeout=60, bash=bash)
                    except subprocess.TimeoutExpired:
                        result = None
                        continue
                    for _ in range(200):
                        if (
                            helper_pidfile.exists()
                            and helper_pidfile.read_text().strip()
                        ):
                            break
                        time.sleep(0.05)
                    if helper_pidfile.exists():
                        started_ok = True
                        break
                # The bound must be proven enforced before a missing helper
                # can be a skip: only then is the missing pid the one thing
                # left unexplained.
                if result is None:
                    self.fail("the late-fork guard never finished")
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertIn("did not finish within 5s", result.stderr)
                if not started_ok:
                    self.skipTest("the seen helper did not start under load")
                try:
                    hit_file = Path(str(hit) + ".late")
                    self.assertTrue(
                        hit.exists(), "the shim never met the first settle"
                    )
                    self.assertTrue(
                        hit_file.exists(), "the shim never met the grace"
                    )
                    for _ in range(100):
                        if (
                            helper_pidfile.exists()
                            and helper_pidfile.read_text().strip()
                        ):
                            break
                        time.sleep(0.05)
                    self.assertTrue(
                        helper_pidfile.exists(),
                        "the fetch root never forked the helper",
                    )
                    for _ in range(200):
                        if (
                            child_pidfile.exists()
                            and child_pidfile.read_text().strip()
                        ):
                            break
                        time.sleep(0.05)
                    self.assertTrue(
                        child_pidfile.exists(), "the helper never forked its child"
                    )
                    child = int(child_pidfile.read_text().strip())
                    for _ in range(60):
                        try:
                            os.kill(child, 0)
                        except ProcessLookupError:
                            break
                        time.sleep(0.05)
                    else:
                        self.fail(
                            f"the late fork outlived the take-down ({child})"
                        )
                finally:
                    kill_file(child_pidfile)
                    kill_file(helper_pidfile)
                    kill_file(wrapper_pidfile)

    def test_a_helper_forked_on_the_root_signal_is_taken_down(self) -> None:
        # The take-down walks the tree, then signals the root. A helper
        # forked in that window (here, on the root's own TERM) must be
        # TERMed by the re-walk: the helper records the TERM, and the KILL
        # pass ends it afterwards.
        real_git = shutil.which("git")
        self.assertIsNotNone(real_git)
        bin_dir = self.root / "bin"
        bin_dir.mkdir()
        helper_file = self.root / "helper.pid"
        wrapper_pidfile = self.root / "wrapper.pid"
        term_marker = self.root / "term.marker"
        ready = self.root / "ready"
        hit = self.root / "shim-hit"
        fifo = self.root / "hold.fifo"
        os.mkfifo(fifo)
        self.install_sleep_shim(bin_dir, hit=hit)
        wrapper = bin_dir / "git"
        wrapper.write_text(
            "#!/bin/bash\n"
            'for arg in "$@"; do\n'
            '    if [ "$arg" = "fetch" ]; then\n'
            f"        exec 3<> {shlex.quote(str(fifo))}\n"
            f"        echo $$ > {shlex.quote(str(wrapper_pidfile))}\n"
            # The helper is a fork of this shell running a compound command,
            # so it installs its TERM trap within microseconds of the fork
            # rather than after an exec; it says ready once the trap is in,
            # and holds on a fifo read so its pid set never churns.
            "        trap 'if [ ! -s "
            + str(helper_file)
            + ' ]; then ( trap "echo term >> '
            + str(term_marker)
            + '" TERM; exec 4<> '
            + shlex.quote(str(fifo))
            + "; touch "
            + shlex.quote(str(ready))
            + " ; while :; do read -r x <&4; done ) </dev/null >/dev/null 2>&1 & echo $! > "
            + str(helper_file)
            + "; fi' TERM\n"
            "        while :; do read -r x <&3; done\n"
            "    fi\n"
            "done\n"
            f'exec {shlex.quote(str(real_git))} "$@"\n'
        )
        wrapper.chmod(0o755)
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
            FORGE_FETCH_BOUND="5",
            FORGE_TEST_READY=str(ready),
        )
        # The take-down's re-walks are bounded but stretch under load, so the
        # case gets generous room; it normally ends in about five seconds per bash
        # (about eleven across both).
        for bash in self.bashes():
            with self.subTest(bash=bash):
                helper_file.unlink(missing_ok=True)
                wrapper_pidfile.unlink(missing_ok=True)
                term_marker.unlink(missing_ok=True)
                ready.unlink(missing_ok=True)
                hit.unlink(missing_ok=True)
                helper = None
                try:
                    result = self.guard(env=env, timeout=60, bash=bash)
                    self.assertEqual(result.returncode, 1, result.stderr)
                    self.assertTrue(
                        hit.exists(), "the shim never met the settle"
                    )
                    self.assertTrue(
                        helper_file.exists(), "the fetch root never forked on TERM"
                    )
                    self.assertTrue(
                        term_marker.exists(),
                        "the forked helper was never TERMed by the re-walk",
                    )
                    helper = int(helper_file.read_text().strip())
                    for _ in range(40):
                        try:
                            os.kill(helper, 0)
                        except ProcessLookupError:
                            break
                        time.sleep(0.05)
                    else:
                        self.fail(
                            f"the helper forked on the root's TERM survived "
                            f"({helper})"
                        )
                finally:
                    if helper is not None:
                        try:
                            os.kill(helper, signal.SIGKILL)
                        except ProcessLookupError:
                            pass
                    elif helper_file.exists():
                        # A failure before the helper's pid was read must not
                        # leave the forked helper behind.
                        try:
                            os.kill(
                                int(helper_file.read_text().strip()),
                                signal.SIGKILL,
                            )
                        except (ProcessLookupError, ValueError):
                            pass
                    if wrapper_pidfile.exists():
                        try:
                            os.kill(
                                int(wrapper_pidfile.read_text().strip()),
                                signal.SIGKILL,
                            )
                        except (ProcessLookupError, ValueError):
                            pass

    def test_a_tmpdir_that_vanishes_mid_run_still_bounds(self) -> None:
        # The marker is written at fire time; if its directory vanishes
        # mid-run the write fails, and the watchdog's exit status must still
        # report the stop rather than leaving the bound unenforced.
        tmpdir = self.root / "live-tmp"
        tmpdir.mkdir()
        bin_dir = self.root / "bin"
        bin_dir.mkdir()
        stub = bin_dir / "ssh"
        stub_pid = self.root / "stub.pid"
        stub.write_text(
            "#!/bin/bash\n"
            "exec 2>/dev/null\n"
            f"echo $$ > {shlex.quote(str(stub_pid))}\n"
            "exec sleep 45\n"
        )
        stub.chmod(0o755)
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
            GIT_SSH_COMMAND=str(stub),
            FORGE_FETCH_BOUND="5",
            TMPDIR=str(tmpdir),
        )
        errfile = self.root / "guard.err"
        started = time.monotonic()
        with errfile.open("w") as err:
            proc = subprocess.Popen(
                ["bash", str(SCRIPT)],
                cwd=self.work,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.DEVNULL,
                stderr=err,
                env=env,
            )
            try:
                # The marker must exist under the live TMPDIR before it is
                # removed; a guard that quietly fell back to /tmp would
                # otherwise pass without ever exercising the exit-2 path.
                for _ in range(200):
                    if list(tmpdir.glob("forge-fetch-stop.*")):
                        break
                    time.sleep(0.05)
                self.assertTrue(
                    list(tmpdir.glob("forge-fetch-stop.*")),
                    "the marker was never created under TMPDIR",
                )
                shutil.rmtree(tmpdir)
                rc = proc.wait(timeout=20)
            finally:
                if proc.poll() is None:
                    proc.kill()
                    proc.wait()
        elapsed = time.monotonic() - started
        try:
            self.assertEqual(rc, 1, errfile.read_text())
            self.assertIn("did not finish within 5s", errfile.read_text())
            self.assertLessEqual(
                elapsed, 12, f"the bound did not fire ({elapsed:.1f}s)"
            )
        finally:
            if stub_pid.exists():
                try:
                    os.kill(int(stub_pid.read_text().strip()), signal.SIGKILL)
                except (ProcessLookupError, ValueError):
                    pass

    def test_a_marker_removed_in_the_grace_still_reports_the_stop(self) -> None:
        # The parent must take the stop from the watchdog's status: a marker
        # written at the fire and removed during the take-down would
        # otherwise read as a generic fetch failure.
        tmpdir = self.root / "live-tmp"
        tmpdir.mkdir()
        bin_dir = self.root / "bin"
        bin_dir.mkdir()
        stub = bin_dir / "ssh"
        stub_pid = self.root / "stub.pid"
        stub.write_text(
            "#!/bin/bash\n"
            "exec 2>/dev/null\n"
            f"echo $$ > {shlex.quote(str(stub_pid))}\n"
            "exec sleep 45\n"
        )
        stub.chmod(0o755)
        hit = self.root / "shim-hit"
        drop_hit = self.root / "drop-hit"
        self.install_sleep_shim(bin_dir, hit=hit)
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
            GIT_SSH_COMMAND=str(stub),
            FORGE_FETCH_BOUND="10",
            TMPDIR=str(tmpdir),
            FORGE_TEST_DROP_MARKER="1",
            FORGE_TEST_DROP_HIT=str(drop_hit),
        )
        try:
            result = self.guard(env=env, timeout=30)
            self.assertEqual(result.returncode, 1, result.stderr)
            self.assertIn(
                "[ERROR] fetching origin/main did not finish within 10s",
                result.stderr,
            )
            self.assertNotIn("git's line above says why", result.stderr)
            self.assertTrue(
                Path(str(hit) + ".late").exists(),
                "the shim never met the grace",
            )
            self.assertTrue(
                drop_hit.exists(), "the marker glob never matched"
            )
        finally:
            if stub_pid.exists():
                try:
                    os.kill(int(stub_pid.read_text().strip()), signal.SIGKILL)
                except (ProcessLookupError, ValueError):
                    pass

    def test_an_unusable_tmpdir_falls_back_for_the_marker(self) -> None:
        # A bad TMPDIR must not block the fetch with mktemp's own message;
        # the marker falls back to /tmp and the bound still works.
        bin_dir = self.root / "bin"
        bin_dir.mkdir()
        stub = bin_dir / "ssh"
        stub.write_text("#!/bin/bash\n" "sleep 45\n" "exit 255\n")
        stub.chmod(0o755)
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
            GIT_SSH_COMMAND=str(stub),
            FORGE_FETCH_BOUND="5",
            TMPDIR=str(self.root / "no-such-dir"),
        )
        started = time.monotonic()
        result = self.guard(env=env, timeout=20)
        elapsed = time.monotonic() - started
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("did not finish within 5s", result.stderr)
        self.assertLessEqual(
            elapsed, 10, f"the caller waited past the bound ({elapsed:.1f}s)"
        )

    def test_a_path_without_pgrep_or_awk_is_named(self) -> None:
        # With neither lookup the walk cannot see children at all; the guard
        # says so instead of silently degrading to killing the root alone.
        # Both halves count: no ps, and no awk.
        run(
            self.work,
            "remote",
            "set-url",
            "origin",
            "ssh://example.invalid/repo.git",
        )
        for index, tools in enumerate(
            (
                ("git", "mktemp", "rm", "sleep", "ps", "bash"),
                ("git", "mktemp", "rm", "sleep", "awk", "bash"),
            )
        ):
            with self.subTest(tools=tools):
                bin_dir = self.root / f"limited-bin-{index}"
                bin_dir.mkdir()
                for tool in tools:
                    target = shutil.which(tool)
                    self.assertIsNotNone(target, tool)
                    os.symlink(str(target), bin_dir / tool)
                stub = self.root / f"ssh-{index}"
                stub_pid = self.root / f"stub-{index}.pid"
                stub.write_text(
                    "#!/bin/bash\n"
                    # Stderr detached, so the caller's pipes close with the
                    # guard; stdout is git's protocol channel and stays open.
                    # The sleep is exec'd so the recorded pid is the only
                    # process to clean up.
                    "exec 2>/dev/null\n"
                    f"echo $$ > {shlex.quote(str(stub_pid))}\n"
                    "exec sleep 45\n"
                )
                stub.chmod(0o755)
                env = {
                    "PATH": str(bin_dir),
                    "HOME": str(self.home),
                    "GIT_CONFIG_GLOBAL": os.devnull,
                    "GIT_CONFIG_NOSYSTEM": "1",
                    "GIT_SSH_COMMAND": str(stub),
                    "FORGE_FETCH_BOUND": "5",
                }
                try:
                    result = self.guard(
                        env=env, timeout=20, bash=str(bin_dir / "bash")
                    )
                    self.assertEqual(result.returncode, 1, result.stderr)
                    self.assertIn("cannot walk its children", result.stderr)
                    self.assertIn("did not finish within 5s", result.stderr)
                finally:
                    if stub_pid.exists():
                        try:
                            os.kill(
                                int(stub_pid.read_text().strip()), signal.SIGKILL
                            )
                        except (ProcessLookupError, ValueError):
                            pass

    def test_the_tree_kill_survives_a_path_without_pgrep(self) -> None:
        # A PATH without pgrep used to degrade the walk to the root alone,
        # leaving the helper holding the caller's pipes. ps and awk are the
        # fallback, and the caller's bound is the assertion.
        bin_dir = self.root / "limited-bin"
        bin_dir.mkdir()
        for tool in ("git", "mktemp", "rm", "sleep", "ps", "awk", "bash"):
            target = shutil.which(tool)
            self.assertIsNotNone(target, tool)
            os.symlink(str(target), bin_dir / tool)
        stub = self.root / "ssh"
        stub.write_text("#!/bin/bash\n" "sleep 45\n" "exit 255\n")
        stub.chmod(0o755)
        run(
            self.work,
            "remote",
            "set-url",
            "origin",
            "ssh://example.invalid/repo.git",
        )
        env = {
            "PATH": str(bin_dir),
            "HOME": str(self.home),
            "GIT_CONFIG_GLOBAL": os.devnull,
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_SSH_COMMAND": str(stub),
            "FORGE_FETCH_BOUND": "5",
        }
        started = time.monotonic()
        result = self.guard(env=env, timeout=20, bash=str(bin_dir / "bash"))
        elapsed = time.monotonic() - started
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("did not finish within 5s", result.stderr)
        self.assertLessEqual(
            elapsed, 10, f"the caller waited past the bound ({elapsed:.1f}s)"
        )

    def test_a_detached_helper_is_the_known_residual(self) -> None:
        # Pins the limits the guard's comment states: a helper that detaches
        # itself (a double fork here), and a helper the root forks on its TERM
        # and then outlives the root, both leave the tree before any walk sees
        # them and survive. These assert the residual so a later claim that no
        # helper can survive is contradicted by a case, not by prose. The
        # survivors are killed by pid at the end.
        real_git = shutil.which("git")
        self.assertIsNotNone(real_git)
        run(
            self.work,
            "remote",
            "set-url",
            "origin",
            "ssh://example.invalid/repo.git",
        )

        def kill_file(path: Path) -> None:
            if path.exists():
                try:
                    os.kill(int(path.read_text().strip()), signal.SIGKILL)
                except (ProcessLookupError, ValueError):
                    pass

        with self.subTest(case="self-detached"):
            bin_dir = self.root / "bin-detached"
            bin_dir.mkdir()
            pidfile = self.root / "detached.pid"
            stub = bin_dir / "ssh"
            stub.write_text(
                "#!/bin/bash\n"
                f"( ( sleep 45 </dev/null >/dev/null 2>&1 & echo $! > {shlex.quote(str(pidfile))} ) & )\n"
                "sleep 60\n"
                "exit 255\n"
            )
            stub.chmod(0o755)
            env = self.env_clean(
                os.pathsep.join(
                    [str(bin_dir), os.environ.get("PATH", "/usr/bin:/bin")]
                ),
                GIT_SSH_COMMAND=str(stub),
                # This is the case that red repeatedly at five seconds under
                # load, hence the doubled headroom.
                FORGE_FETCH_BOUND="10",
            )
            result = self.guard(env=env, timeout=30)
            self.assertEqual(result.returncode, 1, f"self-detached: {result.stderr}")
            self.assertTrue(
                pidfile.exists(), "self-detached: the stub never forked the sleeper"
            )
            detached = int(pidfile.read_text().strip())
            try:
                self.assertTrue(
                    alive_pid(detached),
                    "self-detached: the detached sleeper died: if the guard now reaches detached "
                    "processes, the residual note and this case must be updated",
                )
            finally:
                kill_file(pidfile)

        with self.subTest(case="forked-on-term"):
            bin_dir = self.root / "bin-forked"
            bin_dir.mkdir()
            helper_pidfile = self.root / "helper.pid"
            wrapper_pidfile = self.root / "wrapper.pid"
            root_fifo = self.root / "root.fifo"
            os.mkfifo(root_fifo)
            helper = self.root / "helper.sh"
            helper.write_text(
                "#!/bin/bash\n"
                "echo $$ > " + str(helper_pidfile) + "\n"
                f"exec 3<> {shlex.quote(str(root_fifo))}\n"
                "while :; do read -r x <&3; done\n"
            )
            helper.chmod(0o755)
            wrapper = bin_dir / "git"
            wrapper.write_text(
                "#!/bin/bash\n"
                'for arg in "$@"; do\n'
                '    if [ "$arg" = "fetch" ]; then\n'
                f"        exec 3<> {shlex.quote(str(root_fifo))}\n"
                f"        echo $$ > {shlex.quote(str(wrapper_pidfile))}\n"
                # The root forks the helper on its own TERM and dies at once (a
                # signal, so no exit path can delay the reparenting), leaving the
                # helper outside the tree the re-walk is rooted at.
                "        trap '"
                + shlex.quote(str(helper))
                + " </dev/null >/dev/null 2>&1 & kill -KILL $$' TERM\n"
                "        while :; do read -r x <&3; done\n"
                "    fi\n"
                "done\n"
                f'exec {shlex.quote(str(real_git))} "$@"\n'
            )
            wrapper.chmod(0o755)
            env = self.env_clean(
                os.pathsep.join(
                    [str(bin_dir), os.environ.get("PATH", "/usr/bin:/bin")]
                ),
                # The helper must be forked before the bound can be the verdict,
                # so this case gets the same headroom as the ssh-start cases.
                FORGE_FETCH_BOUND="10",
            )

            for bash in self.bashes():
                with self.subTest(case="forked-on-term", bash=bash):
                    helper_pidfile.unlink(missing_ok=True)
                    wrapper_pidfile.unlink(missing_ok=True)
                    try:
                        result = self.guard(env=env, timeout=60, bash=bash)
                        self.assertEqual(
                            result.returncode, 1, f"forked-on-term/{bash}: {result.stderr}"
                        )
                        for _ in range(100):
                            if helper_pidfile.exists():
                                break
                            time.sleep(0.05)
                        self.assertTrue(
                            helper_pidfile.exists(),
                            f"forked-on-term/{bash}: the fetch root never forked the helper",
                        )
                        helper = int(helper_pidfile.read_text().strip())
                        self.assertTrue(
                            alive_pid(helper),
                            f"forked-on-term/{bash}: the fork during the take-down died: if the "
                            "guard now reaches it, the residual note and this case must be "
                            "updated",
                        )
                    finally:
                        kill_file(helper_pidfile)
                        kill_file(wrapper_pidfile)

    def test_a_signalled_guard_stops_the_fetch(self) -> None:
        # A supervisor or Ctrl-C ends the guard; the fetch it started must go
        # with it, not outlive the only loop that bounded it.
        bin_dir = self.root / "bin"
        bin_dir.mkdir()
        pidfile = self.root / "ssh.pid"
        hanging = bin_dir / "ssh"
        hanging.write_text(
            "#!/usr/bin/env bash\n"
            f"echo $$ > {shlex.quote(str(pidfile))}\n"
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
        for bash in self.bashes():
            with self.subTest(bash=bash):
                pidfile.unlink(missing_ok=True)
                proc = subprocess.Popen(
                    [bash, str(SCRIPT)],
                    cwd=self.work,
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                    env=env,
                )
                helper_pid = None
                try:
                    for _ in range(100):
                        if pidfile.exists() and pidfile.read_text().strip():
                            break
                        time.sleep(0.1)
                    else:
                        self.fail("the ssh helper never started")
                    helper_pid = int(pidfile.read_text().strip())
                    proc.send_signal(signal.SIGTERM)
                    proc.wait(timeout=30)
                    for _ in range(40):
                        try:
                            os.kill(helper_pid, 0)
                        except ProcessLookupError:
                            break
                        time.sleep(0.05)
                    else:
                        self.fail(f"the ssh helper {helper_pid} outlived the guard")
                finally:
                    if proc.poll() is None:
                        proc.kill()
                        proc.wait()
                    if helper_pid is not None:
                        try:
                            os.kill(helper_pid, signal.SIGKILL)
                        except ProcessLookupError:
                            pass

    def test_a_configured_core_askpass_is_still_consulted(self) -> None:
        # The guard closes the terminal prompt path only; core.askPass is
        # git's own configuration and is deliberately left alone.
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
            marker = self.root / "askpass.ran"
            logger = self.root / "askpass-logger"
            logger.write_text("#!/bin/bash\n" f"echo ran >> {marker}\n" "exit 1\n")
            logger.chmod(0o755)
            run(self.work, "config", "core.askPass", str(logger))
            consulted = self.guard(
                env=self.env_clean(os.environ.get("PATH", "/usr/bin:/bin")),
                timeout=20,
            )
            run(self.work, "config", "--unset", "core.askPass")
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
        self.assertEqual(consulted.returncode, 1, consulted.stderr)
        self.assertTrue(marker.exists(), "the configured core.askPass never ran")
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
            f"printf 'SSH_ASKPASS=%s\\n' \"${{SSH_ASKPASS-<unset>}}\" >> {shlex.quote(str(log))}\n"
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

        # Case C: GIT_SSH is the user's own - left alone and used. The
        # askpass path is still closed: SSH_ASKPASS set in the environment is
        # gone by the time the helper runs.
        recorded = run_case(
            {
                "GIT_SSH": str(fake_user_ssh),
                "SSH_ASKPASS": "/nonexistent/askpass-marker",
            }
        )
        self.assertIn("--forge-user-ssh", recorded)
        self.assertIn("SSH_ASKPASS=<unset>", recorded)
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

        # Case E: a whitespace-only core.sshCommand counts as no command (the
        # ssh_is_forges rule; git would fail to run it), so forge's command
        # applies - and an empty value is the same case.
        for empty_ish in ("   ", ""):
            run(self.work, "config", "core.sshCommand", empty_ish)
            recorded = run_case({})
            for flag in forge_flags:
                self.assertIn(flag, recorded)

        # Case F: a set-but-empty GIT_SSH or GIT_SSH_COMMAND is the user's
        # spelling, not an unset one: forge installs nothing, so its ssh never
        # runs and git fails on the empty command itself.
        for name in ("GIT_SSH_COMMAND", "GIT_SSH"):
            log.write_text("")
            result = self.guard(env=clean_env({name: ""}))
            self.assertEqual(result.returncode, 1, result.stderr)
            self.assertIn("[ERROR] fetching origin/main", result.stderr)
            self.assertFalse(
                log.read_text().strip(),
                f"forge's ssh ran although {name} was set empty",
            )

    def test_a_core_ssh_probe_failure_is_named(self) -> None:
        # A config read that fails with anything but "no such key" leaves
        # forge's ssh bounds off; silence would hide that, so the guard says
        # so and still never overwrites a command it could not read.
        real_git = shutil.which("git")
        self.assertIsNotNone(real_git)
        bin_dir = self.root / "bin"
        bin_dir.mkdir()
        wrapper = bin_dir / "git"
        wrapper.write_text(
            "#!/usr/bin/env bash\n"
            'for arg in "$@"; do\n'
            '    if [ "$arg" = "core.sshCommand" ]; then\n'
            "        exit 2\n"
            "    fi\n"
            "done\n"
            f'exec {shlex.quote(str(real_git))} "$@"\n'
        )
        wrapper.chmod(0o755)
        result = self.guard(
            env=self.env_clean(
                os.pathsep.join(
                    [str(bin_dir), os.environ.get("PATH", "/usr/bin:/bin")]
                )
            )
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("core.sshCommand", result.stderr)
        self.assertIn("ssh bounds are not applied", result.stderr)


    def test_the_network_bounds_match_the_rust_children(self) -> None:
        # The shell mirrors the bounds forge's own network git children use
        # (git_command.rs, which the header comment names). A change on the
        # Rust side must not leave the release fetch on the old numbers.
        # Doc lines are prose about the values, not the values: a code-only
        # change must move what is compared, so the /// lines are dropped.
        rust = "\n".join(
            line
            for line in (
                SCRIPT.parent.parent / "crates/forge-env/src/git_command.rs"
            )
            .read_text()
            .splitlines()
            if not line.lstrip().startswith("///")
        )
        shell = SCRIPT.read_text()

        def rust_value(pattern: str) -> str:
            match = re.search(pattern, rust)
            self.assertIsNotNone(match, f"git_command.rs no longer matches {pattern}")
            return match.group(1)

        low_speed_limit = rust_value(r"http\.lowSpeedLimit=(\d+)")
        self.assertIn(f"http.lowSpeedLimit={low_speed_limit}", shell)
        low_speed_time = rust_value(r"http\.lowSpeedTime=(\d+)")
        self.assertIn(f"http.lowSpeedTime={low_speed_time}", shell)
        # The backstop's own default: fourteen test methods set
        # FORGE_FETCH_BOUND (thirteen process cases and the validation case)
        # and the slow-fetch case runs under it, so this is the only place
        # 300 is pinned.
        self.assertIn("${FORGE_FETCH_BOUND:-300}", shell)
        self.assertIn("BatchMode=yes", rust)
        self.assertIn("BatchMode=yes", shell)
        for option in ("ConnectTimeout", "ServerAliveInterval", "ServerAliveCountMax"):
            value = rust_value(rf"{option}=(\d+)")
            self.assertIn(f"-o {option}={value}", shell)


if __name__ == "__main__":
    unittest.main(verbosity=2)
