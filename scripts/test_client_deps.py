#!/usr/bin/env python3
"""Tests for the justfile's client-dependency bootstrap. Run:
python3 scripts/test_client_deps.py

A fresh worktree has no `client/node_modules`, and a worktree whose lockfile
moved under it has a stale one. Either way the client steps fail as though the
code were broken, so each installs what it needs first: a gate step when the
directory is missing or older than the lockfile and not otherwise, a release
recipe unconditionally - mtime can read a tree missing a moved dependency as
current, and a release must not bundle what the tree happens to hold.

Stdlib only, like the unicode gate: python3 is already a check dependency.
"""

import hashlib
import os
import shutil
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

JUSTFILE = Path(__file__).resolve().parent.parent / "justfile"
CLIENT_DEPS = Path(__file__).resolve().parent / "client_deps.sh"

# The client steps `just check` runs, each of which needs the install.
CLIENT_STEPS = ("client-format", "client-lint", "client-typecheck", "client-test")

# The release recipes that build the client, each of which needs the install
# too: a release must not bundle whatever tree the checkout happened to carry.
RELEASE_STEPS = ("client-release", "client-android-release", "client-web-release")


class ClientDepsTest(unittest.TestCase):
    def setUp(self) -> None:
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.client = self.root / "client"
        self.client.mkdir()
        self.lock = self.client / "package-lock.json"
        self.lock.write_text("{}")
        self.node_modules = self.client / "node_modules"
        self.cache = self.root / "cache"
        self.cache.mkdir()

        # A stub npm: it answers `--version` and `ci` the way the toolchain
        # does, records every call and its PWD, fails if it is run in the real
        # repo or outside the fixture, and otherwise answers the way the
        # toolchain does when the install is absent - 127.
        self.log = self.root / "npm.log"
        self.pwd_log = self.root / "npm.pwd.log"
        bin_dir = self.root / "bin"
        bin_dir.mkdir()
        npm = bin_dir / "npm"
        scratch_root = str(self.root.resolve())
        real_repo = str(Path(__file__).resolve().parent.parent)
        npm.write_text(
            "#!/usr/bin/env bash\n"
            "here=$(pwd -P)\n"
            f'printf \'%s %s\\n\' "$here" "$*" >> "{self.pwd_log}"\n'
            f'if [ "$here" = "{real_repo}" ]; then\n'
            '  echo "npm ran in the real repo instead of the fixture" >&2\n'
            "  exit 99\n"
            "fi\n"
            'case "$here" in\n'
            f'  "{scratch_root}"|"{scratch_root}"/*) ;;\n'
            '  *) echo "npm ran outside the fixture: $here" >&2; exit 98 ;;\n'
            "esac\n"
            f'echo "$*" >> "{self.log}"\n'
            'if [ "$*" = "--version" ]; then\n'
            "  echo 10.0.0\n"
            "  exit 0\n"
            "fi\n"
            'if [ "$*" = "--prefix client ci" ]; then\n'
            "  mkdir -p client/node_modules\n"
            "  exit 0\n"
            "fi\n"
            f'if [ ! -d "{self.node_modules}" ]; then\n'
            '  echo "prettier: command not found" >&2\n'
            "  exit 127\n"
            "fi\n"
        )
        npm.chmod(0o755)
        node = bin_dir / "node"
        node.write_text(
            "#!/usr/bin/env bash\n"
            'if [ "${1:-}" = "--version" ]; then\n'
            '  printf \'%s\\n\' "${PCS_NODE_VERSION:-v20.11.0}"\n'
            "  exit 0\n"
            "fi\n"
            "exit 0\n"
        )
        node.chmod(0o755)
        env = {
            **os.environ,
            "PATH": f"{bin_dir}:{os.environ['PATH']}",
            "FORGE_CHECK_CACHE": str(self.cache),
        }
        for name in (
            "CI",
            "GITHUB_ACTIONS",
            "FORGE_NO_CHECK_CACHE",
            "PCS_NODE_VERSION",
        ):
            env.pop(name, None)
        self.env = env

    def step(self, name: str) -> "subprocess.CompletedProcess[str]":
        return subprocess.run(
            [
                "just",
                "--justfile",
                str(JUSTFILE),
                "--working-directory",
                str(self.root),
                name,
            ],
            capture_output=True,
            text=True,
            env=self.env,
        )

    def shown_deps(self, name: str) -> list[str]:
        # `just --show`'s column-0 header line carries the dependency list; the
        # pin is on the NAME, so re-pointing the recipe reds here.
        result = subprocess.run(
            [
                "just",
                "--justfile",
                str(JUSTFILE),
                "--working-directory",
                str(self.root),
                "--show",
                name,
            ],
            capture_output=True,
            text=True,
            env=self.env,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        header = next(
            line
            for line in result.stdout.splitlines()
            if line.startswith(name + " ") or line.startswith(name + ":")
        )
        return header.split(":", 1)[1].split()

    def calls(self) -> list[str]:
        return self.log.read_text().splitlines() if self.log.exists() else []

    def run_deps(
        self,
        root: "Path | None" = None,
        timeout: "float | None" = None,
        extra: "dict[str, str] | None" = None,
    ) -> "subprocess.CompletedProcess[str]":
        env = dict(self.env)
        if extra:
            env.update(extra)
        return subprocess.run(
            [str(CLIENT_DEPS)],
            cwd=str(root or self.root),
            capture_output=True,
            text=True,
            env=env,
            timeout=timeout,
        )

    def install_lock_path(self, root: Path) -> Path:
        top = subprocess.run(
            [
                "bash",
                "-c",
                "top=$(git rev-parse --show-toplevel 2>/dev/null) || "
                'top=$PWD; printf "%s" "$top"',
            ],
            cwd=str(root),
            capture_output=True,
            text=True,
            check=True,
        ).stdout
        digest = hashlib.sha256(top.encode()).hexdigest()[:12]
        return self.cache / ".locks" / f"deps-{digest}"

    def write_manifest(self, root: Path, lock_text: str) -> Path:
        client = root / "client"
        client.mkdir(parents=True, exist_ok=True)
        (client / "package.json").write_text('{"name": "fixture"}\n')
        lock = client / "package-lock.json"
        lock.write_text(lock_text)
        return lock

    def install(self, node_modules_time: int, lock_time: int) -> None:
        self.node_modules.mkdir()
        os.utime(self.node_modules, (node_modules_time, node_modules_time))
        os.utime(self.lock, (lock_time, lock_time))

    def test_each_client_step_installs_the_deps_a_fresh_worktree_lacks(self) -> None:
        self.write_manifest(self.root, '{"lockfileVersion": 3, "n": 1}\n')
        for name in CLIENT_STEPS:
            with self.subTest(step=name):
                shutil.rmtree(self.node_modules, ignore_errors=True)
                shutil.rmtree(self.cache, ignore_errors=True)
                self.cache.mkdir()
                self.log.unlink(missing_ok=True)

                result = self.step(name)

                self.assertEqual(result.returncode, 0, result.stderr)
                calls = [call for call in self.calls() if call != "--version"]
                self.assertEqual(
                    calls[0],
                    "--prefix client ci",
                    "the step ran before the install it needs",
                )

    def test_client_test_recipe_runs_npm_in_the_fixture(self) -> None:
        self.write_manifest(self.root, '{"lockfileVersion": 3, "n": 1}\n')
        self.log.unlink(missing_ok=True)
        self.pwd_log.unlink(missing_ok=True)

        result = self.step("client-test")

        self.assertEqual(result.returncode, 0, result.stderr)
        fixture = str(self.root.resolve())
        pwd_lines = self.pwd_log.read_text().splitlines()
        self.assertTrue(pwd_lines, "stub npm recorded no working directory")
        for line in pwd_lines:
            self.assertEqual(line.split(" ", 1)[0], fixture, line)
        test_calls = [
            line
            for line in pwd_lines
            if line.endswith(" --prefix client run test")
        ]
        self.assertEqual(len(test_calls), 1, pwd_lines)

    def test_a_stale_install_is_replaced(self) -> None:
        # Keyed on absence alone, a worktree whose lockfile moved under it
        # keeps the old tree and the gate reports client-lint type errors.
        self.install(node_modules_time=1_000, lock_time=2_000)

        result = self.step("client-format")

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("--prefix client ci", self.calls())

    def test_a_current_install_is_not_replaced(self) -> None:
        self.install(node_modules_time=2_000, lock_time=1_000)

        result = self.step("client-format")

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn("--prefix client ci", self.calls())

    def test_each_release_recipe_takes_the_release_install(self) -> None:
        for name in RELEASE_STEPS:
            with self.subTest(step=name):
                deps = self.shown_deps(name)

                self.assertIn(
                    "client-release-deps",
                    deps,
                    f"{name} takes {deps}, not client-release-deps - the release "
                    "would build from the checkout's tree",
                )

    def test_the_release_install_runs_even_on_a_current_tree(self) -> None:
        self.install(node_modules_time=2_000, lock_time=1_000)

        result = self.step("client-release-deps")

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(
            "--prefix client ci",
            self.calls(),
            "the release install was skipped on a tree the mtime key reads as current",
        )

    @unittest.skipUnless(sys.platform == "darwin", "templates are macOS-only")
    def test_template_promotes_and_clones(self) -> None:
        lock_text = '{"lockfileVersion": 3, "n": 1}\n'
        self.write_manifest(self.root, lock_text)
        self.log.unlink(missing_ok=True)

        first = self.run_deps()
        self.assertEqual(first.returncode, 0, first.stderr)
        self.assertIn("--prefix client ci", self.calls())
        key = (self.node_modules / ".forge-deps-key").read_text().strip()
        templates = [
            p
            for p in (self.cache / "nm").iterdir()
            if p.is_dir() and not p.name.startswith(".")
        ]
        self.assertEqual(len(templates), 1)
        self.assertEqual(templates[0].name, key)
        self.assertEqual(
            (templates[0] / ".forge-deps-key").read_text().strip(), key
        )

        shutil.rmtree(self.node_modules)
        self.log.unlink(missing_ok=True)
        second = self.run_deps()
        self.assertEqual(second.returncode, 0, second.stderr)
        self.assertNotIn("--prefix client ci", self.calls())
        self.assertEqual(
            (self.node_modules / ".forge-deps-key").read_text().strip(), key
        )

        other = self.root / "other"
        other_lock = self.write_manifest(other, lock_text)
        self.log.unlink(missing_ok=True)
        clone = self.run_deps(other)
        self.assertEqual(clone.returncode, 0, clone.stderr)
        self.assertNotIn("--prefix client ci", self.calls())
        other_marker = other / "client" / "node_modules" / ".forge-deps-key"
        self.assertEqual(other_marker.read_text().strip(), key)

        other_lock.write_text('{"lockfileVersion": 3, "n": 2}\n')
        now = time.time()
        os.utime(other_lock, (now + 5, now + 5))
        self.log.unlink(missing_ok=True)
        changed = self.run_deps(other)
        self.assertEqual(changed.returncode, 0, changed.stderr)
        self.assertIn("--prefix client ci", self.calls())
        new_key = other_marker.read_text().strip()
        self.assertNotEqual(new_key, key)
        templates = [
            p
            for p in (self.cache / "nm").iterdir()
            if p.is_dir() and not p.name.startswith(".")
        ]
        self.assertEqual(len(templates), 2)
        self.assertEqual(
            {
                p.name: (p / ".forge-deps-key").read_text().strip()
                for p in templates
            },
            {key: key, new_key: new_key},
        )

    def test_fallback_runs_npm_ci(self) -> None:
        self.write_manifest(self.root, '{"lockfileVersion": 3, "n": 1}\n')
        self.log.unlink(missing_ok=True)

        first = self.run_deps()
        self.assertEqual(first.returncode, 0, first.stderr)
        self.assertEqual(self.calls().count("--prefix client ci"), 1)
        self.assertTrue(self.node_modules.is_dir())

        self.log.unlink(missing_ok=True)
        second = self.run_deps()
        self.assertEqual(second.returncode, 0, second.stderr)
        self.assertNotIn("--prefix client ci", self.calls())

        self.lock.write_text('{"lockfileVersion": 3, "n": 2}\n')
        now = time.time()
        os.utime(self.lock, (now + 5, now + 5))
        self.log.unlink(missing_ok=True)
        third = self.run_deps()
        self.assertEqual(third.returncode, 0, third.stderr)
        self.assertEqual(self.calls().count("--prefix client ci"), 1)

    def test_package_json_only_edit_reinstalls(self) -> None:
        self.write_manifest(self.root, '{"lockfileVersion": 3, "n": 1}\n')
        self.log.unlink(missing_ok=True)

        first = self.run_deps()
        self.assertEqual(first.returncode, 0, first.stderr)
        self.assertEqual(self.calls().count("--prefix client ci"), 1)
        marker = self.node_modules / ".forge-deps-key"
        old_key = marker.read_text().strip()

        package_json = self.client / "package.json"
        package_json.write_text('{"name": "fixture-edited"}\n')
        now = time.time()
        os.utime(self.lock, (now - 100, now - 100))
        os.utime(self.node_modules, (now, now))
        self.log.unlink(missing_ok=True)

        second = self.run_deps()
        self.assertEqual(second.returncode, 0, second.stderr)
        self.assertIn(
            "--prefix client ci",
            self.calls(),
            "a package.json-only edit kept the stale install",
        )
        self.assertNotEqual(marker.read_text().strip(), old_key)

    def test_regular_file_at_install_lock_returns_quickly(self) -> None:
        self.write_manifest(self.root, '{"lockfileVersion": 3, "n": 1}\n')
        lock = self.install_lock_path(self.root)
        lock.parent.mkdir(parents=True, exist_ok=True)
        lock.write_text("not a lock directory\n")
        self.log.unlink(missing_ok=True)

        started = time.monotonic()
        result = self.run_deps(timeout=20)
        elapsed = time.monotonic() - started

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertLess(elapsed, 5.0, f"lock file polled for {elapsed:.2f}s")
        self.assertIn("--prefix client ci", self.calls())
        self.assertTrue(lock.is_file())

    def test_stale_empty_pid_lock_is_reclaimed(self) -> None:
        self.write_manifest(self.root, '{"lockfileVersion": 3, "n": 1}\n')
        lock = self.install_lock_path(self.root)
        lock.parent.mkdir(parents=True, exist_ok=True)
        lock.mkdir()
        old = time.time() - 60
        os.utime(lock, (old, old))
        self.log.unlink(missing_ok=True)

        result = self.run_deps(timeout=20)

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("--prefix client ci", self.calls())
        self.assertFalse(lock.exists(), "reclaimed lock was not released")
        self.assertEqual(list(lock.parent.glob(lock.name + ".stale.*")), [])

    def test_dead_owner_lock_is_reclaimed(self) -> None:
        self.write_manifest(self.root, '{"lockfileVersion": 3, "n": 1}\n')
        lock = self.install_lock_path(self.root)
        lock.mkdir(parents=True, exist_ok=True)
        (lock / "pid").write_text("999999\n")
        self.log.unlink(missing_ok=True)

        result = self.run_deps(timeout=20)

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("--prefix client ci", self.calls())
        self.assertFalse(lock.exists(), "reclaimed lock was not released")
        self.assertEqual(list(lock.parent.glob(lock.name + ".stale.*")), [])

    def test_unusable_cache_root_runs_npm_ci_without_locks(self) -> None:
        self.write_manifest(self.root, '{"lockfileVersion": 3, "n": 1}\n')
        shutil.rmtree(self.cache)
        self.cache.write_text("not a cache directory\n")
        self.log.unlink(missing_ok=True)

        result = self.run_deps(timeout=20)

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("--prefix client ci", self.calls())
        self.assertTrue(self.cache.is_file())

    def _reenable_install(self) -> None:
        now = time.time()
        os.utime(self.node_modules, (now, now))
        os.utime(self.lock, (now - 100, now - 100))

    def test_node_version_change_reinstalls(self) -> None:
        self.write_manifest(self.root, '{"lockfileVersion": 3, "n": 1}\n')
        self.log.unlink(missing_ok=True)

        first = self.run_deps(timeout=20)
        self.assertEqual(first.returncode, 0, first.stderr)
        self.assertEqual(self.calls().count("--prefix client ci"), 1)
        marker = self.node_modules / ".forge-deps-key"
        old_key = marker.read_text().strip()

        self._reenable_install()
        self.log.unlink(missing_ok=True)
        second = self.run_deps(
            timeout=20, extra={"PCS_NODE_VERSION": "v22.0.0"}
        )
        self.assertEqual(second.returncode, 0, second.stderr)
        self.assertIn(
            "--prefix client ci",
            self.calls(),
            "a node version change kept the stale install",
        )
        self.assertNotEqual(marker.read_text().strip(), old_key)

    def test_uname_change_reinstalls(self) -> None:
        self.write_manifest(self.root, '{"lockfileVersion": 3, "n": 1}\n')
        self.log.unlink(missing_ok=True)

        first = self.run_deps(timeout=20)
        self.assertEqual(first.returncode, 0, first.stderr)
        self.assertEqual(self.calls().count("--prefix client ci"), 1)
        marker = self.node_modules / ".forge-deps-key"
        old_key = marker.read_text().strip()

        shim_dir = self.root / "uname-bin"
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

        self._reenable_install()
        self.log.unlink(missing_ok=True)
        second = self.run_deps(
            timeout=20,
            extra={"PATH": f"{shim_dir}:{self.env['PATH']}"},
        )
        self.assertEqual(second.returncode, 0, second.stderr)
        self.assertIn(
            "--prefix client ci",
            self.calls(),
            "a platform change kept the stale install",
        )
        self.assertNotEqual(marker.read_text().strip(), old_key)

    @unittest.skipUnless(sys.platform == "darwin", "templates are macOS-only")
    def test_concurrent_promote_leaves_one_template_and_no_staging(self) -> None:
        lock_text = '{"lockfileVersion": 3, "n": 1}\n'
        self.write_manifest(self.root, lock_text)
        other = self.root / "other"
        self.write_manifest(other, lock_text)
        self.log.unlink(missing_ok=True)

        procs = [
            subprocess.Popen(
                [str(CLIENT_DEPS)],
                cwd=str(root),
                env=self.env,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
            )
            for root in (self.root, other)
        ]
        for proc in procs:
            out, err = proc.communicate(timeout=30)
            self.assertEqual(proc.returncode, 0, out + err)

        nm = self.cache / "nm"
        entries = list(nm.iterdir())
        templates = [
            path
            for path in entries
            if path.is_dir() and not path.name.startswith(".")
        ]
        self.assertEqual(len(templates), 1, entries)
        key = (self.node_modules / ".forge-deps-key").read_text().strip()
        self.assertEqual(templates[0].name, key)
        self.assertEqual(list(nm.glob(".tmp.*")), [], entries)
        self.assertEqual(list(nm.rglob(".tmp.*")), [])
        self.assertEqual(list(nm.rglob(".lock.*")), [])
        self.assertEqual(
            sorted(path.name for path in templates[0].iterdir()),
            [".forge-deps-key"],
        )


if __name__ == "__main__":
    unittest.main()
