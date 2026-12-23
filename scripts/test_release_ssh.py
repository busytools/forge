#!/usr/bin/env python3
"""Tests for the release recipes' shared ssh guard and GIT_SSH_COMMAND. Run:
python3 scripts/test_release_ssh.py

release-guards, release-push-guard and publish reach origin over ssh through
one shared definition in the justfile: the agent-socket default guard and the
pinned ssh command, with GIT_TERMINAL_PROMPT=0 and BatchMode=yes at every
remote call so a credential or host-key prompt fails fast. These tests render
the recipes without executing them (`just --dry-run`), run the rendered
sync-main fetch against a fake ssh, execute the guard itself in a temporary
HOME, and count the non-comment definitions so a hand edit cannot drift the
call sites apart again.

Stdlib only, like the other script tests.
"""

import os
import re
import shlex
import shutil
import signal
import socket
import subprocess
import tempfile
import unittest
from pathlib import Path

JUSTFILE = Path(__file__).resolve().parent.parent / "justfile"
REQUIRE_MAIN = Path(__file__).resolve().parent / "require-main.sh"

_GIT_OPTION_VALUE = r"(?:'[^']*'|\"[^\"]*\"|[^\s'\"])+"
_GIT_INFORMATIONAL_OPTION = (
    r"(?:help|version|exec-path|html-path|man-path|info-path)"
)
_GIT_GLOBAL_OPTION = (
    r"(?:"
    r"--(?:git-dir|work-tree|namespace|config-env|super-prefix|attr-source)"
    r"(?:=" + _GIT_OPTION_VALUE + r"|\s+" + _GIT_OPTION_VALUE + r")"
    r"|-[cC]\s*" + _GIT_OPTION_VALUE +
    r"|--(?!" + _GIT_INFORMATIONAL_OPTION + r"\b)"
    r"[A-Za-z][A-Za-z0-9-]*(?:=" + _GIT_OPTION_VALUE + r")?"
    r"|-(?![A-Za-z]*[cChv])[A-Za-z]+"
    r")"
)
REMOTE_GIT = re.compile(
    r"\bgit\b(?:\s+" + _GIT_GLOBAL_OPTION + r")*\s+"
    r"(fetch|push|pull|clone|ls-remote)\b"
)
RECIPE_HEADER = re.compile(r"^([A-Za-z_][A-Za-z0-9_-]*)(?:[^:\n]*):(?!=)")
ISOLATED_HTTPS = "https://github.com/busytools/forge.git"
CHECKED_REMOTE_RECIPES = {
    "release-guards": 2,
    "release-push-guard": 1,
    "publish": 4,
    "release-anchor": 1,
}
RENDER_ARGS = {
    "release-guards": ("9.9.9",),
    "release-push-guard": ("9.9.9",),
    "publish": ("9.9.9",),
    "release-anchor": ("preflight", ""),
    "client-release": ("9.9.9",),
    "client-android-release": ("9.9.9",),
    "client-web-release": ("9.9.9",),
}
RENDER_ARGS_PLAIN = ("sync-main", "install")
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

    def render(self, recipe: str, *args: str) -> str:
        result = run_just("--dry-run", recipe, *args, cwd=self.root)
        self.assertEqual(result.returncode, 0, result.stderr)
        return result.stdout + result.stderr

    def test_every_release_remote_call_uses_the_shared_guard_and_flags(self) -> None:
        remote_env = (
            f"GIT_TERMINAL_PROMPT=0 GIT_SSH_COMMAND='{self.ssh_command_text}'"
        )
        self.assertEqual(self.evaluate("release_git_remote"), remote_env)
        for recipe, expected in CHECKED_REMOTE_RECIPES.items():
            with self.subTest(recipe=recipe):
                script = self.render(recipe, *RENDER_ARGS[recipe])
                lines = script.splitlines()
                counts = [len(REMOTE_GIT.findall(line)) for line in lines]
                total = sum(counts)
                self.assertEqual(
                    total,
                    expected,
                    f"{recipe}: expected {expected} remote git calls, rendered {total}",
                )
                calls = [
                    index for index, count in enumerate(counts) if count
                ]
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
                    if (
                        f'ls-remote "{ISOLATED_HTTPS}"' in line
                        and "GIT_TERMINAL_PROMPT=0" in line
                        and "GIT_CONFIG_GLOBAL=/dev/null" in line
                        and "GIT_CONFIG_SYSTEM=/dev/null" in line
                        and "GIT_CEILING_DIRECTORIES=" in line
                        and "GIT_DIR=/dev/null" in line
                        and self.ssh_command_text not in line
                    ):
                        # release-anchor's isolated HTTPS read names no ssh
                        # transport, so the guard has nothing to set.
                        continue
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
                        match = REMOTE_GIT.search(line)
                        guarded = (
                            match is not None
                            and line.strip().startswith(self.guard_text)
                            and line.index(self.guard_text) < match.start()
                        )
                    self.assertTrue(
                        guarded,
                        f"{recipe}: remote call at line {index} runs without the guard",
                    )

    def test_every_remote_git_in_the_justfile_source_is_a_checked_recipe(self) -> None:
        physical = JUSTFILE.read_text().splitlines()
        logical: list[tuple[int, str]] = []
        index = 0
        while index < len(physical):
            start = index + 1
            line = physical[index]
            index += 1
            while line.endswith("\\") and index < len(physical):
                line = line[:-1] + " " + physical[index].lstrip()
                index += 1
            logical.append((start, line))
        recipe = None
        seen: dict[str, int] = {}
        for number, line in logical:
            if line.lstrip().startswith("#"):
                continue
            header = RECIPE_HEADER.match(line)
            if header:
                recipe = header.group(1)
                continue
            matches = REMOTE_GIT.findall(line)
            if not matches:
                continue
            self.assertIn(
                recipe,
                CHECKED_REMOTE_RECIPES,
                f"justfile:{number} is a remote git call in unchecked recipe {recipe}",
            )
            seen[recipe] = seen.get(recipe, 0) + len(matches)
        self.assertEqual(seen, CHECKED_REMOTE_RECIPES)

    def test_the_remote_git_matcher_accepts_global_options(self) -> None:
        for command in (
            "git fetch origin",
            "git -c http.lowSpeedLimit=1 -c http.lowSpeedTime=30 fetch origin",
            'git -c "user.name = forge" push origin main',
            "git -c 'user.name = forge' fetch origin",
            "git -c 'user.name = forge' ls-remote origin",
            "git -c user.name='forge test' push origin main",
            'git -c core.sshCommand="ssh -i key" ls-remote origin',
            "git -C repo --no-pager fetch origin",
            "git --git-dir=/tmp/repo.git --work-tree /tmp/w push origin main",
            'git --namespace "ns" --bare pull',
            "git --config-env=http.sslVerify=ENV clone url",
            "git --super-prefix=pre/ --attr-source=HEAD ls-remote origin",
            "git -p -xy fetch origin",
        ):
            with self.subTest(command=command):
                self.assertIsNotNone(REMOTE_GIT.search(command))
        for command in (
            "git remote get-url --push origin",
            "git status --porcelain",
            "git --help push",
            "git -h pull",
            "git --exec-path fetch",
            "git --version clone",
            "git -v clone",
            "git --exec-path=/usr/lib/git-core fetch",
        ):
            with self.subTest(command=command):
                self.assertIsNone(REMOTE_GIT.search(command))

    def test_sync_main_guarded_recipes_render_the_guard_before_require_main(self) -> None:
        recipes = {recipe: () for recipe in RENDER_ARGS_PLAIN}
        for recipe in (
            "client-release",
            "client-android-release",
            "client-web-release",
        ):
            recipes[recipe] = RENDER_ARGS[recipe]
        for recipe, args in recipes.items():
            with self.subTest(recipe=recipe):
                lines = self.render(recipe, *args).splitlines()
                self.assertTrue(
                    any(
                        line.strip().startswith(self.guard_text)
                        and "./scripts/require-main.sh" in line
                        for line in lines
                    ),
                    f"{recipe}: sync-main does not render the guard before require-main.sh",
                )

    def test_the_guard_reaches_the_require_main_fetch(self) -> None:
        origin = self.root / "origin.git"
        work = self.root / "work"
        bin_dir = self.root / "bin"
        bin_dir.mkdir()
        tmp_dir = self.root / "tmp"
        tmp_dir.mkdir()
        real_git = shutil.which("git")
        self.assertIsNotNone(real_git, "git is not on PATH")
        fixture_env = {
            "PATH": os.pathsep.join(
                [
                    str(Path(real_git).parent),
                    os.environ.get("PATH", "/usr/bin:/bin"),
                ]
            ),
            "HOME": str(self.home),
            "GIT_CONFIG_GLOBAL": os.devnull,
            "GIT_CONFIG_SYSTEM": os.devnull,
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_TERMINAL_PROMPT": "0",
        }
        subprocess.run(
            ["git", "init", "--bare", "-b", "main", str(origin)],
            check=True,
            capture_output=True,
            env=fixture_env,
            timeout=30,
        )
        subprocess.run(
            ["git", "clone", "--quiet", str(origin), str(work)],
            check=True,
            capture_output=True,
            env=fixture_env,
            timeout=30,
        )
        (work / "scripts").mkdir()
        shutil.copyfile(REQUIRE_MAIN, work / "scripts" / "require-main.sh")
        (work / "scripts" / "require-main.sh").chmod(0o755)
        (work / "a.txt").write_text("one\n")
        git = [
            "git",
            "-c",
            "user.name=forge test",
            "-c",
            "user.email=test@forge.invalid",
            "-c",
            "commit.gpgsign=false",
        ]
        subprocess.run(
            [*git, "add", "scripts/require-main.sh", "a.txt"],
            cwd=work,
            env=fixture_env,
            check=True,
            capture_output=True,
            timeout=30,
        )
        subprocess.run(
            [*git, "commit", "--quiet", "-m", "first"],
            cwd=work,
            env=fixture_env,
            check=True,
            capture_output=True,
            timeout=30,
        )
        subprocess.run(
            [*git, "push", "--quiet", "origin", "main"],
            cwd=work,
            env=fixture_env,
            check=True,
            capture_output=True,
            timeout=30,
        )
        status = subprocess.run(
            ["git", "status", "--porcelain"],
            cwd=work,
            env=fixture_env,
            check=True,
            capture_output=True,
            text=True,
            timeout=30,
        )
        self.assertEqual(status.stdout, "")
        subprocess.run(
            ["git", "remote", "set-url", "origin", "ssh://example.invalid/repo.git"],
            cwd=work,
            env=fixture_env,
            check=True,
            capture_output=True,
            timeout=30,
        )

        log = self.root / "ssh.log"
        fake_ssh = bin_dir / "ssh"
        fake_ssh.write_text(
            "#!/bin/sh\n"
            f"printf 'SSH_AUTH_SOCK=%s\\n' \"${{SSH_AUTH_SOCK-<unset>}}\" >> {shlex.quote(str(log))}\n"
            "exit 255\n"
        )
        fake_ssh.chmod(0o755)
        script = self.render("sync-main")
        base_env = {
            "PATH": os.pathsep.join(
                [str(bin_dir), os.environ.get("PATH", "/usr/bin:/bin")]
            ),
            "HOME": str(self.home),
            "GIT_CONFIG_GLOBAL": os.devnull,
            "GIT_CONFIG_NOSYSTEM": "1",
            "TMPDIR": str(tmp_dir),
            "FORGE_FETCH_BOUND": "20",
        }

        def run_fetch(env: dict[str, str]) -> str:
            log.unlink(missing_ok=True)
            proc = subprocess.Popen(
                ["sh", "-c", script],
                cwd=work,
                env=env,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                start_new_session=True,
            )
            try:
                _, stderr = proc.communicate(timeout=30)
            except subprocess.TimeoutExpired:
                os.killpg(proc.pid, signal.SIGKILL)
                proc.wait()
                self.fail("the fetch did not finish within 30s")
            self.assertNotEqual(
                proc.returncode, 0, "the fake ssh refuses the fetch"
            )
            text = log.read_text() if log.exists() else ""
            self.assertTrue(text, f"fake ssh did not run: {stderr}")
            return text

        explicit = "/tmp/explicit-agent.sock"
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as listener:
            listener.bind(str(self.socket_path))
            self.assertIn(
                f"SSH_AUTH_SOCK={self.socket_path}", run_fetch(base_env)
            )
            self.assertIn(
                f"SSH_AUTH_SOCK={explicit}",
                run_fetch({**base_env, "SSH_AUTH_SOCK": explicit}),
            )
        self.socket_path.unlink(missing_ok=True)
        self.assertIn("SSH_AUTH_SOCK=<unset>", run_fetch(base_env))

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
