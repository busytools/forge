#!/usr/bin/env python3
"""Tests for the release recipes' shared ssh guard and GIT_SSH_COMMAND. Run:
python3 scripts/test_release_ssh.py

release-guards, release-push-guard and publish reach origin over ssh through
one shared definition in the justfile: the agent-socket default guard and the
pinned ssh command, with GIT_TERMINAL_PROMPT=0 and BatchMode=yes at every
remote call so a credential or host-key prompt fails fast. These tests render
the recipes without executing them (`just --dry-run`), execute the guard
itself in a temporary HOME, and count the non-comment definitions so a hand
edit cannot drift the call sites apart again.

Stdlib only, like the other script tests.
"""

import socket
import subprocess
import tempfile
import unittest
from pathlib import Path

JUSTFILE = Path(__file__).resolve().parent.parent / "justfile"

REMOTE_CALL = "git -c http.lowSpeedLimit=1 -c http.lowSpeedTime=30"
REMOTE_CALLS = {
    "release-guards": 2,
    "release-push-guard": 1,
    "publish": 4,
}
GUARD_NAME = "release_ssh_agent_guard"
SSH_NAME = "release_ssh_command"
BASE_SSH_COMMAND = (
    'ssh -F /dev/null -o UserKnownHostsFile="$HOME/.ssh/known_hosts" '
    "-o GlobalKnownHostsFile=/etc/ssh/ssh_known_hosts "
    "-o StrictHostKeyChecking=yes -o IdentitiesOnly=yes "
    '-o IdentityFile="$HOME/.ssh/id_ed25519_github" '
    '-o IdentityFile="$HOME/.ssh/id_ed25519_github_mini" '
    "-o BatchMode=yes -o ConnectTimeout=15 -o ServerAliveInterval=15 "
    "-o ServerAliveCountMax=2"
)


def run_just(*args: str, cwd: Path) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [
            "just",
            "--justfile",
            str(JUSTFILE),
            "--working-directory",
            str(cwd),
            *args,
        ],
        capture_output=True,
        text=True,
    )


class ReleaseSshTest(unittest.TestCase):
    def setUp(self) -> None:
        # /tmp keeps the unix socket path short enough for macOS's 104-byte
        # sockaddr limit.
        scratch = tempfile.TemporaryDirectory(dir="/tmp", prefix="release-ssh-")
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.home = self.root / "home"
        self.ssh_dir = self.home / ".ssh"
        self.ssh_dir.mkdir(parents=True)
        self.socket_path = self.ssh_dir / "agent.sock"

        self.guard_text = self.evaluate(GUARD_NAME)
        self.ssh_command_text = self.evaluate(SSH_NAME)

    def evaluate(self, name: str) -> str:
        result = run_just("--evaluate", name, cwd=self.root)
        self.assertEqual(result.returncode, 0, result.stderr)
        return result.stdout.strip()

    def dry_run(self, recipe: str) -> str:
        result = run_just("--dry-run", recipe, "9.9.9", cwd=self.root)
        self.assertEqual(result.returncode, 0, result.stderr)
        return result.stdout + result.stderr

    def test_every_release_remote_call_uses_the_shared_guard_and_flags(self) -> None:
        remote_env = (
            f"GIT_TERMINAL_PROMPT=0 GIT_SSH_COMMAND='{self.ssh_command_text}'"
        )
        self.assertEqual(self.evaluate("release_git_remote"), remote_env)
        for recipe, expected in REMOTE_CALLS.items():
            with self.subTest(recipe=recipe):
                script = self.dry_run(recipe)
                lines = script.splitlines()
                calls = [
                    index
                    for index, line in enumerate(lines)
                    if REMOTE_CALL in line
                ]
                self.assertEqual(
                    len(calls),
                    expected,
                    f"{recipe}: expected {expected} remote git calls, rendered {len(calls)}",
                )
                shebang = bool(lines and lines[0].startswith("#!"))
                if shebang:
                    syntax = subprocess.run(
                        ["bash", "-n"],
                        input=script,
                        capture_output=True,
                        text=True,
                    )
                    self.assertEqual(syntax.returncode, 0, syntax.stderr)
                guard_lines = [
                    index
                    for index, line in enumerate(lines)
                    if line.strip() == self.guard_text
                ]
                for index in calls:
                    line = lines[index]
                    self.assertIn(f"{remote_env} git ", line)
                    self.assertIn("-o BatchMode=yes", line)
                    # just runs each inline recipe line in its own sh -cu, so
                    # every inline call needs its own guard; the shebang
                    # recipes run one script and the guard line precedes the
                    # first remote call.
                    if shebang:
                        guarded = any(position < index for position in guard_lines)
                    else:
                        syntax = subprocess.run(
                            ["sh", "-n", "-c", line],
                            capture_output=True,
                            text=True,
                        )
                        self.assertEqual(syntax.returncode, 0, syntax.stderr)
                        guarded = (
                            line.strip().startswith(self.guard_text)
                            and line.index(self.guard_text) < line.index(REMOTE_CALL)
                        )
                    self.assertTrue(
                        guarded,
                        f"{recipe}: remote call at line {index} runs without the guard",
                    )

    def test_shared_definitions_appear_once_outside_comments(self) -> None:
        text = JUSTFILE.read_text()
        code = "\n".join(
            line
            for line in text.splitlines()
            if not line.lstrip().startswith("#")
        )
        self.assertEqual(code.count(self.ssh_command_text), 1)
        self.assertEqual(code.count(self.guard_text), 1)
        self.assertEqual(code.count("ssh -F /dev/null"), 1)
        self.assertEqual(code.count("BatchMode=yes"), 1)
        self.assertEqual(code.count("agent.sock"), 2)

    def test_ssh_command_pins_every_option(self) -> None:
        # Evaluated against the base literal, not against the justfile that
        # produced it, so a dropped flag or path cannot move both sides.
        self.assertEqual(self.ssh_command_text, BASE_SSH_COMMAND)

    def run_guard(
        self, shell: str, env: dict[str, str], socket_exists: bool
    ) -> str:
        self.socket_path.unlink(missing_ok=True)
        if socket_exists:
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as listener:
                listener.bind(str(self.socket_path))
        set_line = "set -euo pipefail" if shell == "bash" else "set -eu"
        script = (
            f"{set_line}\n"
            f"{self.guard_text}\n"
            'sh -c \'printf "%s" "${SSH_AUTH_SOCK-<unset>}"\'\n'
        )
        result = subprocess.run(
            [shell, "-c", script],
            capture_output=True,
            text=True,
            env={"PATH": "/usr/bin:/bin", "HOME": str(self.home), **env},
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        return result.stdout

    def test_guard_defaults_agent_socket_only_when_unset_and_socket_exists(self) -> None:
        explicit = "/tmp/explicit-agent.sock"
        cases = [
            ("unset with socket", {}, True, str(self.socket_path)),
            ("explicit wins", {"SSH_AUTH_SOCK": explicit}, True, explicit),
            ("unset without socket", {}, False, "<unset>"),
            ("empty with socket", {"SSH_AUTH_SOCK": ""}, True, str(self.socket_path)),
            ("explicit without socket", {"SSH_AUTH_SOCK": explicit}, False, explicit),
        ]
        for shell in ("sh", "bash"):
            for name, env, socket_exists, expected in cases:
                with self.subTest(shell=shell, case=name):
                    self.assertEqual(
                        self.run_guard(shell, env, socket_exists), expected
                    )


if __name__ == "__main__":
    unittest.main()
