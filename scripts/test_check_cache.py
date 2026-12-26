#!/usr/bin/env python3
"""Tests for scripts/check_cache.sh, the content-keyed local check cache.

Run: python3 scripts/test_check_cache.py

The fixture is a tiny cargo workspace (crates/a and crates/b, with b using a
vendored proc-macro crate) inside a temp git repo, so a cold build takes
under a second and runs offline. The vendored source lives outside the repo
so both worktrees share its path, as they do for ~/.cargo/registry crates.
The cache root is a temp dir under /private/tmp (short, so the
target-dir length check is meaningful). Seeding and promotion are macOS-only
by design, so those cases skip elsewhere; key, fingerprint, target-dir, gc and
status run on every host.
"""

import fcntl
import os
import re
import shlex
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().with_name("check_cache.sh")
CHECK_DELTA = SCRIPT.with_name("check_delta.sh")
REPO_TOOLCHAIN = SCRIPT.parent.parent / "rust-toolchain.toml"

CLEARED_ENV = (
    "CARGO_TARGET_DIR",
    "FORGE_CHECK_CACHE",
    "FORGE_CHECK_CACHE_WS",
    "FORGE_CHECK_CACHE_MAX_GB",
    "CI",
    "GITHUB_ACTIONS",
    "FORGE_NO_CHECK_CACHE",
    "RUSTFLAGS",
    "RUSTC_WRAPPER",
    "SCCACHE_BASEDIRS",
    "CARGO_BUILD_TARGET",
    "RUSTUP_TOOLCHAIN",
)


def repo_toolchain_channel() -> str | None:
    if not REPO_TOOLCHAIN.is_file():
        return None
    match = re.search(
        r'^\s*channel\s*=\s*"([^"]+)"', REPO_TOOLCHAIN.read_text(), re.MULTILINE
    )
    return match.group(1) if match else None

CARGO_A_MANIFEST = """\
[package]
name = "a"
version = "0.1.0"
edition = "2021"
"""

CARGO_B_MANIFEST = """\
[package]
name = "b"
version = "0.1.0"
edition = "2021"

[dependencies]
a = { path = "../a" }
mac = "0.1.0"
"""

CARGO_MAC_MANIFEST = """\
[package]
name = "mac"
version = "0.1.0"
edition = "2021"

[lib]
proc-macro = true
"""

MAC_LIB = """\
use proc_macro::TokenStream;

#[proc_macro]
pub fn identity(input: TokenStream) -> TokenStream {
    input
}
"""

# A fixed directory-source checksum for the vendored proc-macro package. The
# vendored source lives outside the fixture repo so both worktrees build from
# the same registry path, as they do for ~/.cargo/registry crates.
MAC_CHECKSUM = "e1c0277230392980e54a65b765117d299b40b529068ece39b12adde0f95c6da0"

CARGO_WORKSPACE = """\
[workspace]
members = ["crates/a", "crates/b"]
resolver = "2"
"""


def crate_a_lib(value: int, test_name: str) -> str:
    return f"""\
pub fn a() -> i32 {{
    {value}
}}

#[cfg(test)]
mod tests {{
    #[test]
    fn {test_name}() {{
        assert_eq!(super::a(), {value});
    }}
}}
"""


def crate_b_lib(test_value: int, test_name: str) -> str:
    return f"""\
pub fn b() -> i32 {{
    mac::identity!(a::a()) + 1
}}

#[cfg(test)]
mod tests {{
    #[test]
    fn {test_name}() {{
        assert_eq!(super::b(), {test_value});
    }}
}}
"""


class CheckCacheTest(unittest.TestCase):
    def setUp(self) -> None:
        base = "/private/tmp" if sys.platform == "darwin" else "/tmp"
        if not os.path.isdir(base):
            base = None
        self._scratch = tempfile.TemporaryDirectory(prefix="fcc-", dir=base)
        self.addCleanup(self._scratch.cleanup)
        self.scratch = Path(self._scratch.name)
        self.root = self.scratch / "repo"
        self.cache = self.scratch / "cache"
        self.rustup_toolchain = repo_toolchain_channel()
        self.root.mkdir()
        (self.root / "Cargo.toml").write_text(CARGO_WORKSPACE)
        (self.root / ".gitignore").write_text("target/\n")
        a = self.root / "crates" / "a"
        b = self.root / "crates" / "b"
        (a / "src").mkdir(parents=True)
        (b / "src").mkdir(parents=True)
        (a / "Cargo.toml").write_text(CARGO_A_MANIFEST)
        (a / "src" / "lib.rs").write_text(crate_a_lib(7, "a_is_7"))
        (b / "Cargo.toml").write_text(CARGO_B_MANIFEST)
        (b / "src" / "lib.rs").write_text(crate_b_lib(8, "b_is_8"))
        vendor = self.scratch / "vendor"
        vendor_mac = vendor / "mac"
        (vendor_mac / "src").mkdir(parents=True)
        (vendor_mac / "Cargo.toml").write_text(CARGO_MAC_MANIFEST)
        (vendor_mac / "src" / "lib.rs").write_text(MAC_LIB)
        (vendor_mac / ".cargo-checksum.json").write_text(
            '{"files":{},"package":"' + MAC_CHECKSUM + '"}\n'
        )
        (self.root / ".cargo").mkdir()
        (self.root / ".cargo" / "config.toml").write_text(
            "[source.crates-io]\n"
            'replace-with = "vendored-sources"\n\n'
            "[source.vendored-sources]\n"
            f'directory = "{vendor}"\n'
        )
        subprocess.run(
            ["git", "init", "-q", str(self.root)],
            check=True,
            capture_output=True,
            text=True,
        )
        lock_env = {k: v for k, v in os.environ.items() if k not in CLEARED_ENV}
        if self.rustup_toolchain:
            lock_env["RUSTUP_TOOLCHAIN"] = self.rustup_toolchain
        subprocess.run(
            ["cargo", "generate-lockfile", "--offline"],
            cwd=self.root,
            env=lock_env,
            check=True,
            capture_output=True,
            text=True,
        )
        self.git_commit("fixture")

    def git(self, *args: str, cwd: Path | None = None) -> None:
        result = subprocess.run(
            [
                "git",
                "-C",
                str(cwd or self.root),
                "-c",
                "user.name=forge-test",
                "-c",
                "user.email=forge-test@example.com",
                *args,
            ],
            capture_output=True,
            text=True,
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def git_commit(self, message: str, cwd: Path | None = None) -> None:
        self.git("add", "-A", cwd=cwd)
        self.git("commit", "-q", "-m", message, cwd=cwd)

    def clone_tree(self, name: str) -> Path:
        dest = self.scratch / name
        result = subprocess.run(
            ["git", "clone", "-q", str(self.root), str(dest)],
            capture_output=True,
            text=True,
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        return dest

    def make_env(
        self, cache: Path | None = None, extra: dict[str, str] | None = None
    ) -> dict[str, str]:
        env = {k: v for k, v in os.environ.items() if k not in CLEARED_ENV}
        env["FORGE_CHECK_CACHE"] = str(self.cache if cache is None else cache)
        if self.rustup_toolchain:
            env["RUSTUP_TOOLCHAIN"] = self.rustup_toolchain
        if extra:
            for key, value in extra.items():
                env[key] = value
        return env

    def invoke(
        self,
        *args: str,
        cwd: Path | None = None,
        cache: Path | None = None,
        env: dict[str, str] | None = None,
    ) -> "subprocess.CompletedProcess[str]":
        return subprocess.run(
            [str(SCRIPT), *args],
            cwd=str(cwd or self.root),
            env=self.make_env(cache, None) if env is None else env,
            capture_output=True,
            text=True,
        )

    def assert_ok(
        self, result: "subprocess.CompletedProcess[str]", context: str = ""
    ) -> None:
        self.assertEqual(
            result.returncode,
            0,
            f"{context}\nstdout:\n{result.stdout}\nstderr:\n{result.stderr}",
        )

    def key(
        self,
        ws: str | None = None,
        cwd: Path | None = None,
        cache: Path | None = None,
        env: dict[str, str] | None = None,
    ) -> str:
        args = ["key"]
        if ws is not None:
            args.append(ws)
        result = self.invoke(*args, cwd=cwd, cache=cache, env=env)
        self.assert_ok(result, "check_cache key")
        value = result.stdout.strip()
        self.assertRegex(value, r"^[0-9a-f]{16}$")
        return value

    def target_dir(
        self,
        ws: str | None = None,
        cwd: Path | None = None,
        cache: Path | None = None,
        env: dict[str, str] | None = None,
    ) -> str:
        args = ["target-dir"]
        if ws is not None:
            args.append(ws)
        result = self.invoke(*args, cwd=cwd, cache=cache, env=env)
        self.assert_ok(result, "check_cache target-dir")
        return result.stdout.strip()

    def shell_run(
        self,
        tree: Path,
        cache: Path,
        *command: str,
        extra: dict[str, str] | None = None,
    ) -> "subprocess.CompletedProcess[str]":
        script = 'set -e; eval "$("$1" shell-env)"; shift; exec "$@"'
        return subprocess.run(
            ["bash", "-c", script, "_", str(SCRIPT), *command],
            cwd=str(tree),
            env=self.make_env(cache, extra),
            capture_output=True,
            text=True,
        )

    def ps_start_token(self, pid: int) -> str:
        result = subprocess.run(
            ["ps", "-o", "lstart=", "-p", str(pid)],
            env={**os.environ, "LC_ALL": "C", "TZ": "UTC"},
            capture_output=True,
            text=True,
            check=True,
        )
        return result.stdout.strip()

    def age_tree(self, root: Path, seconds: float = 120) -> None:
        self.set_tree_mtime(root, time.time() - seconds)

    def set_tree_mtime(self, root: Path, stamp: float) -> None:
        for path in sorted(root.rglob("*"), key=lambda p: len(str(p)), reverse=True):
            try:
                os.utime(path, (stamp, stamp), follow_symlinks=False)
            except (OSError, NotImplementedError):
                pass
        os.utime(root, (stamp, stamp))

    def wait_for_path(self, path: Path, timeout: float = 10.0) -> None:
        deadline = time.monotonic() + timeout
        while not path.exists() and time.monotonic() < deadline:
            time.sleep(0.02)
        self.assertTrue(path.exists(), f"timed out waiting for {path}")

    def wait_for_child_sleep(self, pid: int, timeout: float = 10.0) -> None:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            result = subprocess.run(
                ["ps", "-axo", "pid=,ppid=,comm="],
                capture_output=True,
                text=True,
            )
            for line in result.stdout.splitlines():
                fields = line.split(None, 2)
                if len(fields) != 3:
                    continue
                _child, ppid, comm = fields
                if ppid == str(pid) and comm.strip().endswith("sleep"):
                    return
            time.sleep(0.02)
        self.fail(f"timed out waiting for a sleep child of pid {pid}")

    def test_1_root_and_key_inputs(self) -> None:
        env = self.make_env()
        result = self.invoke("root", env=env)
        self.assert_ok(result)
        self.assertEqual(result.stdout.strip(), str(self.cache))

        base = self.key(env=env)
        self.assertEqual(self.key(env=env), base, "key is not stable across calls")

        def append_line(path: Path, line: str) -> None:
            path.write_text(path.read_text() + line)

        mutations = [
            ("Cargo.lock", lambda p: append_line(p, "\n# locked change\n")),
            (
                "rust-toolchain.toml",
                lambda p: p.write_text(
                    REPO_TOOLCHAIN.read_text()
                    if REPO_TOOLCHAIN.is_file()
                    else '[toolchain]\nchannel = "stable"\n'
                ),
            ),
            ("Cargo.toml", lambda p: append_line(p, "\n# manifest change\n")),
            ("clippy.toml", lambda p: p.write_text("[lints]\n")),
            (
                ".config/nextest.toml",
                lambda p: p.write_text("[profile.default]\nretries = 0\n"),
            ),
            (
                "client/src-tauri/Cargo.toml",
                lambda p: p.write_text(
                    '[package]\nname = "shell"\nversion = "0.1.0"\n'
                    'edition = "2021"\n'
                ),
            ),
            (
                "client/src-tauri/Cargo.lock",
                lambda p: p.write_text("version = 4\n"),
            ),
            (
                "crates/a/Cargo.toml",
                lambda p: append_line(p, "\n# crate manifest change\n"),
            ),
            ("vendor/dep.txt", lambda p: p.write_text("one\n")),
        ]
        for rel, mutate in mutations:
            with self.subTest(input=rel):
                path = self.root / rel
                existed = path.exists()
                original = path.read_bytes() if existed else None
                try:
                    path.parent.mkdir(parents=True, exist_ok=True)
                    mutate(path)
                    self.assertNotEqual(
                        self.key(env=env), base, f"{rel} does not change the key"
                    )
                finally:
                    if existed:
                        path.write_bytes(original or b"")
                    else:
                        path.unlink(missing_ok=True)
                        parent = path.parent
                        while parent != self.root and parent.is_dir() and not any(
                            parent.iterdir()
                        ):
                            parent.rmdir()
                            parent = parent.parent
        self.assertEqual(self.key(env=env), base, "restoring inputs did not restore the key")

        for rel, value in (
            ("RUSTC_WRAPPER", "/usr/bin/env"),
            ("CARGO_BUILD_TARGET", "x86_64-unknown-linux-gnu"),
        ):
            with self.subTest(env=rel):
                env_extra = self.make_env(extra={rel: value})
                self.assertNotEqual(
                    self.key(env=env_extra), base, f"{rel} does not change the key"
                )

        real = {
            name: shutil.which(name) or f"/usr/bin/{name}"
            for name in ("uname", "rustc", "cargo")
        }
        shims = [
            (
                "uname -m",
                "uname",
                f'if [ "${{1:-}}" = "-m" ]; then echo fake-arch; '
                f'else exec {shlex.quote(real["uname"])} "$@"; fi',
            ),
            (
                "uname -r",
                "uname",
                f'if [ "${{1:-}}" = "-r" ]; then echo 424242.1.0-fake; '
                f'else exec {shlex.quote(real["uname"])} "$@"; fi',
            ),
            (
                "rustc -vV",
                "rustc",
                f'if [ "${{1:-}}" = "-vV" ]; then '
                'printf "rustc 0.0.0-fake\\nhost: fake\\n"; '
                f'else exec {shlex.quote(real["rustc"])} "$@"; fi',
            ),
            (
                "cargo -V",
                "cargo",
                f'if [ "${{1:-}}" = "-V" ]; then echo "cargo 0.0.0-fake"; '
                f'else exec {shlex.quote(real["cargo"])} "$@"; fi',
            ),
        ]
        for label, tool, body in shims:
            with self.subTest(input=label):
                shim_dir = self.scratch / f"key-shim-{label.replace(' ', '-')}"
                shim_dir.mkdir()
                shim = shim_dir / tool
                shim.write_text("#!/usr/bin/env bash\n" + body + "\n")
                shim.chmod(0o755)
                env_extra = self.make_env()
                env_extra["PATH"] = f"{shim_dir}:{env_extra.get('PATH', '')}"
                self.assertNotEqual(
                    self.key(env=env_extra), base, f"{label} does not change the key"
                )

        alt_script = self.scratch / "check_cache_v5.sh"
        original = SCRIPT.read_text()
        alt_text = original.replace('SCHEME="v4"', 'SCHEME="v5"', 1)
        self.assertNotEqual(alt_text, original, "SCHEME line not found in script")
        alt_script.write_text(alt_text)
        alt_script.chmod(0o755)
        alt = subprocess.run(
            [str(alt_script), "key"],
            cwd=str(self.root),
            env=self.make_env(),
            capture_output=True,
            text=True,
        )
        self.assert_ok(alt, "key with changed SCHEME")
        alt_key = alt.stdout.strip()
        self.assertRegex(alt_key, r"^[0-9a-f]{16}$")
        self.assertNotEqual(alt_key, base, "SCHEME change does not change the key")

    def test_2_shell_workspace_rustflags_and_untracked_manifest(self) -> None:
        base = self.key()
        self.assertNotEqual(base, self.key("shell"), "workspace tag is not in the key")

        unset = self.key(env=self.make_env())
        empty = self.key(env=self.make_env(extra={"RUSTFLAGS": ""}))
        default = self.key(env=self.make_env(extra={"RUSTFLAGS": "-D warnings"}))
        self.assertEqual(unset, default, "unset RUSTFLAGS does not resolve to default")
        self.assertEqual(empty, default, "empty RUSTFLAGS does not resolve to default")

        other = self.key(env=self.make_env(extra={"RUSTFLAGS": "-C opt-level=1"}))
        self.assertNotEqual(other, default, "RUSTFLAGS is not in the key")

        untracked = self.root / "crates" / "c" / "Cargo.toml"
        untracked.parent.mkdir(parents=True)
        untracked.write_text(
            '[package]\nname = "c"\nversion = "0.1.0"\nedition = "2021"\n'
        )
        self.assertNotEqual(
            self.key(), base, "an untracked crate manifest does not change the key"
        )

    def test_3_target_dir_workspace_and_host_guards(self) -> None:
        td_root = self.target_dir()
        td_shell = self.target_dir("shell")
        if sys.platform == "darwin":
            self.assertRegex(
                td_root, rf"^{re.escape(str(self.cache))}/w/[0-9a-f]{{12}}/target$"
            )
            self.assertRegex(
                td_shell,
                rf"^{re.escape(str(self.cache))}/w/[0-9a-f]{{12}}/shell/target$",
            )
            root_hash = td_root.split("/w/", 1)[1].split("/", 1)[0]
            shell_hash = td_shell.split("/w/", 1)[1].split("/", 1)[0]
            self.assertEqual(root_hash, shell_hash)
            self.assertLess(len(td_root), 81)
            self.assertLess(len(td_shell), 81)
        else:
            self.assertEqual(td_root, "")
            self.assertEqual(td_shell, "")

        custom = "/tmp/custom-target-dir"
        for ws in (None, "shell"):
            args = ["target-dir"] + ([ws] if ws else [])
            result = self.invoke(
                *args, env=self.make_env(extra={"CARGO_TARGET_DIR": custom})
            )
            self.assert_ok(result)
            self.assertEqual(result.stdout.strip(), custom)

        for var in ("GITHUB_ACTIONS", "CI"):
            with self.subTest(env=var):
                env = self.make_env(extra={var: "true"})
                self.assertEqual(self.target_dir(env=env), "")
                self.assertEqual(self.target_dir("shell", env=env), "")
                result = self.invoke("shell-env", env=env)
                self.assert_ok(result)
                self.assertEqual(result.stdout, "")

        real_uname = shutil.which("uname") or "/usr/bin/uname"
        shim_dir = self.scratch / "uname-shim"
        shim_dir.mkdir()
        shim = shim_dir / "uname"
        shim.write_text(
            "#!/usr/bin/env bash\n"
            'if [ "${1:-}" = "-s" ]; then\n'
            "  echo Linux\n"
            "else\n"
            f'  exec "{real_uname}" "$@"\n'
            "fi\n"
        )
        shim.chmod(0o755)
        shim_env = self.make_env()
        shim_env["PATH"] = f"{shim_dir}:{shim_env.get('PATH', '')}"
        self.assertEqual(self.target_dir(env=shim_env), "")
        self.assertEqual(self.target_dir("shell", env=shim_env), "")
        result = self.invoke("shell-env", env=shim_env)
        self.assert_ok(result)
        self.assertEqual(result.stdout, "")

    def test_4_fingerprint_content_not_mtime_and_pathspecs(self) -> None:
        def fingerprint(*pathspecs: str) -> str:
            args = ["fingerprint"]
            if pathspecs:
                args.extend(["--", *pathspecs])
            result = self.invoke(*args)
            self.assert_ok(result, "check_cache fingerprint")
            value = result.stdout.strip()
            self.assertRegex(value, r"^[0-9a-f]{64}$")
            return value

        fp0 = fingerprint()
        source = self.root / "crates" / "a" / "src" / "lib.rs"
        old_mtime = 946684800
        original = source.read_text()
        source.write_text(original + "\n// content change\n")
        os.utime(source, (old_mtime, old_mtime))
        fp1 = fingerprint()
        self.assertNotEqual(fp0, fp1, "content change with old mtime did not change the hash")

        untracked = self.root / "notes.txt"
        untracked.write_text("untracked\n")
        fp2 = fingerprint()
        self.assertNotEqual(fp1, fp2, "untracked non-ignored file did not change the hash")

        ignored = self.root / "target" / "ignored.txt"
        ignored.parent.mkdir(parents=True, exist_ok=True)
        ignored.write_text("ignored\n")
        self.assertEqual(
            fingerprint(), fp2, "ignored target/ file changed the hash"
        )

        a_pathspec = fingerprint("crates/a")
        other = self.root / "crates" / "b" / "src" / "lib.rs"
        other.write_text(other.read_text() + "\n// b change\n")
        self.assertEqual(
            fingerprint("crates/a"), a_pathspec, "pathspec hashed a file outside its paths"
        )
        source.write_text(source.read_text() + "// second change\n")
        self.assertNotEqual(
            fingerprint("crates/a"), a_pathspec, "pathspec missed a change inside its paths"
        )

    def assert_no_path_package_entries(self, target: Path, label: str) -> None:
        bad = re.compile(r"^(lib)?(a|b)[-._]")
        for rel in (
            "debug/build",
            "debug/deps",
            "debug/.fingerprint",
            "debug/incremental",
            "debug/doc",
            "doc",
        ):
            directory = target / rel
            if not directory.exists():
                continue
            for entry in directory.rglob("*"):
                self.assertIsNone(
                    bad.match(entry.name),
                    f"{label} kept path-package entry {entry.relative_to(target)}",
                )

    def test_5_seed_and_promote_strip_property(self) -> None:
        # clean-strip runs on every host: build a target and strip it directly.
        direct_target = self.scratch / "direct-target"
        build = subprocess.run(
            ["cargo", "build"],
            cwd=str(self.root),
            env=self.make_env(extra={"CARGO_TARGET_DIR": str(direct_target)}),
            capture_output=True,
            text=True,
        )
        self.assert_ok(build, "direct cargo build for clean-strip")
        strip = self.invoke("clean-strip", str(direct_target), str(self.root))
        self.assert_ok(strip, "clean-strip")
        self.assert_no_path_package_entries(direct_target, "clean-strip target")

        if sys.platform != "darwin":
            self.skipTest("seeding is macOS-only")

        build = self.shell_run(self.root, self.cache, "cargo", "build")
        self.assert_ok(build, "cold cargo build through shell-env")
        key = self.key()
        promote = self.invoke("promote")
        self.assert_ok(promote, "promote")
        tmpl = self.cache / "t" / key
        self.assertTrue(tmpl.is_dir(), f"template {tmpl} missing")
        self.assert_no_path_package_entries(tmpl, "template")

        # An absent target B seeds from the template, with its marker and meta.
        b = self.clone_tree("b")
        seed = self.invoke("seed", cwd=b)
        self.assert_ok(seed, "seed B")
        b_target = Path(self.target_dir(cwd=b))
        self.assertTrue(b_target.is_dir(), "seeded target missing")
        marker = b_target / ".forge-seed-key"
        self.assertTrue(marker.is_file(), "seed marker missing")
        self.assertEqual(marker.read_text().strip().split("|"), [key, str(tmpl)])
        meta = b_target.parent / "meta"
        self.assertTrue(meta.is_file(), "meta file missing")
        meta_text = meta.read_text()
        self.assertIn("workspace=root", meta_text)
        self.assertIn(f"target={b_target}", meta_text)

        # A second seed leaves the target unchanged.
        sentinel = b_target / "sentinel-keep"
        sentinel.write_text("keep\n")
        before = marker.read_text()
        self.assert_ok(self.invoke("seed", cwd=b), "second seed")
        self.assertEqual(sentinel.read_text(), "keep\n")
        self.assertEqual(marker.read_text(), before)

        # A mismatched key (different RUSTFLAGS) does not seed.
        c = self.clone_tree("c")
        c_env = self.make_env(extra={"RUSTFLAGS": "-C opt-level=1"})
        self.assert_ok(self.invoke("seed", cwd=c, env=c_env), "mismatched seed")
        c_target = Path(self.target_dir(cwd=c))
        self.assertFalse(
            (c_target / ".forge-seed-key").exists(), "seed ran under a mismatched key"
        )
        self.assertFalse(c_target.exists(), "mismatched seed created a target")

        # A pre-existing non-empty target is left untouched.
        d = self.clone_tree("d")
        d_target = Path(self.target_dir(cwd=d))
        d_target.mkdir(parents=True)
        (d_target / "existing.txt").write_text("mine\n")
        self.assert_ok(self.invoke("seed", cwd=d), "seed over non-empty target")
        self.assertEqual((d_target / "existing.txt").read_text(), "mine\n")
        self.assertFalse((d_target / ".forge-seed-key").exists())
        self.assertFalse((d_target / "debug").exists())

    @unittest.skipUnless(sys.platform == "darwin", "seeding is macOS-only")
    def test_6_seed_compiles_worktree_sources_with_old_mtimes(self) -> None:
        # Tree A builds a() = 99 and promotes.
        (self.root / "crates" / "a" / "src" / "lib.rs").write_text(
            crate_a_lib(99, "a_is_99")
        )
        (self.root / "crates" / "b" / "src" / "lib.rs").write_text(
            crate_b_lib(100, "b_is_100")
        )
        self.git_commit("a is 99")
        build = self.shell_run(self.root, self.cache, "cargo", "build")
        self.assert_ok(build, "build A")
        key = self.key()
        self.assert_ok(self.invoke("promote"), "promote A")
        tmpl = self.cache / "t" / key
        self.assertTrue(tmpl.is_dir())

        # Tree B: same commit and manifests, a() = 41 with a test asserting 41,
        # every source's mtime set to 2000-01-01 (older than the template).
        b = self.clone_tree("b")
        (b / "crates" / "a" / "src" / "lib.rs").write_text(
            crate_a_lib(41, "a_is_41")
        )
        (b / "crates" / "b" / "src" / "lib.rs").write_text(
            crate_b_lib(42, "b_is_42")
        )
        old = 946684800  # 2000-01-01
        for path in b.rglob("*"):
            if ".git" in path.parts:
                continue
            if path.is_file():
                os.utime(path, (old, old))

        self.assert_ok(self.invoke("seed", cwd=b), "seed B")
        b_target = Path(self.target_dir(cwd=b))
        self.assertTrue((b_target / ".forge-seed-key").is_file(), "B was not seeded")

        test = self.shell_run(b, self.cache, "cargo", "test")
        self.assert_ok(test, "cargo test in seeded B")
        self.assertIn("a_is_41", test.stdout)
        self.assertNotIn("a_is_99", test.stdout)
        self.assertIn("b_is_42", test.stdout)

        # A normal-mtime edit afterwards must show the new output.
        (b / "crates" / "a" / "src" / "lib.rs").write_text(
            crate_a_lib(52, "a_is_52")
        )
        (b / "crates" / "b" / "src" / "lib.rs").write_text(
            crate_b_lib(53, "b_is_53")
        )
        edited = self.shell_run(b, self.cache, "cargo", "test")
        self.assert_ok(edited, "cargo test after editing B")
        self.assertIn("a_is_52", edited.stdout)
        self.assertNotIn("a_is_41", edited.stdout)
        self.assertIn("b_is_53", edited.stdout)

    @unittest.skipUnless(sys.platform == "darwin", "seeding is macOS-only")
    def test_7_promote_and_concurrency(self) -> None:
        # A target with no build dir promotes nothing.
        cache1 = self.scratch / "cache1"
        key1 = self.key(cache=cache1)
        target1 = Path(self.target_dir(cache=cache1))
        (target1 / "debug" / "deps").mkdir(parents=True)
        (target1 / "debug" / "deps" / "note.txt").write_text("x\n")
        output_mtime = time.time() - 50
        os.utime(target1 / "debug", (output_mtime, output_mtime))
        (target1.parent / "meta").write_text(
            f"worktree={self.root}\nworkspace=root\ntarget={target1}\n"
            f"created=1\nkey={key1}\nkeyed_at={int(time.time()) - 100}\n"
        )
        empty = self.invoke("promote", cache=cache1)
        self.assert_ok(empty, "promote without build dir")
        self.assertIn(
            f"[cache] promote skipped: no build output in {target1} (key {key1})",
            empty.stderr,
        )
        self.assertNotIn("[cache] promoting", empty.stderr)
        tdir1 = cache1 / "t"
        self.assertFalse(
            tdir1.exists() and any(tdir1.iterdir()), "promoted without a build dir"
        )

        # Promote clones and strips once; a second promote leaves it.
        cache2 = self.scratch / "cache2"
        build = self.shell_run(self.root, cache2, "cargo", "build")
        self.assert_ok(build, "build for promote")
        key = self.key(cache=cache2)
        self.assert_ok(self.invoke("promote", cache=cache2), "first promote")
        tmpl = cache2 / "t" / key
        self.assertTrue(tmpl.is_dir())
        snapshot = sorted(str(p.relative_to(tmpl)) for p in tmpl.rglob("*"))
        live_target = Path(self.target_dir(cache=cache2))
        (live_target / "debug" / "extra-sentinel").write_text("x\n")
        self.assert_ok(self.invoke("promote", cache=cache2), "second promote")
        self.assertEqual(
            sorted(str(p.relative_to(tmpl)) for p in tmpl.rglob("*")),
            snapshot,
            "second promote changed the template",
        )
        self.assertFalse((tmpl / "debug" / "extra-sentinel").exists())

        # Two promotes started together leave exactly one template and no
        # staging dirs.
        cache3 = self.scratch / "cache3"
        build = self.shell_run(self.root, cache3, "cargo", "build")
        self.assert_ok(build, "build for concurrent promote")
        env3 = self.make_env(cache=cache3)
        procs = [
            subprocess.Popen(
                [str(SCRIPT), "promote"],
                cwd=str(self.root),
                env=env3,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
            )
            for _ in range(2)
        ]
        promoted_lines = []
        for proc in procs:
            out, err = proc.communicate(timeout=120)
            self.assertEqual(proc.returncode, 0, out + err)
            promoted_lines.extend(
                line for line in err.splitlines() if "[cache] template promoted" in line
            )
        self.assertEqual(
            len(promoted_lines), 1, f"promote lines: {promoted_lines}"
        )
        entries = sorted(p.name for p in (cache3 / "t").iterdir())
        self.assertEqual(entries, [key], f"concurrent promote left {entries}")
        tmpl3 = cache3 / "t" / key
        tmp_nested = [p for p in tmpl3.rglob("*") if p.name.startswith(".tmp.")]
        self.assertEqual(tmp_nested, [], f"staging path nested in template: {tmp_nested}")
        self.assertEqual(
            sorted(str(p.relative_to(tmpl3)) for p in tmpl3.rglob("*")),
            snapshot,
            "concurrent promote template differs from a single promote",
        )

        # A dead-owner template lock is reclaimed promptly instead of waiting.
        cache5 = self.scratch / "cache5"
        build = self.shell_run(self.root, cache5, "cargo", "build")
        self.assert_ok(build, "build for dead-lock promote")
        key5 = self.key(cache=cache5)
        lock5 = cache5 / "t" / f".lock.{key5}"
        lock5.mkdir(parents=True)
        dead = subprocess.Popen(["true"])
        dead.wait()
        (lock5 / "pid").write_text(f"{dead.pid}\n")
        start = time.monotonic()
        self.assert_ok(self.invoke("promote", cache=cache5), "promote dead lock")
        self.assertLess(time.monotonic() - start, 5.0, "dead-owner lock stalled promote")
        self.assertTrue(
            (cache5 / "t" / key5).is_dir(), "promote did not reclaim the dead lock"
        )
        self.assertFalse(lock5.exists(), "dead-owner lock kept after promote")

        # Two shell-env calls on an absent target leave one complete target,
        # with its marker and no nested template path.
        cache4 = self.scratch / "cache4"
        build = self.shell_run(self.root, cache4, "cargo", "build")
        self.assert_ok(build, "build for concurrent seed")
        self.assert_ok(self.invoke("promote", cache=cache4), "promote for concurrent seed")
        tmpl4 = cache4 / "t" / key
        self.assertTrue(tmpl4.is_dir())
        b = self.clone_tree("b")
        env4 = self.make_env(cache=cache4)
        procs = [
            subprocess.Popen(
                [str(SCRIPT), "shell-env"],
                cwd=str(b),
                env=env4,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
            )
            for _ in range(2)
        ]
        for proc in procs:
            out, err = proc.communicate(timeout=120)
            self.assertEqual(proc.returncode, 0, out + err)
            self.assertIn("export CARGO_TARGET_DIR=", out)
        b_target = Path(self.target_dir(cwd=b, cache=cache4))
        marker = b_target / ".forge-seed-key"
        self.assertEqual(marker.read_text().strip().split("|"), [key, str(tmpl4)])
        template_meta = {
            ".forge-template-src",
            ".forge-template-refs",
            ".forge-template-binrefs",
            ".forge-template-rerun",
        }
        tmpl_names = {p.name for p in tmpl4.iterdir()} - template_meta
        self.assertTrue(tmpl_names <= {p.name for p in b_target.iterdir()})
        self.assertFalse(template_meta & {p.name for p in b_target.iterdir()})
        self.assertFalse((b_target / key).exists(), "nested template path in target")
        nested = list(b_target.rglob(key))
        self.assertEqual(nested, [], f"nested template path entries: {nested}")

    def test_8_gc_and_status(self) -> None:
        cache = self.cache
        key_root = self.key("root")
        key_shell = self.key("shell")
        ref_key = "aaaaaaaaaaaaaaaa"
        while ref_key in (key_root, key_shell):
            ref_key = "c" + ref_key[1:]
        dead_key = "bbbbbbbbbbbbbbbb"
        while dead_key in (key_root, key_shell, ref_key):
            dead_key = "d" + dead_key[1:]
        tdir = cache / "t"
        for name in (key_root, key_shell, ref_key, dead_key):
            d = tdir / name
            d.mkdir(parents=True, exist_ok=True)
            (d / "payload").write_text("x" * 1024)

        live_dir = self.root
        live_w = cache / "w" / "111111111111"
        live_target = live_w / "target"
        live_target.mkdir(parents=True)
        (live_target / "file").write_text("live" * 128)
        link_cache = self.scratch / "cache-link"
        link_cache.symlink_to(cache)
        (live_target / ".forge-seed-key").write_text(
            f"{ref_key}|{link_cache / 't' / ref_key}\n"
        )
        (live_w / "meta").write_text(
            f"worktree={live_dir}\nworkspace=root\ntarget={live_target}\n"
            f"created=1\ntemplate={tdir / ref_key}\n"
        )

        dead_dir = self.scratch / "dead-worktree"
        dead_dir.mkdir()
        dead_w = cache / "w" / "222222222222"
        dead_target = dead_w / "target"
        dead_target.mkdir(parents=True)
        (dead_target / "junk").write_text("junk")
        (dead_w / "meta").write_text(
            f"worktree={dead_dir}\nworkspace=root\ntarget={dead_target}\ncreated=1\n"
        )
        shutil.rmtree(dead_dir)

        dead2_w = cache / "w" / "333333333333"
        dead2_w.mkdir(parents=True)
        (dead2_w / "meta").write_text(
            f"worktree={self.scratch / 'gone-worktree'}\nworkspace=root\n"
            f"target={dead2_w / 'target'}\ncreated=1\n"
        )

        stale = tdir / ".tmp.deadkey.999"
        stale.mkdir()
        (stale / "partial").write_text("x")
        old = time.time() - 3 * 86400
        os.utime(stale, (old, old))
        # Age-boundary staging fixtures for the -mtime +0 sweep: 25 hours is
        # past the one-day floor (the old -mtime +1 kept it); 12 hours stays.
        stale_25h = tdir / ".tmp.aged25h"
        stale_25h.mkdir()
        (stale_25h / "partial").write_text("x")
        fresh_12h = tdir / ".tmp.fresh12h"
        fresh_12h.mkdir()
        (fresh_12h / "partial").write_text("x")
        aged25 = time.time() - 25 * 3600
        fresh12 = time.time() - 12 * 3600
        os.utime(stale_25h, (aged25, aged25))
        os.utime(fresh_12h, (fresh12, fresh12))

        nm = cache / "nm"
        now = time.time()
        for i, name in enumerate(("oldest", "middle", "newest")):
            d = nm / name
            d.mkdir(parents=True)
            (d / "pkg").write_text(name)
            os.utime(d, (now - 300 + i * 100, now - 300 + i * 100))

        results = cache / "results" / "script-tests"
        results.mkdir(parents=True)
        old_result = results / "old.ok"
        old_result.write_text("old")
        result_old = time.time() - 20 * 86400
        os.utime(old_result, (result_old, result_old))
        fresh_result = cache / "results" / "client-test" / "fresh.ok"
        fresh_result.parent.mkdir(parents=True)
        fresh_result.write_text("fresh")
        # Age-boundary result markers for the -mtime +13 sweep: 14.5 days is
        # past the 14-day floor (the old -mtime +14 kept it); 13.5 days stays.
        aged_result = results / "aged145.ok"
        aged_result.write_text("aged")
        result_aged = time.time() - 14 * 86400 - 12 * 3600
        os.utime(aged_result, (result_aged, result_aged))
        kept_result = results / "kept135.ok"
        kept_result.write_text("kept")
        result_kept = time.time() - 13 * 86400 - 12 * 3600
        os.utime(kept_result, (result_kept, result_kept))

        dry = self.invoke("gc", "--dry-run")
        self.assert_ok(dry, "gc --dry-run")
        self.assertIn(f"[gc] would remove dead worktree target {dead_w}", dry.stdout)
        self.assertIn(f"would remove unreferenced template {tdir / dead_key}", dry.stdout)
        self.assertIn("would remove stale staging dir", dry.stdout)
        self.assertTrue(dead_w.exists(), "--dry-run removed a dead target")
        self.assertTrue((tdir / dead_key).is_dir(), "--dry-run removed a template")
        self.assertTrue(stale.exists(), "--dry-run removed a staging dir")
        self.assertIn(
            f"[gc] would remove stale staging dir {stale_25h}", dry.stdout
        )
        self.assertNotIn(str(fresh_12h), dry.stdout)
        self.assertIn(
            f"[gc] would remove expired result {aged_result}", dry.stdout
        )
        self.assertNotIn(str(kept_result), dry.stdout)
        self.assertTrue(stale_25h.is_dir(), "--dry-run removed a 25h staging dir")
        self.assertTrue(fresh_12h.is_dir(), "--dry-run removed a fresh staging dir")
        self.assertTrue(aged_result.is_file(), "--dry-run removed a 14.5d result")
        self.assertTrue(kept_result.is_file(), "--dry-run removed a 13.5d result")

        real = self.invoke("gc")
        self.assert_ok(real, "gc")
        self.assertFalse(dead_w.exists(), "dead worktree target was not removed")
        self.assertFalse(dead2_w.exists(), "meta-only dead target was not removed")
        self.assertTrue(live_w.exists(), "live worktree target was removed")
        self.assertTrue(live_target.exists(), "live worktree target was removed")
        self.assertTrue((tdir / key_root).is_dir(), "current root template removed")
        self.assertTrue((tdir / key_shell).is_dir(), "current shell template removed")
        self.assertTrue((tdir / ref_key).is_dir(), "referenced template removed")
        self.assertFalse((tdir / dead_key).exists(), "unreferenced template kept")
        self.assertFalse(stale.exists(), "stale staging dir was not removed")
        self.assertTrue((nm / "middle").exists(), "node_modules middle template removed")
        self.assertTrue((nm / "newest").exists(), "node_modules newest template removed")
        self.assertFalse(
            (nm / "oldest").exists(), "node_modules template beyond newest two kept"
        )
        self.assertFalse(old_result.exists(), "expired result marker kept")
        self.assertTrue(fresh_result.exists(), "fresh result marker removed")
        self.assertIn(f"[gc] removed stale staging dir {stale_25h}", real.stdout)
        self.assertFalse(stale_25h.exists(), "25h staging dir kept")
        self.assertTrue(fresh_12h.is_dir(), "12h staging dir removed")
        self.assertIn(f"[gc] removed expired result {aged_result}", real.stdout)
        self.assertFalse(aged_result.exists(), "14.5d result marker kept")
        self.assertTrue(kept_result.is_file(), "13.5d result marker removed")

        # Over the cap with a live target kept: names the root and exits non-zero.
        cap_env = self.make_env(extra={"FORGE_CHECK_CACHE_MAX_GB": "0"})
        over = self.invoke("gc", env=cap_env)
        self.assertNotEqual(over.returncode, 0, "gc did not fail over the cap")
        self.assertIn(str(cache), over.stderr)
        self.assertIn("FORGE_CHECK_CACHE_MAX_GB=0", over.stderr)
        self.assertIn(str(live_target), over.stderr)
        self.assertIn(f"worktree={live_dir}", over.stderr)
        self.assertIn(f"current-key template {tdir / key_root}", over.stderr)
        self.assertTrue(live_w.exists(), "live target removed while over cap")
        self.assertTrue(live_target.exists(), "live target removed while over cap")

        status = self.invoke("status")
        self.assert_ok(status, "status")
        out = status.stdout
        self.assertIn(f"cache root: {cache} (cap 25 GB)", out)
        self.assertIn(f"template key (root): {key_root}", out)
        self.assertIn(f"template key (shell): {key_shell}", out)
        self.assertIn(f"  template {key_root} (", out)
        self.assertIn(f"  worktree target {live_w} (", out)
        self.assertIn(f"ws=root {live_dir}", out)

    def test_9_root_trust_and_symlinks(self) -> None:
        # ensure-root creates the root and its layout children mode 0700.
        cache = self.scratch / "trust-cache"
        result = self.invoke("ensure-root", cache=cache)
        self.assert_ok(result, "ensure-root")
        self.assertEqual(result.stdout.strip(), str(cache))
        self.assertTrue(cache.is_dir(), "ensure-root did not create the root")
        self.assertEqual(stat.S_IMODE(cache.stat().st_mode), 0o700)
        for child in ("w", "t", "nm", "results", ".locks"):
            path = cache / child
            self.assertTrue(path.is_dir(), f"{child} missing under created root")
            self.assertEqual(
                stat.S_IMODE(path.stat().st_mode), 0o700, f"{child} mode is not 0700"
            )

        # A symlinked root is rejected: every entry point degrades with rc 0
        # and touches nothing inside the link target.
        real_root = self.scratch / "real-root"
        real_root.mkdir()
        os.chmod(real_root, 0o700)
        link_root = self.scratch / "link-root"
        link_root.symlink_to(real_root)
        self.assertNotEqual(
            self.invoke("ensure-root", cache=link_root).returncode,
            0,
            "ensure-root accepted a symlinked root",
        )
        self.assertIn("symlink", self.invoke("ensure-root", cache=link_root).stderr)
        b = self.clone_tree("trust-b")
        self.assert_ok(self.invoke("seed", cwd=b, cache=link_root), "seed on symlink root")
        self.assert_ok(self.invoke("promote", cache=link_root), "promote on symlink root")
        gc_link = self.invoke("gc", cache=link_root)
        self.assert_ok(gc_link, "gc on symlink root")
        self.assertIn("nothing to reclaim", gc_link.stdout)
        shell_link = self.invoke("shell-env", cwd=b, cache=link_root)
        self.assert_ok(shell_link, "shell-env on symlink root")
        self.assertEqual(shell_link.stdout, "")
        self.assertEqual(list(real_root.iterdir()), [], "symlinked root was written through")

        # A group/other-writable root is rejected even with artifacts in it.
        bad = self.scratch / "unsafe-cache"
        bad_tmpl = bad / "t" / "deadbeefdeadbeef"
        bad_tmpl.mkdir(parents=True)
        artifact = bad_tmpl / "artifact"
        artifact.write_text("planted\n")
        os.chmod(artifact, 0o644)
        os.chmod(bad_tmpl, 0o755)
        os.chmod(bad, 0o777)
        self.addCleanup(lambda: os.chmod(bad, 0o700))
        bad_ensure = self.invoke("ensure-root", cache=bad)
        self.assertNotEqual(bad_ensure.returncode, 0, "ensure-root accepted 0777 root")
        self.assertIn("writable", bad_ensure.stderr)
        self.assert_ok(self.invoke("seed", cwd=b, cache=bad), "seed on unsafe root")
        if sys.platform == "darwin":
            bad_target = Path(self.target_dir(cwd=b, cache=bad))
            self.assertFalse(
                (bad_target / ".forge-seed-key").exists(), "seed served an unsafe root"
            )
        self.assert_ok(self.invoke("promote", cache=bad), "promote on unsafe root")
        self.assertEqual(sorted(p.name for p in (bad / "t").iterdir()), ["deadbeefdeadbeef"])
        bad_gc = self.invoke("gc", cache=bad)
        self.assert_ok(bad_gc, "gc on unsafe root")
        self.assertIn("nothing to reclaim", bad_gc.stdout)
        self.assertTrue(bad_tmpl.is_dir(), "gc touched an unsafe root")
        bad_shell = self.invoke("shell-env", cwd=b, cache=bad)
        self.assert_ok(bad_shell, "shell-env on unsafe root")
        self.assertEqual(bad_shell.stdout, "")
        bad_status = self.invoke("status", cache=bad)
        self.assert_ok(bad_status, "status on unsafe root")
        self.assertIn("(unsafe)", bad_status.stdout)

        if sys.platform != "darwin":
            self.skipTest("seeding is macOS-only")

        # A symlinked template directory is never used.
        safe = self.scratch / "safe-cache"
        self.assert_ok(self.invoke("ensure-root", cache=safe), "ensure-root safe")
        key = self.key(cache=safe)
        outside_tmpl = self.scratch / "outside-tmpl"
        outside_tmpl.mkdir()
        (outside_tmpl / "payload.txt").write_text("outside\n")
        (safe / "t" / key).symlink_to(outside_tmpl)
        sb = self.clone_tree("trust-symtmpl")
        sb_target = Path(self.target_dir(cwd=sb, cache=safe))
        self.assert_ok(self.invoke("seed", cwd=sb, cache=safe), "seed with symlink template")
        self.assertFalse(sb_target.exists(), "seed followed a symlinked template dir")

        # A symlinked marker is treated as a miss: seeding replaces the link
        # and copies the real template.
        (safe / "t" / key).unlink()
        real_tmpl = safe / "t" / key
        real_tmpl.mkdir()
        (real_tmpl / "payload.txt").write_text("template\n")
        (real_tmpl / ".forge-template-src").write_text("/tmp/old-template-target\n")
        sc = self.clone_tree("trust-symmarker")
        sc_target = Path(self.target_dir(cwd=sc, cache=safe))
        sc_target.mkdir(parents=True)
        fake_key = self.scratch / "fake-marker"
        fake_key.write_text(f"{key}|{real_tmpl}\n")
        (sc_target / ".forge-seed-key").symlink_to(fake_key)
        self.assert_ok(self.invoke("seed", cwd=sc, cache=safe), "seed with symlink marker")
        marker = sc_target / ".forge-seed-key"
        self.assertFalse(marker.is_symlink(), "seed trusted a symlinked marker")
        self.assertEqual(marker.read_text().strip(), f"{key}|{real_tmpl}")
        self.assertEqual((sc_target / "payload.txt").read_text(), "template\n")
        self.assertEqual(
            stat.S_IMODE(marker.stat().st_mode) & 0o077, 0, "marker is group/other accessible"
        )

    def host_triple(self) -> str:
        out = subprocess.run(
            ["rustc", "-vV"], env=self.make_env(), capture_output=True, text=True
        )
        self.assertEqual(out.returncode, 0, out.stderr)
        for line in out.stdout.splitlines():
            if line.startswith("host: "):
                return line.split(": ", 1)[1].strip()
        self.fail("rustc -vV printed no host triple")

    def test_10_build_target_triple_profiles_and_cargo_config(self) -> None:
        host = self.host_triple()
        triple_target = self.scratch / "triple-target"
        env = self.make_env(
            extra={
                "CARGO_TARGET_DIR": str(triple_target),
                "CARGO_BUILD_TARGET": host,
            }
        )
        build = subprocess.run(
            ["cargo", "build"],
            cwd=str(self.root),
            env=env,
            capture_output=True,
            text=True,
        )
        self.assert_ok(build, "cargo build with CARGO_BUILD_TARGET")
        triple_prof = triple_target / host / "debug"
        self.assertTrue(triple_prof.is_dir(), f"triple profile dir missing: {triple_prof}")
        strip = self.invoke("clean-strip", str(triple_target), str(self.root), env=env)
        self.assert_ok(strip, "clean-strip triple target")
        bad = re.compile(r"^(lib)?(a|b)[-._]")
        for rel in ("build", "deps", ".fingerprint", "incremental"):
            directory = triple_prof / rel
            if not directory.exists():
                continue
            for entry in directory.rglob("*"):
                self.assertIsNone(
                    bad.match(entry.name),
                    f"triple clean-strip kept {entry.relative_to(triple_target)}",
                )
        uplift = re.compile(r"^(?:lib)?(?:a|b)(?:-[0-9a-f]{16})?(?:\..*)?$")
        for entry in triple_prof.rglob("*"):
            self.assertIsNone(
                uplift.match(entry.name),
                f"triple clean-strip kept uplifted {entry.relative_to(triple_target)}",
            )

        base = self.key()
        config = self.root / ".cargo" / "config.toml"
        original = config.read_text() if config.is_file() else None
        config.write_text((original or "") + "[build]\nrustc-wrapper = \"\"\n")
        try:
            self.assertNotEqual(
                self.key(), base, ".cargo/config.toml does not change the key"
            )
        finally:
            if original is None:
                config.unlink()
                config.parent.rmdir()
            else:
                config.write_text(original)
        self.assertEqual(self.key(), base, "restoring .cargo/config.toml changed the key")

        if sys.platform == "darwin":
            cache = self.scratch / "cache-triple"
            triple_env = self.make_env(
                cache=cache, extra={"CARGO_BUILD_TARGET": host}
            )
            build = self.shell_run(
                self.root, cache, "cargo", "build", extra={"CARGO_BUILD_TARGET": host}
            )
            self.assert_ok(build, "build with CARGO_BUILD_TARGET through shell-env")
            key = self.key(cwd=self.root, cache=cache, env=triple_env)
            self.assert_ok(
                self.invoke("promote", env=triple_env), "promote triple target"
            )
            self.assertTrue(
                (cache / "t" / key).is_dir(),
                "a build under <triple>/debug was not promoted",
            )

    @unittest.skipUnless(sys.platform == "darwin", "seeding is macOS-only")
    def test_11_seed_relocates_template_paths(self) -> None:
        buildrs = self.root / "crates" / "a" / "build.rs"
        buildrs.write_text(
            "fn main() {\n"
            '    let out = std::env::var("OUT_DIR").unwrap();\n'
            '    println!("cargo:rustc-link-search=native={}", out);\n'
            '    println!("cargo:rerun-if-changed=build.rs");\n'
            "}\n"
        )
        self.git_commit("add build script")
        cache = self.scratch / "cache-reloc"
        tree_a = self.clone_tree("tree-a")
        a_target = Path(self.target_dir(cwd=tree_a, cache=cache))
        build = self.shell_run(tree_a, cache, "cargo", "build")
        self.assert_ok(build, "build tree A")
        text_out = (
            a_target / "debug" / "build" / "textcrate" / "0000000000000000" / "out"
        )
        bin_out = (
            a_target / "debug" / "build" / "bincrate" / "1111111111111111" / "out"
        )
        text_out.mkdir(parents=True)
        bin_out.mkdir(parents=True)
        (text_out / "info.txt").write_text(
            f"out={a_target}/debug/build/textcrate\n"
        )
        (bin_out / "bin.dat").write_bytes(b"\0" + str(a_target).encode() + b"\0")
        # CMake writes some build-tree files read-only; relocation must
        # rewrite them and restore their original mode and mtime.
        os.chmod(text_out / "info.txt", 0o444)
        os.chmod(bin_out / "bin.dat", 0o444)
        os.utime(bin_out / "bin.dat", (946684800, 946684800))
        os.utime(text_out / "info.txt", (946684800, 946684800))
        old_fp_run = a_target / "debug" / ".fingerprint" / "bincrate-0123456789abcdef"
        old_fp_run.mkdir(parents=True)
        (old_fp_run / "run").write_text("stale\n")
        key = self.key(cwd=tree_a, cache=cache)
        self.assert_ok(
            self.invoke("promote", cwd=tree_a, cache=cache), "promote tree A"
        )
        tmpl = cache / "t" / key
        self.assertTrue(tmpl.is_dir(), "template missing after promote")
        self.assertEqual(
            (tmpl / ".forge-template-src").read_text().strip(), str(a_target)
        )
        text_rel = "debug/build/textcrate/0000000000000000/out/info.txt"
        refs = (tmpl / ".forge-template-refs").read_text().splitlines()
        self.assertIn(text_rel, refs)
        self.assertNotIn(".forge-template-src", refs)
        self.assertIn(
            "bincrate", (tmpl / ".forge-template-rerun").read_text().splitlines()
        )
        self.assertIn(
            "bincrate\tdebug/build/bincrate/1111111111111111/out/bin.dat",
            (tmpl / ".forge-template-binrefs").read_text().splitlines(),
        )

        shutil.rmtree(tree_a)
        shutil.rmtree(a_target)
        tree_b = self.clone_tree("tree-b")
        b_target = Path(self.target_dir(cwd=tree_b, cache=cache))
        self.assertNotEqual(b_target, a_target)
        self.assertEqual(
            len(str(b_target)),
            len(str(a_target)),
            "same-cache-root targets must have equal byte length",
        )
        seed = self.invoke("seed", cwd=tree_b, cache=cache)
        self.assert_ok(seed, "seed tree B")
        self.assertEqual(seed.stderr, "", "seed printed to stderr")
        self.assertTrue((b_target / ".forge-seed-key").is_file(), "tree B not seeded")
        self.assertTrue((tmpl / ".forge-template-src").is_file())
        for meta in (
            ".forge-template-src",
            ".forge-template-refs",
            ".forge-template-binrefs",
            ".forge-template-rerun",
        ):
            self.assertFalse(
                (b_target / meta).exists(), f"{meta} leaked into the seeded target"
            )
        old_b = str(a_target).encode()
        for path in b_target.rglob("*"):
            if path.is_file():
                self.assertNotIn(
                    old_b, path.read_bytes(), f"stale tree A path in {path}"
                )
        info = b_target / text_rel
        self.assertTrue(info.is_file(), "text reference file missing")
        self.assertIn(str(b_target), info.read_text())
        self.assertEqual(
            stat.S_IMODE(info.stat().st_mode),
            0o444,
            "text reference mode changed",
        )
        self.assertEqual(
            int(info.stat().st_mtime),
            946684800,
            "text reference mtime changed",
        )
        bin_file = (
            b_target
            / "debug"
            / "build"
            / "bincrate"
            / "1111111111111111"
            / "out"
            / "bin.dat"
        )
        self.assertTrue(bin_file.is_file(), "binary reference file missing")
        self.assertEqual(
            bin_file.read_bytes(),
            b"\0" + str(b_target).encode() + b"\0",
            "binary reference was not rewritten to the seeded target",
        )
        self.assertEqual(
            stat.S_IMODE(bin_file.stat().st_mode),
            0o444,
            "binary reference mode changed",
        )
        self.assertEqual(
            int(bin_file.stat().st_mtime),
            946684800,
            "binary reference mtime changed",
        )
        self.assertTrue(
            (b_target / "debug" / "build" / "bincrate").is_dir(),
            "equal-length seed dropped the rerun crate build dir",
        )
        self.assertTrue(
            (b_target / "debug" / ".fingerprint" / "bincrate-0123456789abcdef" / "run").is_file(),
            "equal-length seed dropped the rerun crate run fingerprint",
        )
        test = self.shell_run(tree_b, cache, "cargo", "test")
        self.assert_ok(test, "cargo test in seeded tree B")
        self.assertIn("b_is_8", test.stdout)

    def test_12_gc_node_modules_word_safe_and_confined(self) -> None:
        cache = self.scratch / "cache with space"
        self.assert_ok(self.invoke("ensure-root", cache=cache), "ensure-root")
        decoy = self.scratch / "cache"
        decoy.mkdir()
        (decoy / "keep.txt").write_text("do not delete\n")
        nm = cache / "nm"
        now = time.time()
        for i, name in enumerate(("oldest tmpl", "middle tmpl", "newest tmpl")):
            d = nm / name
            d.mkdir(parents=True)
            (d / "pkg").write_text(name)
            os.utime(d, (now - 300 + i * 100, now - 300 + i * 100))
        link = nm / "linked"
        link.symlink_to(decoy)

        dry = self.invoke("gc", "--dry-run", cache=cache)
        self.assert_ok(dry, "gc --dry-run spaced root")
        self.assertIn("would remove unreferenced node_modules template", dry.stdout)
        self.assertTrue((nm / "oldest tmpl").is_dir(), "--dry-run removed nm template")
        self.assertTrue(decoy.is_dir(), "--dry-run deleted decoy sibling")

        real = self.invoke("gc", cache=cache)
        self.assert_ok(real, "gc spaced root")
        self.assertFalse(
            (nm / "oldest tmpl").exists(), "old node_modules template kept"
        )
        self.assertTrue(
            (nm / "middle tmpl").is_dir(), "node_modules middle template removed"
        )
        self.assertTrue(
            (nm / "newest tmpl").is_dir(), "node_modules newest template removed"
        )
        self.assertTrue(decoy.is_dir(), "decoy sibling deleted by gc")
        self.assertEqual((decoy / "keep.txt").read_text(), "do not delete\n")
        self.assertTrue(link.is_symlink(), "symlink node_modules entry removed")

        # Dot-prefixed staging and lock entries are not node_modules templates:
        # they neither count toward the newest-two ranking nor get removed.
        older = nm / "older tmpl"
        older.mkdir()
        (older / "pkg").write_text("older")
        stamp = time.time() - 600
        os.utime(older, (stamp, stamp))
        tmp_entry = nm / ".tmp.template.1234"
        tmp_entry.mkdir()
        (tmp_entry / "pkg").write_text("staging")
        lock_entry = nm / ".lock.template"
        lock_entry.mkdir()
        fresh = time.time()
        for path in (tmp_entry, lock_entry):
            os.utime(path, (fresh, fresh))

        dry_dot = self.invoke("gc", "--dry-run", cache=cache)
        self.assert_ok(dry_dot, "gc --dry-run with dot nm entries")
        self.assertIn(
            f"would remove unreferenced node_modules template {older}",
            dry_dot.stdout,
        )
        for skipped in (tmp_entry, lock_entry):
            self.assertNotIn(
                f"would remove unreferenced node_modules template {skipped}",
                dry_dot.stdout,
            )
        self.assertTrue(older.is_dir(), "--dry-run removed an nm template")

        real_dot = self.invoke("gc", cache=cache)
        self.assert_ok(real_dot, "gc with dot nm entries")
        self.assertIn(
            f"[gc] removed unreferenced node_modules template {older}",
            real_dot.stdout,
        )
        self.assertFalse(older.exists(), "older real nm template kept")
        for kept in (tmp_entry, lock_entry):
            self.assertTrue(kept.is_dir(), f"dot nm entry removed: {kept}")
        self.assertTrue((nm / "middle tmpl").is_dir(), "nm middle template removed")
        self.assertTrue((nm / "newest tmpl").is_dir(), "nm newest template removed")

    def test_13_clean_strip_uplifted_and_boundary_names(self) -> None:
        (self.root / "crates" / "a" / "build.rs").write_text(
            "fn main() {\n"
            '    let out = std::env::var("OUT_DIR").unwrap();\n'
            '    println!("cargo:rustc-link-search=native={}", out);\n'
            "}\n"
        )
        (self.root / "crates" / "a" / "src" / "bin").mkdir()
        (self.root / "crates" / "a" / "src" / "bin" / "transcribe.rs").write_text(
            'fn main() { println!("transcribe"); }\n'
        )
        (self.root / "crates" / "a" / "examples").mkdir()
        (self.root / "crates" / "a" / "examples" / "a-ex.rs").write_text(
            'fn main() { println!("example"); }\n'
        )
        (self.root / "crates" / "a" / "Cargo.toml").write_text(
            CARGO_A_MANIFEST
            + '\n[[bin]]\nname = "transcribe"\npath = "src/bin/transcribe.rs"\n'
            + '\n[[example]]\nname = "a-ex"\npath = "examples/a-ex.rs"\n'
        )
        self.git_commit("add build script, bin and example")

        target = self.scratch / "strip-target"
        env = self.make_env(extra={"CARGO_TARGET_DIR": str(target)})
        build = subprocess.run(
            ["cargo", "build", "--bins", "--examples"],
            cwd=str(self.root),
            env=env,
            capture_output=True,
            text=True,
        )
        self.assert_ok(build, "cargo build --bins --examples")
        doc = subprocess.run(
            ["cargo", "doc", "--no-deps"],
            cwd=str(self.root),
            env=env,
            capture_output=True,
            text=True,
        )
        self.assert_ok(doc, "cargo doc --no-deps")
        debug = target / "debug"
        self.assertTrue((debug / "transcribe").exists(), "bin uplift missing before strip")
        self.assertTrue(
            (debug / "examples" / "a-ex").exists(), "example uplift missing before strip"
        )
        self.assertTrue((target / "doc" / "a").is_dir(), "doc dir missing before strip")

        kept_fp = debug / ".fingerprint" / "transcribe-cpp-sys-0123456789abcdef"
        kept_fp.mkdir(parents=True)
        (kept_fp / "lib-transcribe_cpp_sys").write_text("registry\n")
        kept_build = debug / "build" / "transcribe-cpp-sys-0123456789abcdef"
        kept_build.mkdir(parents=True)
        (kept_build / "out").mkdir()
        dead_build = debug / "build" / "transcribe-0123456789abcdef"
        dead_build.mkdir(parents=True)
        (dead_build / "partial").write_text("x\n")

        strip = self.invoke("clean-strip", str(target), str(self.root), env=env)
        self.assert_ok(strip, "clean-strip")

        names = {"a", "b", "transcribe", "a-ex"}
        variants = set()
        for name in names:
            variants.add(name)
            variants.add(name.replace("-", "_"))
        exts = {"rlib", "rmeta", "d", "a", "dylib", "so"}

        def is_path_artifact(basename: str) -> bool:
            for v in variants:
                if basename in (v, v + ".d"):
                    return True
                if basename.startswith("lib" + v + "."):
                    if basename[len("lib" + v + "."):] in exts:
                        return True
                if re.match(
                    r"^(?:lib)?" + re.escape(v) + r"-[0-9a-f]{16}(?:\..*)?$",
                    basename,
                ):
                    return True
                if re.match(re.escape(v) + r"-[0-9a-z]+$", basename):
                    return True
            return False

        for entry in target.rglob("*"):
            self.assertFalse(
                is_path_artifact(entry.name),
                f"clean-strip kept path-package artifact {entry.relative_to(target)}",
            )
        self.assertTrue(kept_fp.is_dir(), "registry-looking fingerprint was stripped")
        self.assertTrue(kept_build.is_dir(), "registry-looking build dir was stripped")
        self.assertFalse(dead_build.exists(), "hashed path-package build dir was kept")

    def test_14_fingerprint_non_ascii_paths(self) -> None:
        def fingerprint(*pathspecs: str) -> str:
            args = ["fingerprint"]
            if pathspecs:
                args.extend(["--", *pathspecs])
            result = self.invoke(*args)
            self.assert_ok(result, "check_cache fingerprint")
            value = result.stdout.strip()
            self.assertRegex(value, r"^[0-9a-f]{64}$")
            return value

        scripts = self.root / "scripts"
        scripts.mkdir()
        tracked = scripts / "café.json"
        tracked.write_text('{"a": 1}\n')
        self.git_commit("add non-ascii tracked file")
        fp0 = fingerprint()
        sp0 = fingerprint("scripts")
        tracked.write_text('{"a": 2}\n')
        fp1 = fingerprint()
        sp1 = fingerprint("scripts")
        self.assertNotEqual(fp0, fp1, "edited non-ASCII tracked file missed")
        self.assertNotEqual(sp0, sp1, "pathspec non-ASCII tracked file missed")
        untracked = scripts / "naïve café.txt"
        untracked.write_text("one\n")
        fp2 = fingerprint()
        sp2 = fingerprint("scripts")
        self.assertNotEqual(fp1, fp2, "new non-ASCII untracked file missed")
        self.assertNotEqual(sp1, sp2, "pathspec non-ASCII untracked file missed")
        untracked.write_text("two\n")
        fp3 = fingerprint()
        sp3 = fingerprint("scripts")
        self.assertNotEqual(fp2, fp3, "edited non-ASCII untracked file missed")
        self.assertNotEqual(sp2, sp3, "pathspec non-ASCII untracked file missed")

    def test_15_fingerprint_and_key_fail_on_stage_errors(self) -> None:
        tracked = self.root / "unreadable.txt"
        tracked.write_text("secret\n")
        self.git_commit("add unreadable candidate")
        if os.geteuid() != 0:
            os.chmod(tracked, 0)
            try:
                result = self.invoke("fingerprint")
                self.assertNotEqual(
                    result.returncode, 0, "fingerprint ignored an unreadable file"
                )
                self.assertEqual(
                    result.stdout.strip(), "", "fingerprint printed a hash on failure"
                )
            finally:
                os.chmod(tracked, 0o644)

        base_env = self.make_env()
        base_key = self.key(env=base_env)
        for tool in ("rustc", "cargo"):
            with self.subTest(tool=tool):
                shim_dir = self.scratch / f"shim-{tool}"
                shim_dir.mkdir()
                shim = shim_dir / tool
                shim.write_text("#!/bin/sh\nexit 1\n")
                shim.chmod(0o755)
                env = self.make_env()
                env["PATH"] = f"{shim_dir}:{env.get('PATH', '')}"
                result = self.invoke("key", env=env)
                self.assertNotEqual(
                    result.returncode, 0, f"key succeeded with a failing {tool}"
                )
                self.assertEqual(
                    result.stdout.strip(), "", f"key printed output for a failing {tool}"
                )
                self.assertNotEqual(base_key, result.stdout.strip())

    @unittest.skipUnless(sys.platform == "darwin", "seeding is macOS-only")
    def test_16_lock_and_readonly_root(self) -> None:
        cache = self.scratch / "lock-cache"
        self.assert_ok(self.invoke("ensure-root", cache=cache), "ensure-root")
        key = self.key(cache=cache)
        tmpl = cache / "t" / key
        tmpl.mkdir()
        (tmpl / "payload.txt").write_text("template\n")
        (tmpl / ".forge-template-src").write_text("/tmp/old-template-target\n")

        # A regular file at the lock path makes acquisition fail at once.
        b = self.clone_tree("lock-b")
        target_b = Path(self.target_dir(cwd=b, cache=cache))
        parent_b = target_b.parent
        parent_b.mkdir(parents=True)
        lock_b = parent_b / ".lock"
        lock_b.write_text("not a directory\n")
        start = time.monotonic()
        result = self.invoke("seed", cwd=b, cache=cache)
        elapsed = time.monotonic() - start
        self.assert_ok(result, "seed with file at lock path")
        self.assertLess(elapsed, 3.0, "seed polled a non-directory lock path")
        self.assertTrue(lock_b.is_file(), "seed replaced the file at the lock path")
        self.assertFalse(target_b.exists(), "seed copied under a file lock path")
        lock_b.unlink()

        # A dead-owner lock is reclaimed promptly.
        dead = subprocess.Popen(["true"])
        dead.wait()
        lock_b.mkdir()
        (lock_b / "pid").write_text(f"{dead.pid}\n")
        start = time.monotonic()
        self.assert_ok(self.invoke("seed", cwd=b, cache=cache), "seed with dead lock")
        self.assertLess(time.monotonic() - start, 5.0, "dead-owner lock not reclaimed")
        self.assertFalse(lock_b.exists(), "stale dead-owner lock kept")
        self.assertEqual((target_b / "payload.txt").read_text(), "template\n")
        self.assertTrue((target_b / ".forge-seed-key").is_file(), "dead-lock seed missed")

        # An old empty-pid lock is reclaimed.
        c = self.clone_tree("lock-c")
        target_c = Path(self.target_dir(cwd=c, cache=cache))
        parent_c = target_c.parent
        parent_c.mkdir(parents=True)
        lock_c = parent_c / ".lock"
        lock_c.mkdir()
        old = time.time() - 30
        os.utime(lock_c, (old, old))
        start = time.monotonic()
        self.assert_ok(self.invoke("seed", cwd=c, cache=cache), "seed stale empty lock")
        self.assertLess(time.monotonic() - start, 5.0, "stale empty-pid lock not reclaimed")
        self.assertFalse(lock_c.exists(), "stale empty-pid lock kept")
        self.assertTrue((target_c / ".forge-seed-key").is_file(), "stale-lock seed missed")

        # A fresh empty-pid lock is not reclaimed before the grace window.
        d = self.clone_tree("lock-d")
        target_d = Path(self.target_dir(cwd=d, cache=cache))
        parent_d = target_d.parent
        parent_d.mkdir(parents=True)
        lock_d = parent_d / ".lock"
        lock_d.mkdir()
        proc = subprocess.Popen(
            [str(SCRIPT), "seed"],
            cwd=str(d),
            env=self.make_env(cache),
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            start_new_session=True,
        )
        try:
            with self.assertRaises(subprocess.TimeoutExpired):
                proc.wait(timeout=0.8)
            self.assertTrue(lock_d.is_dir(), "fresh empty-pid lock reclaimed before grace")
            self.assertFalse(target_d.exists(), "seeded despite a fresh empty-pid lock")
        finally:
            try:
                os.killpg(proc.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
            proc.communicate(timeout=5)

        # shell-env emits nothing on a read-only root and warns why.
        ro_cache = self.scratch / "ro-cache"
        self.assert_ok(self.invoke("ensure-root", cache=ro_cache), "ensure-root ro")
        os.chmod(ro_cache, 0o500)
        try:
            ro = self.invoke("shell-env", cwd=b, cache=ro_cache)
            self.assert_ok(ro, "shell-env read-only root")
            self.assertEqual(
                ro.stdout, "", "shell-env emitted exports on a read-only root"
            )
            self.assertIn(
                f"[cache] shell-env skipped: cache root {ro_cache} "
                "is not writable",
                ro.stderr,
            )
            ro_seed = self.invoke("seed", cwd=b, cache=ro_cache)
            self.assert_ok(ro_seed, "seed read-only root")
        finally:
            os.chmod(ro_cache, 0o700)

    @unittest.skipUnless(sys.platform == "darwin", "shell-env is macOS-only")
    def test_17_shell_env_workspace_injection(self) -> None:
        inj = self.scratch / "pcs-inj"
        env = self.make_env(
            extra={"FORGE_CHECK_CACHE_WS": f"root; touch {inj}"}
        )
        shell = self.invoke("shell-env", cwd=self.root, env=env)
        self.assert_ok(shell, "shell-env with injected workspace")
        lines = shell.stdout.splitlines()
        self.assertGreaterEqual(len(lines), 3, shell.stdout)
        self.assertEqual(lines[0], "export FORGE_CHECK_CACHE_WS=root")
        eval_proc = subprocess.run(
            ["bash", "-c", 'eval "$1"; printf "%s" "$FORGE_CHECK_CACHE_WS"', "_", shell.stdout],
            cwd=str(self.root),
            env=self.make_env(),
            capture_output=True,
            text=True,
        )
        self.assertEqual(eval_proc.returncode, 0, eval_proc.stderr)
        self.assertEqual(eval_proc.stdout, "root")
        self.assertFalse(inj.exists(), "shell-env eval executed the injected command")

        shell_ws = self.invoke(
            "shell-env",
            cwd=self.root,
            env=self.make_env(extra={"FORGE_CHECK_CACHE_WS": "shell"}),
        )
        self.assert_ok(shell_ws, "shell-env shell workspace")
        ws_lines = shell_ws.stdout.splitlines()
        self.assertEqual(ws_lines[0], "export FORGE_CHECK_CACHE_WS=shell")
        if sys.platform == "darwin":
            self.assertRegex(ws_lines[1], r"^export CARGO_TARGET_DIR=.*/shell/target$")

    def test_18_fingerprint_temp_removed_on_signal(self) -> None:
        tmp = self.scratch / "fp-tmp"
        tmp.mkdir()
        shim_dir = self.scratch / "fp-shim"
        shim_dir.mkdir()
        ready = self.scratch / "fp-ready"
        pidfile = self.scratch / "fp-git-pid"
        real_git = shutil.which("git") or "/usr/bin/git"
        shim = shim_dir / "git"
        shim.write_text(
            "#!/usr/bin/env bash\n"
            'if [ "${1:-}" = "hash-object" ]; then\n'
            f"  echo $$ > {shlex.quote(str(pidfile))}\n"
            f"  : > {shlex.quote(str(ready))}\n"
            "  sleep 30\n"
            "  exit 0\n"
            "fi\n"
            f'exec {shlex.quote(real_git)} "$@"\n'
        )
        shim.chmod(0o755)
        env = self.make_env()
        env["TMPDIR"] = str(tmp)
        env["PATH"] = f"{shim_dir}:{env.get('PATH', '')}"
        proc = subprocess.Popen(
            [str(SCRIPT), "fingerprint"],
            cwd=str(self.root),
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            start_new_session=True,
        )
        try:
            deadline = time.monotonic() + 10
            while (
                not ready.exists()
                and proc.poll() is None
                and time.monotonic() < deadline
            ):
                time.sleep(0.02)
            self.assertTrue(ready.exists(), "git shim never reached hash-object")
            self.assertTrue(
                any(p.name.startswith("forge-fp.") for p in tmp.iterdir()),
                "fingerprint created no temp file in TMPDIR",
            )
            os.killpg(proc.pid, signal.SIGTERM)
            proc.communicate(timeout=5)
        finally:
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            if proc.poll() is None:
                try:
                    proc.communicate(timeout=5)
                except subprocess.TimeoutExpired:
                    pass
            if pidfile.exists():
                try:
                    os.kill(int(pidfile.read_text().strip()), signal.SIGKILL)
                except (ProcessLookupError, ValueError):
                    pass
        leftovers = sorted(p.name for p in tmp.iterdir())
        self.assertEqual(leftovers, [], f"fingerprint temp survived: {leftovers}")

    def test_19_gc_keeps_locked_template(self) -> None:
        cache = self.scratch / "gc-lock-cache"
        self.assert_ok(self.invoke("ensure-root", cache=cache), "ensure-root")
        k_root = self.key("root")
        k_shell = self.key("shell")
        dead = "bbbbbbbbbbbbbbbb"
        while dead in (k_root, k_shell):
            dead = "d" + dead[1:]
        tmpl = cache / "t" / dead
        tmpl.mkdir(parents=True)
        (tmpl / "payload").write_text("x\n")
        lock = cache / "t" / f".lock.{dead}"
        lock.mkdir()
        (lock / "pid").write_text(f"{os.getpid()}\n")
        self.assert_ok(self.invoke("gc", cache=cache), "gc with held template lock")
        self.assertTrue(tmpl.is_dir(), "gc removed a template whose lock is held")
        self.assertTrue(lock.is_dir(), "gc removed a held template lock dir")

    @unittest.skipUnless(sys.platform == "darwin", "seeding is macOS-only")
    def test_20_seed_atomic_staging(self) -> None:
        cache = self.scratch / "stage-cache"
        self.assert_ok(self.invoke("ensure-root", cache=cache), "ensure-root")
        key = self.key(cache=cache)

        b = self.clone_tree("stage-b")
        b_target = Path(self.target_dir(cwd=b, cache=cache))
        self.assert_ok(self.invoke("seed", cwd=b, cache=cache), "seed without template")
        meta = b_target.parent / "meta"
        self.assertTrue(meta.is_file(), "meta not written when no template exists")
        self.assertIn("workspace=root", meta.read_text())
        self.assertFalse(b_target.exists(), "seed created a target with no template")

        tmpl = cache / "t" / key
        tmpl.mkdir(parents=True)
        (tmpl / "payload.txt").write_text("ok\n")
        (tmpl / ".forge-template-src").write_text("/tmp/old-template-target\n")
        blocked = tmpl / "blocked"
        blocked.mkdir()
        (blocked / "secret").write_text("s\n")
        os.chmod(blocked, 0)
        c = self.clone_tree("stage-c")
        c_target = Path(self.target_dir(cwd=c, cache=cache))
        try:
            failed = self.invoke("seed", cwd=c, cache=cache)
            self.assert_ok(failed, "seed with failing copy")
            self.assertIn(
                f"[cache] seed failed for {c_target} (key {key}): copy failed",
                failed.stderr,
            )
            self.assertFalse(c_target.exists(), "failed copy left a partial target")
            leftovers = [
                p.name
                for p in c_target.parent.iterdir()
                if p.name.startswith(".seed.")
            ]
            self.assertEqual(leftovers, [], f"failed copy left staging dirs: {leftovers}")
        finally:
            os.chmod(blocked, 0o755)
        self.assert_ok(self.invoke("seed", cwd=c, cache=cache), "seed after failed copy")
        self.assertTrue((c_target / ".forge-seed-key").is_file(), "later seed missed")
        self.assertEqual((c_target / "payload.txt").read_text(), "ok\n")

        e = self.clone_tree("stage-e")
        e_target = Path(self.target_dir(cwd=e, cache=cache))
        (tmpl / ".forge-template-refs").write_text("missing/file.txt\n")
        reloc_failed = self.invoke("seed", cwd=e, cache=cache)
        self.assert_ok(reloc_failed, "seed with failing relocation")
        self.assertIn(
            f"[cache] seed failed for {e_target} (key {key}): relocation failed",
            reloc_failed.stderr,
        )
        self.assertFalse(e_target.exists(), "failed relocation installed a target")
        e_leftovers = [
            p.name
            for p in e_target.parent.iterdir()
            if p.name.startswith(".seed.")
        ]
        self.assertEqual(
            e_leftovers, [], f"failed relocation left staging dirs: {e_leftovers}"
        )
        (tmpl / ".forge-template-refs").unlink()

        d = self.clone_tree("stage-d")
        d_target = Path(self.target_dir(cwd=d, cache=cache))
        d_target.mkdir(parents=True)
        self.assert_ok(self.invoke("seed", cwd=d, cache=cache), "seed into empty target")
        self.assertTrue(
            (d_target / ".forge-seed-key").is_file(), "empty target dir was not seeded"
        )
        self.assertEqual((d_target / "payload.txt").read_text(), "ok\n")

    def test_21_fingerprint_mode_and_symlink(self) -> None:
        def fingerprint() -> str:
            result = self.invoke("fingerprint")
            self.assert_ok(result, "check_cache fingerprint")
            value = result.stdout.strip()
            self.assertRegex(value, r"^[0-9a-f]{64}$")
            return value

        script = self.root / "run.sh"
        script.write_text("#!/bin/sh\necho hi\n")
        os.chmod(script, 0o755)
        self.git_commit("add executable script")
        fp_exec = fingerprint()
        os.chmod(script, 0o644)
        try:
            fp_plain = fingerprint()
            self.assertNotEqual(fp_exec, fp_plain, "chmod -x did not change the fingerprint")
        finally:
            os.chmod(script, 0o755)
        self.assertEqual(fingerprint(), fp_exec, "restoring mode did not restore fingerprint")

        same_a = self.root / "a.txt"
        same_b = self.root / "b.txt"
        same_a.write_text("same content\n")
        same_b.write_text("same content\n")
        link = self.root / "link.txt"
        link.symlink_to("a.txt")
        self.git_commit("add symlink and targets")
        fp_link_a = fingerprint()
        link.unlink()
        link.symlink_to("b.txt")
        fp_link_b = fingerprint()
        self.assertNotEqual(
            fp_link_a, fp_link_b, "retargeting a symlink did not change the fingerprint"
        )

    def test_22_guards_branches_seed_promote(self) -> None:
        for var in ("CI", "GITHUB_ACTIONS"):
            with self.subTest(guard=var):
                cache = self.scratch / f"guard-{var}"
                b = self.clone_tree(f"guard-tree-{var}")
                env = self.make_env(cache=cache, extra={var: "true"})
                seed = self.invoke("seed", cwd=b, env=env)
                self.assert_ok(seed, "seed under CI guard")
                self.assertEqual(seed.stdout, "")
                self.assertEqual(seed.stderr, "")
                promote = self.invoke("promote", env=env)
                self.assert_ok(promote, "promote under CI guard")
                self.assertEqual(promote.stdout, "")
                self.assertFalse(cache.exists(), f"{var} guard touched the cache root")

        real_uname = shutil.which("uname") or "/usr/bin/uname"
        shim_dir = self.scratch / "guard-uname"
        shim_dir.mkdir()
        shim = shim_dir / "uname"
        shim.write_text(
            "#!/usr/bin/env bash\n"
            'if [ "${1:-}" = "-s" ]; then echo Linux; '
            f'else exec {shlex.quote(real_uname)} "$@"; fi\n'
        )
        shim.chmod(0o755)
        cache_lin = self.scratch / "guard-linux"
        env_lin = self.make_env(cache=cache_lin)
        env_lin["PATH"] = f"{shim_dir}:{env_lin.get('PATH', '')}"
        b_lin = self.clone_tree("guard-linux-tree")
        seed = self.invoke("seed", cwd=b_lin, env=env_lin)
        self.assert_ok(seed, "seed under Linux guard")
        self.assertEqual(seed.stdout, "")
        promote = self.invoke("promote", env=env_lin)
        self.assert_ok(promote, "promote under Linux guard")
        self.assertEqual(promote.stdout, "")
        self.assertFalse(cache_lin.exists(), "Linux guard touched the cache root")

        if sys.platform != "darwin":
            return

        cache = self.scratch / "guard-seed-cache"
        self.assert_ok(self.invoke("ensure-root", cache=cache), "ensure-root")
        key = self.key(cache=cache)
        tmpl = cache / "t" / key
        tmpl.mkdir(parents=True)
        (tmpl / "payload.txt").write_text("template\n")
        (tmpl / ".forge-template-src").write_text("/tmp/old-template-target\n")

        mism = self.clone_tree("guard-mismatch")
        mism_env = self.make_env(cache=cache, extra={"RUSTFLAGS": "-C opt-level=1"})
        self.assert_ok(
            self.invoke("seed", cwd=mism, env=mism_env), "mismatched key seed"
        )
        mism_target = Path(self.target_dir(cwd=mism, cache=cache))
        self.assertFalse(mism_target.exists(), "mismatched key seeded a target")
        self.assertTrue((mism_target.parent / "meta").is_file())

        empty = self.clone_tree("guard-empty")
        empty_target = Path(self.target_dir(cwd=empty, cache=cache))
        empty_target.mkdir(parents=True)
        self.assert_ok(self.invoke("seed", cwd=empty, cache=cache), "empty target seed")
        self.assertEqual((empty_target / "payload.txt").read_text(), "template\n")
        self.assertTrue((empty_target / ".forge-seed-key").is_file())

        no_tmpl_cache = self.scratch / "guard-no-template"
        self.assert_ok(
            self.invoke("ensure-root", cache=no_tmpl_cache), "ensure-root no template"
        )
        no_tmpl = self.clone_tree("guard-no-template-tree")
        nt_target = Path(self.target_dir(cwd=no_tmpl, cache=no_tmpl_cache))
        self.assert_ok(
            self.invoke("seed", cwd=no_tmpl, cache=no_tmpl_cache),
            "seed without template",
        )
        self.assertTrue((nt_target.parent / "meta").is_file())
        self.assertFalse(nt_target.exists())
        self.assertFalse(
            (no_tmpl_cache / "t" / self.key(cache=no_tmpl_cache)).exists()
        )

    def test_23_status_roots_and_shell_env_exports(self) -> None:
        cache = self.scratch / "status-cache"
        self.assert_ok(self.invoke("ensure-root", cache=cache), "ensure-root")
        key_root = self.key("root")
        key_shell = self.key("shell")
        for key in (key_root, key_shell):
            d = cache / "t" / key
            d.mkdir()
            (d / "payload").write_text("x" * 100)
        nm = cache / "nm" / "nm-key"
        nm.mkdir(parents=True)
        (nm / "pkg").write_text("nm\n")
        w = cache / "w" / "111111111111"
        target = w / "target"
        target.mkdir(parents=True)
        (target / "file").write_text("live\n")
        (w / "meta").write_text(
            f"worktree={self.root}\nworkspace=root\ntarget={target}\ncreated=1\n"
        )
        results = cache / "results" / "script-tests"
        results.mkdir(parents=True)
        (results / "key.ok").write_text("marker\n")
        status_env = self.make_env(
            cache=cache, extra={"FORGE_CHECK_CACHE_MAX_GB": "abc"}
        )
        status = self.invoke("status", env=status_env)
        self.assert_ok(status, "status with invalid cap")
        out = status.stdout
        self.assertIn(f"cache root: {cache} (cap 25 GB)", out)
        self.assertRegex(out, r"(?m)^  total: \d+ MB$")
        self.assertIn(f"template key (root): {key_root}", out)
        self.assertIn(f"template key (shell): {key_shell}", out)
        self.assertIn(f"  template {key_root} (", out)
        self.assertIn(f"  template {key_shell} (", out)
        self.assertIn(f"  worktree target {w} (", out)
        self.assertIn(f"ws=root {self.root}", out)
        self.assertIn("  node_modules nm-key (", out)
        self.assertIn("  result markers: 1", out)

        absent = self.scratch / "absent-status-cache"
        absent_status = self.invoke("status", env=self.make_env(cache=absent))
        self.assert_ok(absent_status, "status absent root")
        self.assertIn(f"cache root: {absent} (cap 25 GB)", absent_status.stdout)
        self.assertIn("  (absent)", absent_status.stdout)
        self.assertFalse(absent.exists(), "status created an absent cache root")

        real_uname = shutil.which("uname") or "/usr/bin/uname"

        def root_for(system: str, extra: dict[str, str]) -> str:
            shim_dir = self.scratch / f"root-uname-{system}"
            shim_dir.mkdir()
            shim = shim_dir / "uname"
            shim.write_text(
                "#!/usr/bin/env bash\n"
                f'if [ "${{1:-}}" = "-s" ]; then echo {system}; '
                f'else exec {shlex.quote(real_uname)} "$@"; fi\n'
            )
            shim.chmod(0o755)
            env = {k: v for k, v in os.environ.items() if k not in CLEARED_ENV}
            env["PATH"] = f"{shim_dir}:{env.get('PATH', '')}"
            for key, value in extra.items():
                env[key] = value
            result = self.invoke("root", env=env)
            self.assert_ok(result, f"root for {system}")
            return result.stdout.strip()

        self.assertEqual(root_for("Darwin", {}), "/private/tmp/forge-cache")
        xdg = self.scratch / "xdg-cache"
        self.assertEqual(
            root_for("Linux", {"XDG_CACHE_HOME": str(xdg)}),
            f"{xdg}/forge-check-cache",
        )

        if sys.platform == "darwin":
            custom = self.scratch / "custom-target"
            for extra, label in (
                ({}, "unset RUSTFLAGS"),
                ({"RUSTFLAGS": "-D warnings"}, "default RUSTFLAGS"),
            ):
                with self.subTest(rustflags=label):
                    env = self.make_env(
                        cache=cache,
                        extra={"CARGO_TARGET_DIR": str(custom), **extra},
                    )
                    shell = self.invoke("shell-env", cwd=self.root, env=env)
                    self.assert_ok(shell, "shell-env exact lines")
                    self.assertEqual(
                        shell.stdout.splitlines(),
                        [
                            "export FORGE_CHECK_CACHE_WS=root",
                            f"export CARGO_TARGET_DIR={custom}",
                            "export RUSTFLAGS=-D\\ warnings",
                            f"export SCCACHE_BASEDIRS={custom}",
                        ],
                    )


    @unittest.skipUnless(sys.platform == "darwin", "cache target dirs are macOS-only")
    def test_24_target_dir_ignores_other_workspace_cache_target(self) -> None:
        cache = self.scratch / "ws-iso-cache"
        root_td = self.target_dir("root", cache=cache)
        shell_td = self.target_dir("shell", cache=cache)
        self.assertRegex(
            root_td, rf"^{re.escape(str(cache))}/w/[0-9a-f]{{12}}/target$"
        )
        self.assertRegex(
            shell_td,
            rf"^{re.escape(str(cache))}/w/[0-9a-f]{{12}}/shell/target$",
        )

        def shell_env(ws: str | None, env: dict[str, str]) -> list[str]:
            args = ["shell-env"] + ([ws] if ws else [])
            result = self.invoke(*args, cwd=self.root, env=env)
            self.assert_ok(result, f"shell-env {ws}")
            return result.stdout.splitlines()

        # A root cache target inherited by the shell workspace is ignored, so
        # both shell-env shell and target-dir shell resolve the shell target.
        root_env = self.make_env(cache=cache, extra={"CARGO_TARGET_DIR": root_td})
        self.assertEqual(self.target_dir("shell", env=root_env), shell_td)
        self.assertEqual(self.target_dir("root", env=root_env), root_td)
        lines = shell_env("shell", root_env)
        self.assertEqual(lines[0], "export FORGE_CHECK_CACHE_WS=shell")
        self.assertEqual(lines[1], f"export CARGO_TARGET_DIR={shlex.quote(shell_td)}")
        lines = shell_env(None, root_env)
        self.assertEqual(lines[0], "export FORGE_CHECK_CACHE_WS=root")
        self.assertEqual(lines[1], f"export CARGO_TARGET_DIR={shlex.quote(root_td)}")

        # A shell cache target inherited by the root workspace is ignored the
        # same way, while the shell workspace still honours its own target.
        shell_env_vars = self.make_env(cache=cache, extra={"CARGO_TARGET_DIR": shell_td})
        self.assertEqual(self.target_dir("root", env=shell_env_vars), root_td)
        self.assertEqual(self.target_dir("shell", env=shell_env_vars), shell_td)
        lines = shell_env(None, shell_env_vars)
        self.assertEqual(lines[0], "export FORGE_CHECK_CACHE_WS=root")
        self.assertEqual(lines[1], f"export CARGO_TARGET_DIR={shlex.quote(root_td)}")

        # A trailing slash on the other workspace's target is still ignored.
        slash_env = self.make_env(
            cache=cache, extra={"CARGO_TARGET_DIR": root_td + "/"}
        )
        self.assertEqual(self.target_dir("shell", env=slash_env), shell_td)

        # A caller-set CARGO_TARGET_DIR that is not a cache-root worktree target
        # stays honoured for both workspaces.
        custom_entries = [
            str(self.scratch / "custom-target"),
            str(cache / "w" / "zzzzzzzzzzzz" / "target"),
            str(cache / "w" / "0123456789ab" / "other" / "target"),
        ]
        for custom in custom_entries:
            with self.subTest(custom=custom):
                env = self.make_env(cache=cache, extra={"CARGO_TARGET_DIR": custom})
                self.assertEqual(self.target_dir("root", env=env), custom)
                self.assertEqual(self.target_dir("shell", env=env), custom)
                lines = shell_env("shell", env)
                self.assertEqual(lines[1], f"export CARGO_TARGET_DIR={shlex.quote(custom)}")
                lines = shell_env(None, env)
                self.assertEqual(lines[1], f"export CARGO_TARGET_DIR={shlex.quote(custom)}")

    def run_check_delta(
        self, name: str, packages: list[str]
    ) -> tuple[
        "subprocess.CompletedProcess[str]", Path, Path, Path, Path
    ]:
        tree = self.clone_tree(f"delta-{name}-tree")
        runner = self.scratch / f"delta-{name}-runner"
        (runner / "scripts").mkdir(parents=True)
        cache_script = runner / "scripts" / "check_cache.sh"
        shutil.copy2(SCRIPT, cache_script)
        cache_script.chmod(0o755)
        (runner / "justfile").write_text("# fixture justfile\n")
        cache = self.scratch / f"delta-{name}-cache"
        fakebin = self.scratch / f"delta-{name}-bin"
        fakebin.mkdir()
        just_log = self.scratch / f"delta-{name}-just.log"
        cargo_log = self.scratch / f"delta-{name}-cargo.log"
        real_cargo = shutil.which("cargo") or "/usr/bin/cargo"

        fake_just = fakebin / "just"
        fake_just.write_text(
            "#!/usr/bin/env bash\n"
            f"log={shlex.quote(str(just_log))}\n"
            f"cache={shlex.quote(str(cache_script))}\n"
            'printf \'just %s\\n\' "$*" >> "$log"\n'
            'recipe="${!#}"\n'
            'case "$recipe" in\n'
            "    client-tauri-clippy|client-tauri-test|client-android-warnings)\n"
            '        eval "$("$cache" shell-env shell)"\n'
            '        if [ -n "${CARGO_TARGET_DIR:-}" ]; then\n'
            '            mkdir -p "$CARGO_TARGET_DIR/debug/build/marker"\n'
            '            printf \'%s\\n\' "$recipe" > "$CARGO_TARGET_DIR/debug/build/marker/marker"\n'
            "        fi\n"
            "        ;;\n"
            "esac\n"
            "exit 0\n"
        )
        fake_just.chmod(0o755)

        fake_cargo = fakebin / "cargo"
        fake_cargo.write_text(
            "#!/usr/bin/env bash\n"
            f"log={shlex.quote(str(cargo_log))}\n"
            f"real={shlex.quote(real_cargo)}\n"
            'case "${1:-}" in\n'
            "    fmt|clippy|nextest)\n"
            '        printf \'cargo %s\\n\' "$*" >> "$log"\n'
            '        if [ -n "${CARGO_TARGET_DIR:-}" ]; then\n'
            '            mkdir -p "$CARGO_TARGET_DIR/debug/build/marker"\n'
            '            printf \'%s\\n\' "$1" > "$CARGO_TARGET_DIR/debug/build/marker/marker"\n'
            "        fi\n"
            "        exit 0\n"
            "        ;;\n"
            "esac\n"
            'exec "$real" "$@"\n'
        )
        fake_cargo.chmod(0o755)

        env = self.make_env(cache=cache)
        env["PATH"] = f"{fakebin}:{env.get('PATH', '')}"
        result = subprocess.run(
            [
                str(CHECK_DELTA),
                str(fake_just),
                str(runner / "justfile"),
                " ".join(packages),
                "check-delta",
            ],
            cwd=str(tree),
            env=env,
            capture_output=True,
            text=True,
        )
        return result, tree, cache, just_log, cargo_log

    def test_25_check_delta_scopes_cache_by_workspace(self) -> None:
        def marker(target: Path) -> str:
            return (target / "debug" / "build" / "marker" / "marker").read_text().strip()

        def template(cache: Path, key: str) -> Path:
            return cache / "t" / key

        # client only: no cargo workspace is touched, so nothing is seeded or
        # promoted and the multi-GB root target is never cloned.
        result, tree, cache, just_log, cargo_log = self.run_check_delta(
            "client", ["client"]
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("[OK] check-delta: all green (client)", result.stdout)
        self.assertFalse(cache.exists(), "client slice created cache state")
        just_calls = just_log.read_text()
        for step in ("client-format", "client-lint", "client-typecheck", "client-test"):
            self.assertIn(step, just_calls, f"client slice skipped {step}")
        self.assertFalse(cargo_log.exists(), "client slice ran cargo")

        if sys.platform != "darwin":
            return

        def check(name: str, packages: list[str]):
            result, tree, cache, just_log, cargo_log = self.run_check_delta(
                name, packages
            )
            self.assertEqual(
                result.returncode, 0, f"{name}: {result.stdout}\n{result.stderr}"
            )
            self.assertIn("[OK] check-delta: all green", result.stdout)
            root_td = Path(self.target_dir("root", cwd=tree, cache=cache))
            shell_td = Path(self.target_dir("shell", cwd=tree, cache=cache))
            root_key = self.key("root", cwd=tree, cache=cache)
            shell_key = self.key("shell", cwd=tree, cache=cache)
            return (
                result,
                cache,
                root_td,
                shell_td,
                root_key,
                shell_key,
                just_log,
                cargo_log,
            )

        # client-tauri only: the shell workspace seeds and promotes; no root
        # target, template or meta is created.
        (
            _,
            cache,
            root_td,
            shell_td,
            root_key,
            shell_key,
            _,
            cargo_log,
        ) = check("shell", ["client-tauri"])
        self.assertTrue(template(cache, shell_key).is_dir(), "shell template missing")
        self.assertFalse(
            template(cache, root_key).exists(), "root template created for client-tauri"
        )
        self.assertEqual(marker(shell_td), "client-tauri-test")
        # client-tauri-test's shell-env promotes the target client-tauri-clippy
        # left, so the template carries the earlier marker.
        self.assertEqual(marker(template(cache, shell_key)), "client-tauri-clippy")
        self.assertFalse(root_td.exists(), "root target created for client-tauri")
        self.assertFalse(
            (root_td.parent / "meta").exists(), "root meta created for client-tauri"
        )
        shell_meta = shell_td.parent / "meta"
        self.assertTrue(shell_meta.is_file(), "shell meta missing")
        self.assertIn("workspace=shell", shell_meta.read_text())
        self.assertFalse(cargo_log.exists(), "client-tauri slice ran cargo directly")

        # A root crate: the root workspace seeds and promotes; no shell target,
        # template or meta is created.
        (
            _,
            cache,
            root_td,
            shell_td,
            root_key,
            shell_key,
            _,
            cargo_log,
        ) = check("root", ["a"])
        self.assertTrue(template(cache, root_key).is_dir(), "root template missing")
        self.assertFalse(
            template(cache, shell_key).exists(), "shell template created for root crate"
        )
        self.assertEqual(marker(root_td), "nextest")
        self.assertEqual(marker(template(cache, root_key)), "nextest")
        self.assertFalse(shell_td.exists(), "shell target created for root crate")
        self.assertFalse(
            (shell_td.parent / "meta").exists(), "shell meta created for root crate"
        )
        root_meta = root_td.parent / "meta"
        self.assertTrue(root_meta.is_file(), "root meta missing")
        self.assertIn("workspace=root", root_meta.read_text())
        calls = cargo_log.read_text()
        self.assertIn("fmt -p a --check", calls)
        self.assertIn("clippy -p a --all-targets -- -D warnings", calls)
        self.assertIn("clippy -p a --all-targets --all-features -- -D warnings", calls)
        self.assertIn("nextest run -p a --all-features", calls)

        # A mixed list promotes both workspaces from their own targets: the
        # shell steps keep the shell target even with the root env exported.
        (
            _,
            cache,
            root_td,
            shell_td,
            root_key,
            shell_key,
            _,
            _,
        ) = check("mixed", ["a", "client-tauri"])
        self.assertEqual(marker(root_td), "nextest")
        self.assertEqual(marker(shell_td), "client-tauri-test")
        self.assertEqual(marker(template(cache, root_key)), "nextest")
        # client-tauri-test's shell-env promotes the client-tauri-clippy target.
        self.assertEqual(marker(template(cache, shell_key)), "client-tauri-clippy")
        self.assertIn("workspace=root", (root_td.parent / "meta").read_text())
        self.assertIn("workspace=shell", (shell_td.parent / "meta").read_text())

    def test_26_existing_root_mode_tightened(self) -> None:
        cache = self.scratch / "legacy-mode-cache"
        legacy_dirs = [
            cache,
            cache / "w",
            cache / "t",
            cache / "nm",
            cache / "results",
            cache / ".locks",
        ]
        cache.mkdir()
        for path in legacy_dirs[1:]:
            path.mkdir()
        for path in legacy_dirs:
            os.chmod(path, 0o755)

        result = self.invoke("ensure-root", cache=cache)
        self.assert_ok(result, "ensure-root over a 0755 root")
        self.assertEqual(result.stdout.strip(), str(cache))
        for path in legacy_dirs:
            self.assertEqual(
                stat.S_IMODE(path.stat().st_mode),
                0o700,
                f"{path.relative_to(self.scratch)} mode was not tightened to 0700",
            )
        # The tightened tree stays usable and a second ensure-root is a no-op.
        for path in legacy_dirs:
            probe = path / "probe"
            probe.write_text("ok\n")
            self.assertEqual(probe.read_text(), "ok\n")
        self.assert_ok(self.invoke("ensure-root", cache=cache), "second ensure-root")
        for path in legacy_dirs:
            self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o700)

        # A failing chmod makes the root unsafe, for the root itself and for
        # any standard child directory that still exposes group/other bits.
        shim_dir = self.scratch / "chmod-fail-shim"
        shim_dir.mkdir()
        shim = shim_dir / "chmod"
        shim.write_text("#!/usr/bin/env bash\nexit 1\n")
        shim.chmod(0o755)

        root_fail = self.scratch / "chmod-root-fail"
        root_fail.mkdir()
        os.chmod(root_fail, 0o755)
        for name in ("w", "t", "nm", "results", ".locks"):
            (root_fail / name).mkdir()
            os.chmod(root_fail / name, 0o700)
        root_env = self.make_env(cache=root_fail)
        root_env["PATH"] = f"{shim_dir}:{root_env.get('PATH', '')}"
        failed = self.invoke("ensure-root", cache=root_fail, env=root_env)
        self.assertNotEqual(
            failed.returncode, 0, "ensure-root accepted a root it could not tighten"
        )
        self.assertIn("unsafe", failed.stderr)
        shell = self.invoke("shell-env", cwd=self.root, cache=root_fail, env=root_env)
        self.assert_ok(shell, "shell-env on untightenable root")
        self.assertEqual(shell.stdout, "", "shell-env used an untightenable root")

        child_fail = self.scratch / "chmod-child-fail"
        child_fail.mkdir()
        os.chmod(child_fail, 0o700)
        for name in ("w", "t", "nm", "results", ".locks"):
            (child_fail / name).mkdir()
            os.chmod(child_fail / name, 0o755)
        child_env = self.make_env(cache=child_fail)
        child_env["PATH"] = f"{shim_dir}:{child_env.get('PATH', '')}"
        failed_child = self.invoke("ensure-root", cache=child_fail, env=child_env)
        self.assertNotEqual(
            failed_child.returncode,
            0,
            "ensure-root accepted a root with an untightenable child",
        )
        self.assertIn("unsafe", failed_child.stderr)

    @unittest.skipUnless(sys.platform == "darwin", "seeding is macOS-only")
    def test_27_template_without_metadata_not_seeded_and_replaced(self) -> None:
        cache = self.scratch / "meta-cache"
        self.assert_ok(self.invoke("ensure-root", cache=cache), "ensure-root")
        key = self.key(cache=cache)
        tmpl = cache / "t" / key
        tmpl.mkdir()
        (tmpl / "payload.txt").write_text("pre-v3-template\n")

        # A template without .forge-template-src is refused: no target or
        # marker is created and the worktree builds cold.
        fresh = self.clone_tree("meta-fresh")
        fresh_target = Path(self.target_dir(cwd=fresh, cache=cache))
        self.assert_ok(
            self.invoke("seed", cwd=fresh, cache=cache),
            "seed from a template missing .forge-template-src",
        )
        self.assertFalse(fresh_target.exists(), "seeded a metadata-less template")
        self.assertFalse(
            (fresh_target / ".forge-seed-key").exists(),
            "seed marker created from a metadata-less template",
        )

        # Promote replaces the metadata-less template with a fresh one that
        # carries the relocation metadata.
        built = self.clone_tree("meta-built")
        built_target = Path(self.target_dir(cwd=built, cache=cache))
        built_key = self.key(cwd=built, cache=cache)
        build_dir = built_target / "debug" / "build" / "payload"
        build_dir.mkdir(parents=True)
        (build_dir / "out.txt").write_text("built\n")
        (built_target.parent / "meta").write_text(
            f"worktree={built}\nworkspace=root\ntarget={built_target}\n"
            f"created=1\nkey={built_key}\nkeyed_at={int(time.time()) - 100}\n"
        )
        self.assert_ok(
            self.invoke("promote", cwd=built, cache=cache),
            "promote over a metadata-less template",
        )
        self.assertTrue(tmpl.is_dir(), "template missing after promote")
        src = tmpl / ".forge-template-src"
        self.assertTrue(src.is_file(), "promoted template lacks .forge-template-src")
        self.assertEqual(src.read_text().strip(), str(built_target))
        self.assertFalse(
            (tmpl / "payload.txt").exists(),
            "metadata-less template contents survived promote",
        )

        # The replaced template seeds a later worktree.
        seeded = self.clone_tree("meta-seeded")
        seeded_target = Path(self.target_dir(cwd=seeded, cache=cache))
        self.assert_ok(
            self.invoke("seed", cwd=seeded, cache=cache),
            "seed from promoted template",
        )
        self.assertTrue(
            (seeded_target / ".forge-seed-key").is_file(),
            "promoted template did not seed",
        )
        self.assertTrue(
            (seeded_target / "debug" / "build" / "payload" / "out.txt").is_file(),
            "seeded target missing promoted content",
        )

    @unittest.skipUnless(sys.platform == "darwin", "seeding is macOS-only")
    def test_28_seed_unequal_target_uses_rerun_fallback(self) -> None:
        cache = self.scratch / "cache-unequal"
        tree_a = self.clone_tree("unequal-tree-a")
        a_target = Path(self.target_dir(cwd=tree_a, cache=cache))
        build = self.shell_run(tree_a, cache, "cargo", "build")
        self.assert_ok(build, "build tree A")
        text_out = (
            a_target / "debug" / "build" / "textcrate" / "0000000000000000" / "out"
        )
        bin_out = (
            a_target / "debug" / "build" / "bincrate" / "1111111111111111" / "out"
        )
        text_out.mkdir(parents=True)
        bin_out.mkdir(parents=True)
        (text_out / "info.txt").write_text(
            f"out={a_target}/debug/build/textcrate\n"
        )
        (bin_out / "bin.dat").write_bytes(b"\0" + str(a_target).encode() + b"\0")
        fp_run = a_target / "debug" / ".fingerprint" / "bincrate-0123456789abcdef" / "run"
        fp_run.parent.mkdir(parents=True)
        fp_run.write_text("stale\n")
        key = self.key(cwd=tree_a, cache=cache)
        self.assert_ok(
            self.invoke("promote", cwd=tree_a, cache=cache), "promote tree A"
        )
        tmpl = cache / "t" / key
        self.assertTrue(tmpl.is_dir(), "template missing after promote")

        tree_b = self.clone_tree("unequal-tree-b")
        long_target = self.scratch / "unequal-tree-b-target-with-a-longer-path"
        self.assertNotEqual(
            len(str(long_target)),
            len(str(a_target)),
            "test target lengths must differ for the fallback",
        )
        self.assert_ok(
            self.invoke("seed", str(long_target), cwd=tree_b, cache=cache),
            "seed tree B at a different-length target",
        )
        self.assertTrue(
            (long_target / ".forge-seed-key").is_file(), "tree B not seeded"
        )
        info = (
            long_target
            / "debug"
            / "build"
            / "textcrate"
            / "0000000000000000"
            / "out"
            / "info.txt"
        )
        self.assertTrue(info.is_file(), "text reference file missing")
        self.assertIn(str(long_target), info.read_text())
        self.assertFalse(
            (long_target / "debug" / "build" / "bincrate").exists(),
            "unequal-length seed kept the rerun crate build dir",
        )
        self.assertFalse(
            (long_target / "debug" / ".fingerprint" / "bincrate-0123456789abcdef" / "run").exists(),
            "unequal-length seed kept the rerun crate run fingerprint",
        )
        for meta in (
            ".forge-template-src",
            ".forge-template-refs",
            ".forge-template-binrefs",
            ".forge-template-rerun",
        ):
            self.assertFalse(
                (long_target / meta).exists(), f"{meta} leaked into the seeded target"
            )
        old_b = str(a_target).encode()
        for path in long_target.rglob("*"):
            if path.is_file():
                self.assertNotIn(
                    old_b, path.read_bytes(), f"stale tree A path in {path}"
                )

    @unittest.skipUnless(sys.platform == "darwin", "seeding is macOS-only")
    def test_29_seed_resigns_relocated_macho_dylib(self) -> None:
        cache = self.scratch / "cache-resign"
        tree_a = self.clone_tree("resign-tree-a")
        a_target = Path(self.target_dir(cwd=tree_a, cache=cache))
        build = self.shell_run(tree_a, cache, "cargo", "build")
        self.assert_ok(build, "build tree A")

        dylibs = list(a_target.glob("debug/build/mac/*/out/libmac-*.dylib"))
        self.assertEqual(len(dylibs), 1, f"proc-macro dylibs: {dylibs}")
        dylib = dylibs[0]
        dylib_rel = dylib.relative_to(a_target).as_posix()
        self.assertIn(str(a_target).encode(), dylib.read_bytes())
        before = subprocess.run(
            ["codesign", "-v", str(dylib)], capture_output=True, text=True
        )
        self.assertEqual(before.returncode, 0, before.stdout + before.stderr)
        mode = stat.S_IMODE(dylib.stat().st_mode)
        mtime_ns = dylib.stat().st_mtime_ns

        key = self.key(cwd=tree_a, cache=cache)
        self.assert_ok(
            self.invoke("promote", cwd=tree_a, cache=cache), "promote tree A"
        )
        tmpl = cache / "t" / key
        self.assertIn(
            f"mac\t{dylib_rel}",
            (tmpl / ".forge-template-binrefs").read_text().splitlines(),
        )
        self.assertTrue((tmpl / dylib_rel).is_file(), "template dylib missing")

        shutil.rmtree(tree_a)
        shutil.rmtree(a_target)
        tree_b = self.clone_tree("resign-tree-b")
        b_target = Path(self.target_dir(cwd=tree_b, cache=cache))
        self.assertEqual(
            len(str(b_target)),
            len(str(a_target)),
            "same-cache-root targets must have equal byte length",
        )
        seed = self.invoke("seed", cwd=tree_b, cache=cache)
        self.assert_ok(seed, "seed tree B")
        self.assertEqual(seed.stderr, "", "seed printed to stderr")
        self.assertTrue((b_target / ".forge-seed-key").is_file(), "tree B not seeded")
        self.assertFalse(
            (b_target / ".forge-seed-rerun").exists(),
            "successful resign left the seed rerun list",
        )

        seeded = b_target / dylib_rel
        self.assertTrue(seeded.is_file(), "seeded proc-macro dylib missing")
        data = seeded.read_bytes()
        self.assertIn(str(b_target).encode(), data)
        self.assertNotIn(str(a_target).encode(), data)
        verified = subprocess.run(
            ["codesign", "-v", str(seeded)], capture_output=True, text=True
        )
        self.assertEqual(verified.returncode, 0, verified.stdout + verified.stderr)
        self.assertEqual(stat.S_IMODE(seeded.stat().st_mode), mode, "dylib mode changed")
        self.assertEqual(seeded.stat().st_mtime_ns, mtime_ns, "dylib mtime changed")

        old_b = str(a_target).encode()
        for path in b_target.rglob("*"):
            if path.is_file():
                self.assertNotIn(
                    old_b, path.read_bytes(), f"stale tree A path in {path}"
                )

        seeded_stat = seeded.stat()
        test = self.shell_run(tree_b, cache, "cargo", "test")
        self.assert_ok(test, "cargo test in seeded tree B")
        self.assertIn("b_is_8", test.stdout)
        self.assertEqual(
            (seeded.stat().st_mtime_ns, seeded.stat().st_ino),
            (seeded_stat.st_mtime_ns, seeded_stat.st_ino),
            "cargo rebuilt the re-signed proc-macro dylib",
        )
        self.assertIn(str(b_target).encode(), seeded.read_bytes())

    @unittest.skipUnless(sys.platform == "darwin", "seeding is macOS-only")
    def test_30_seed_reruns_crate_when_resign_fails(self) -> None:
        cache = self.scratch / "cache-resign-fail"
        tree_a = self.clone_tree("resign-fail-tree-a")
        a_target = Path(self.target_dir(cwd=tree_a, cache=cache))
        build = self.shell_run(tree_a, cache, "cargo", "build")
        self.assert_ok(build, "build tree A")

        old_b = str(a_target).encode()
        obj_rel = "debug/build/objcrate/0000000000000000/out/obj.o"
        obj_out = (a_target / obj_rel).parent
        obj_out.mkdir(parents=True)
        header = b"\xcf\xfa\xed\xfe" + b"\x00" * 8 + (1).to_bytes(4, "little")
        (a_target / obj_rel).write_bytes(header + b"\0" + old_b + b"\0")
        bin_rel = "debug/build/bincrate/1111111111111111/out/bin.dat"
        bin_out = (a_target / bin_rel).parent
        bin_out.mkdir(parents=True)
        (a_target / bin_rel).write_bytes(b"\0" + old_b + b"\0")
        fp_run = (
            a_target / "debug" / ".fingerprint" / "bincrate-0123456789abcdef" / "run"
        )
        fp_run.parent.mkdir(parents=True)
        fp_run.write_text("stale\n")

        key = self.key(cwd=tree_a, cache=cache)
        self.assert_ok(
            self.invoke("promote", cwd=tree_a, cache=cache), "promote tree A"
        )
        tmpl = cache / "t" / key
        binrefs = (tmpl / ".forge-template-binrefs").read_text().splitlines()
        self.assertTrue(
            any(
                line.startswith("mac\t") and line.endswith(".dylib")
                for line in binrefs
            ),
            f"proc-macro dylib not recorded as a binary reference: {binrefs}",
        )
        self.assertIn(f"objcrate\t{obj_rel}", binrefs)
        self.assertIn(f"bincrate\t{bin_rel}", binrefs)

        shutil.rmtree(tree_a)
        shutil.rmtree(a_target)
        tree_b = self.clone_tree("resign-fail-tree-b")
        b_target = Path(self.target_dir(cwd=tree_b, cache=cache))
        self.assertEqual(
            len(str(b_target)),
            len(str(a_target)),
            "same-cache-root targets must have equal byte length",
        )

        log = self.scratch / "codesign-fail.log"
        shim_dir = self.scratch / "codesign-fail-shim"
        shim_dir.mkdir()
        shim = shim_dir / "codesign"
        shim.write_text(
            "#!/usr/bin/env bash\n"
            f"printf '%s\\n' \"$*\" >> {shlex.quote(str(log))}\n"
            "exit 1\n"
        )
        shim.chmod(0o755)
        env = self.make_env(cache=cache)
        env["PATH"] = f"{shim_dir}:{env.get('PATH', '')}"
        seed = self.invoke("seed", cwd=tree_b, cache=cache, env=env)
        self.assert_ok(seed, "seed tree B with failing codesign")
        self.assertEqual(seed.stderr, "", "seed printed to stderr")
        self.assertTrue((b_target / ".forge-seed-key").is_file(), "tree B not seeded")
        self.assertFalse(
            (b_target / ".forge-seed-rerun").exists(),
            "seed rerun list leaked into the seeded target",
        )

        self.assertFalse(
            (b_target / "debug" / "build" / "mac").exists(),
            "crate owning the Mach-O dylib was kept after codesign failed",
        )
        for path in b_target.rglob("*"):
            if not path.is_file() or path.is_symlink():
                continue
            head = path.read_bytes()[:16]
            if len(head) < 16:
                continue
            if head[:4] in (b"\xcf\xfa\xed\xfe", b"\xce\xfa\xed\xfe"):
                filetype = int.from_bytes(head[12:16], "little")
                self.assertNotIn(
                    filetype,
                    (2, 6, 8),
                    f"signed Mach-O remained after failed resign: {path}",
                )
            self.assertNotIn(
                head[:4],
                (b"\xca\xfe\xba\xbe", b"\xbe\xba\xfe\xca"),
                f"fat Mach-O remained after failed resign: {path}",
            )

        b_obj = b_target / obj_rel
        self.assertTrue(b_obj.is_file(), "MH_OBJECT reference was dropped")
        self.assertEqual(
            b_obj.read_bytes(),
            header + b"\0" + str(b_target).encode() + b"\0",
            "MH_OBJECT reference was not byte-patched",
        )
        b_bin = b_target / bin_rel
        self.assertTrue(b_bin.is_file(), "non-Mach-O reference was dropped")
        self.assertEqual(
            b_bin.read_bytes(),
            b"\0" + str(b_target).encode() + b"\0",
            "non-Mach-O reference was not byte-patched",
        )
        self.assertTrue(
            (b_target / "debug" / "build" / "bincrate").is_dir(),
            "non-Mach-O crate build dir was dropped",
        )
        self.assertTrue(
            (
                b_target
                / "debug"
                / ".fingerprint"
                / "bincrate-0123456789abcdef"
                / "run"
            ).is_file(),
            "non-Mach-O crate run fingerprint was dropped",
        )
        for path in b_target.rglob("*"):
            if path.is_file():
                self.assertNotIn(
                    old_b, path.read_bytes(), f"stale tree A path in {path}"
                )

        called = log.read_text().splitlines()
        self.assertTrue(
            any("libmac-" in line for line in called),
            f"codesign was not attempted on the relocated dylib: {called}",
        )
        self.assertFalse(
            any("obj.o" in line or "bin.dat" in line for line in called),
            f"codesign was called for a non-resign file: {called}",
        )

    @unittest.skipUnless(sys.platform == "darwin", "seeding is macOS-only")
    def test_31_shell_env_promotes_own_finished_target(self) -> None:
        cache = self.scratch / "promote-own-cache"
        build = self.shell_run(self.root, cache, "cargo", "build")
        self.assert_ok(build, "cold build through shell-env")
        key = self.key(cache=cache)
        tmpl = cache / "t" / key
        self.assertFalse(
            tmpl.exists(), "cold shell-env build left a template before promotion"
        )

        promoted = self.invoke("shell-env", cwd=self.root, cache=cache)
        self.assert_ok(promoted, "shell-env promoting its own finished target")
        own_target = Path(self.target_dir(cwd=self.root, cache=cache))
        self.assertIn(
            f"[cache] promoting {own_target} for key {key} (root)", promoted.stderr
        )
        self.assertIn(
            f"[cache] template promoted for key {key} (root)", promoted.stderr
        )
        self.assertTrue(
            tmpl.is_dir(), f"template {tmpl} missing after shell-env promotion"
        )
        meta = Path(self.target_dir(cwd=self.root, cache=cache)).parent / "meta"
        self.assertTrue(meta.is_file(), "worktree meta missing after shell-env")
        self.assertIn(f"key={key}", meta.read_text())

        again = self.invoke("shell-env", cwd=self.root, cache=cache)
        self.assert_ok(again, "second shell-env after promotion")
        self.assertNotIn("[cache] promoting", again.stderr)
        self.assertNotIn("template promoted", again.stderr)
        self.assertTrue(tmpl.is_dir(), "template disappeared on the second shell-env")

    @unittest.skipUnless(sys.platform == "darwin", "seeding is macOS-only")
    def test_32_cached_target_promotion_and_meta_filter(self) -> None:
        # A cached idle target recorded in meta promotes for a second worktree.
        with self.subTest(case="same-key-candidate"):
            cache = self.scratch / "cached-promote-cache"
            build = self.shell_run(self.root, cache, "cargo", "build")
            self.assert_ok(build, "cold build through shell-env")
            key = self.key(cache=cache)
            source_target = Path(self.target_dir(cache=cache))

            def path_artifact_snapshot(target: Path) -> dict[str, bytes]:
                debug = target / "debug"
                pkg_component = re.compile(
                    r"^(?:lib)?(?:a|b)(?:-[0-9a-z]+)?(?:\..*)?$"
                )
                snap: dict[str, bytes] = {}
                for path in sorted(debug.rglob("*")):
                    if not path.is_file() or path.is_symlink():
                        continue
                    rel = path.relative_to(debug)
                    if rel.parts[0] == "deps" or any(
                        pkg_component.match(part) for part in rel.parts
                    ):
                        snap[str(rel)] = path.read_bytes()
                return snap

            before_snapshot = path_artifact_snapshot(source_target)
            self.assertTrue(
                any(
                    Path(name).name.startswith("liba-")
                    for name in before_snapshot
                ),
                f"source target has no liba artifact: {sorted(before_snapshot)}",
            )
            self.assertTrue(
                any(
                    Path(name).name.startswith("libb-")
                    for name in before_snapshot
                ),
                f"source target has no libb artifact: {sorted(before_snapshot)}",
            )
            sentinel = source_target / "debug" / "source-sentinel"
            sentinel.write_text("keep\n")
            before_top = sorted(p.name for p in source_target.iterdir())

            b = self.clone_tree("cached-promote-b")
            b_target = Path(self.target_dir(cwd=b, cache=cache))
            promoted = self.invoke("shell-env", cwd=b, cache=cache)
            self.assert_ok(promoted, "shell-env promoting a cached target")
            self.assertIn(
                f"[cache] promoting {source_target} for key {key} (root)",
                promoted.stderr,
            )
            self.assertIn(
                f"[cache] template promoted for key {key} (root)", promoted.stderr
            )
            tmpl = cache / "t" / key
            self.assertTrue(
                tmpl.is_dir(), f"template {tmpl} missing after cached promotion"
            )
            self.assertTrue(
                (b_target / ".forge-seed-key").is_file(),
                "B was not seeded from the promoted cached target",
            )
            self.assertIn(f"key={key}", (b_target.parent / "meta").read_text())
            self.assertEqual(
                sentinel.read_text(), "keep\n", "promotion changed the source target"
            )
            self.assertEqual(
                path_artifact_snapshot(source_target),
                before_snapshot,
                "promotion changed the source target's path-crate artifacts",
            )
            self.assertEqual(
                sorted(p.name for p in source_target.iterdir()),
                before_top,
                "promotion changed the source target's top-level entries",
            )
            self.assertFalse(
                (source_target / ".cargo-lock").exists(),
                "promotion created a cargo lock file in the source target",
            )

        # A target built under foreign RUSTFLAGS has a different key in its
        # meta; B2 under the default key neither promotes nor seeds from it.
        with self.subTest(case="different-key-rejected"):
            cache2 = self.scratch / "cached-promote-cache2"
            foreign = self.clone_tree("cached-promote-foreign")
            foreign_env = self.make_env(
                cache=cache2, extra={"RUSTFLAGS": "-C opt-level=1"}
            )
            build2 = self.shell_run(
                foreign,
                cache2,
                "cargo",
                "build",
                extra={"RUSTFLAGS": "-C opt-level=1"},
            )
            self.assert_ok(build2, "cold build under a foreign key")
            foreign_key = self.key(cwd=foreign, cache=cache2, env=foreign_env)
            key2 = self.key(cache=cache2)
            self.assertNotEqual(
                foreign_key, key2, "foreign build did not use a different key"
            )
            source_target2 = Path(self.target_dir(cwd=foreign, cache=cache2))
            meta2 = source_target2.parent / "meta"
            self.assertTrue(meta2.is_file(), "source meta missing")
            self.assertIn(f"key={foreign_key}", meta2.read_text())

            b2 = self.clone_tree("cached-promote-b2")
            b2_target = Path(self.target_dir(cwd=b2, cache=cache2))
            rejected = self.invoke("shell-env", cwd=b2, cache=cache2)
            self.assert_ok(rejected, "shell-env with a different-key target meta")
            self.assertNotIn("template promoted", rejected.stderr)
            self.assertNotIn("[cache] promoting", rejected.stderr)
            self.assertFalse(
                (cache2 / "t" / key2).exists(),
                "promoted from a target meta with a different key",
            )
            self.assertFalse(
                (b2_target / ".forge-seed-key").exists(),
                "B2 was seeded from a target meta with a different key",
            )

        # A meta whose target is not parent/target under the cache root's w/
        # tree is ignored even when that target has build output.
        with self.subTest(case="outside-target-rejected"):
            cache3 = self.scratch / "cached-promote-cache3"
            key3 = self.key(cache=cache3)
            outside_target = self.scratch / "outside-target"
            (outside_target / "debug" / "build").mkdir(parents=True)
            output_mtime = time.time() - 50
            for path in (outside_target / "debug", outside_target / "debug" / "build"):
                os.utime(path, (output_mtime, output_mtime))
            outside_meta = cache3 / "w" / "abcdefabcdef" / "meta"
            outside_meta.parent.mkdir(parents=True)
            outside_meta.write_text(
                f"worktree={self.scratch / 'outside-worktree'}\n"
                "workspace=root\n"
                f"target={outside_target}\n"
                "created=1\n"
                f"key={key3}\n"
                f"keyed_at={int(time.time()) - 100}\n"
            )

            b3 = self.clone_tree("cached-promote-b3")
            rejected3 = self.invoke("shell-env", cwd=b3, cache=cache3)
            self.assert_ok(rejected3, "shell-env with an outside-target meta")
            self.assertNotIn("[cache] promoting", rejected3.stderr)
            self.assertNotIn("template promoted", rejected3.stderr)
            self.assertFalse(
                (cache3 / "t" / key3).exists(),
                "promoted a target outside the cache root's parent/target layout",
            )

    @unittest.skipUnless(sys.platform == "darwin", "seeding is macOS-only")
    def test_33_busy_target_not_promoted_until_locks_free(self) -> None:
        for index, lock_name in enumerate(
            (".cargo-lock", ".cargo-build-lock", ".cargo-artifact-lock")
        ):
            with self.subTest(lock=lock_name):
                cache = self.scratch / f"busy-cache-{index}"
                build = self.shell_run(self.root, cache, "cargo", "build")
                self.assert_ok(build, "cold build through shell-env")
                key = self.key(cache=cache)
                tmpl = cache / "t" / key
                source_target = Path(self.target_dir(cache=cache))
                lock_path = source_target / "debug" / lock_name
                self.assertTrue(
                    lock_path.is_file(), f"cargo build left no lock file {lock_path}"
                )
                b = self.clone_tree(f"busy-b-{index}")
                b_target = Path(self.target_dir(cwd=b, cache=cache))
                fds: list[int] = []
                try:
                    fd = os.open(lock_path, os.O_RDONLY)
                    fds.append(fd)
                    fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    busy = self.invoke("shell-env", cwd=b, cache=cache)
                    self.assert_ok(busy, "shell-env while a cargo lock is held")
                    busy_lines = busy.stdout.splitlines()
                    self.assertIn(
                        "export FORGE_CHECK_CACHE_WS=root", busy_lines
                    )
                    self.assertIn(
                        f"export CARGO_TARGET_DIR={shlex.quote(str(b_target))}",
                        busy_lines,
                    )
                    self.assertIn(
                        "export RUSTFLAGS=-D\\ warnings", busy_lines
                    )
                    self.assertIn(
                        f"export SCCACHE_BASEDIRS={shlex.quote(str(b_target))}",
                        busy_lines,
                    )
                    self.assertNotIn("template promoted", busy.stderr)
                    self.assertFalse(
                        tmpl.exists(), "promoted a target with a held cargo lock"
                    )
                    self.assertFalse(
                        (b_target / ".forge-seed-key").exists(),
                        "seeded B from a busy source target",
                    )
                    fcntl.flock(fd, fcntl.LOCK_UN)
                    os.close(fd)
                    fds.remove(fd)

                    released = self.invoke("shell-env", cwd=b, cache=cache)
                    self.assert_ok(released, "shell-env after the lock is released")
                    self.assertIn(
                        f"[cache] template promoted for key {key} (root)",
                        released.stderr,
                    )
                    self.assertTrue(
                        tmpl.is_dir(), "template missing after the lock was released"
                    )
                    self.assertTrue(
                        (b_target / ".forge-seed-key").is_file(),
                        "B not seeded after the lock was released",
                    )
                finally:
                    for fd in fds:
                        try:
                            fcntl.flock(fd, fcntl.LOCK_UN)
                        except OSError:
                            pass
                        try:
                            os.close(fd)
                        except OSError:
                            pass

    def test_34_wrapper_canonicalization_and_exports(self) -> None:
        real = self.scratch / "real-sccache"
        real.write_text("#!/bin/sh\nexit 0\n")
        real.chmod(0o755)
        link = self.scratch / "link-sccache"
        link.symlink_to(real)
        other = self.scratch / "other-sccache"
        other.write_text("#!/bin/sh\nexit 0\n")
        other.chmod(0o755)

        base = self.key()
        real_key = self.key(env=self.make_env(extra={"RUSTC_WRAPPER": str(real)}))
        link_key = self.key(env=self.make_env(extra={"RUSTC_WRAPPER": str(link)}))
        other_key = self.key(env=self.make_env(extra={"RUSTC_WRAPPER": str(other)}))
        self.assertEqual(
            link_key,
            real_key,
            "symlink and real wrapper spellings produced different template keys",
        )
        self.assertNotEqual(link_key, base, "RUSTC_WRAPPER is not in the template key")
        self.assertNotEqual(
            other_key, real_key, "different wrappers share a template key"
        )

        # A bare name resolves through PATH, ignoring a file of that name in
        # the caller's directory.
        shim_dir = self.scratch / "wrapper-path"
        shim_dir.mkdir()
        (shim_dir / "sccache").symlink_to(real)
        shadow = self.root / "sccache"
        shadow.write_text("#!/bin/sh\nexit 0\n")
        shadow.chmod(0o755)
        bare_env = self.make_env(extra={"RUSTC_WRAPPER": "sccache"})
        bare_env["PATH"] = f"{shim_dir}:{bare_env.get('PATH', '')}"
        bare_key = self.key(env=bare_env)
        self.assertEqual(
            bare_key, real_key, "bare PATH wrapper and absolute path keys differ"
        )

        # A relative spelling resolves from the caller's cwd, so a subdirectory
        # spelling names the same wrapper as the repo-root spelling.
        wrapper = self.root / "tools" / "sccache"
        wrapper.parent.mkdir(parents=True)
        wrapper.write_text("#!/bin/sh\nexit 0\n")
        wrapper.chmod(0o755)
        rel_root = self.key(
            env=self.make_env(extra={"RUSTC_WRAPPER": "tools/sccache"})
        )
        rel_subdir = self.key(
            cwd=self.root / "crates" / "a",
            env=self.make_env(extra={"RUSTC_WRAPPER": "../../tools/sccache"}),
        )
        abs_wrapper = self.key(
            env=self.make_env(extra={"RUSTC_WRAPPER": str(wrapper)})
        )
        self.assertEqual(
            rel_root, abs_wrapper, "relative wrapper key differs from absolute"
        )
        self.assertEqual(
            rel_subdir, abs_wrapper, "subdirectory relative wrapper key differs"
        )

        # A missing wrapper is treated as absent, not stringified into the key.
        missing_abs = self.key(
            env=self.make_env(
                extra={"RUSTC_WRAPPER": str(self.scratch / "no-such-wrapper")}
            )
        )
        missing_bare = self.key(
            env=self.make_env(extra={"RUSTC_WRAPPER": "no-such-wrapper-xyz"})
        )
        self.assertEqual(missing_abs, base, "missing absolute wrapper changed the key")
        self.assertEqual(missing_bare, base, "missing bare wrapper changed the key")
        empty_wrapper = self.key(
            env=self.make_env(extra={"RUSTC_WRAPPER": ""})
        )
        self.assertEqual(
            empty_wrapper, base, "empty RUSTC_WRAPPER changed the template key"
        )

        if sys.platform != "darwin":
            return

        custom = self.scratch / "wrapper-custom-target"
        wrapped_env = self.make_env(
            extra={"RUSTC_WRAPPER": str(link), "CARGO_TARGET_DIR": str(custom)}
        )
        shell = self.invoke("shell-env", cwd=self.root, env=wrapped_env)
        self.assert_ok(shell, "shell-env with a symlinked wrapper")
        self.assertEqual(
            shell.stdout.splitlines(),
            [
                "export FORGE_CHECK_CACHE_WS=root",
                f"export CARGO_TARGET_DIR={custom}",
                "export RUSTFLAGS=-D\\ warnings",
                f"export SCCACHE_BASEDIRS={custom}",
                f"export RUSTC_WRAPPER={real}",
            ],
        )

        bare_shell_env = self.make_env(
            extra={"RUSTC_WRAPPER": "sccache", "CARGO_TARGET_DIR": str(custom)}
        )
        bare_shell_env["PATH"] = f"{shim_dir}:{bare_shell_env.get('PATH', '')}"
        bare_shell = self.invoke("shell-env", cwd=self.root, env=bare_shell_env)
        self.assert_ok(bare_shell, "shell-env with a bare PATH wrapper")
        self.assertIn(
            f"export RUSTC_WRAPPER={real}", bare_shell.stdout.splitlines()
        )

        missing_env = self.make_env(
            extra={
                "RUSTC_WRAPPER": str(self.scratch / "missing-wrapper"),
                "CARGO_TARGET_DIR": str(custom),
            }
        )
        missing_shell = self.invoke("shell-env", cwd=self.root, env=missing_env)
        self.assert_ok(missing_shell, "shell-env with a missing wrapper")
        self.assertNotIn("RUSTC_WRAPPER", missing_shell.stdout)

    @unittest.skipUnless(sys.platform == "darwin", "seeding is macOS-only")
    def test_35_shell_env_computes_template_key_once(self) -> None:
        cache = self.scratch / "key-once-cache"
        log = self.scratch / "key-once.log"
        shim_dir = self.scratch / "key-once-shim"
        shim_dir.mkdir()
        real = {
            "rustc": shutil.which("rustc") or "/usr/bin/rustc",
            "cargo": shutil.which("cargo") or "/usr/bin/cargo",
        }
        # Count the script's own tool calls; cargo's internal rustc probes are
        # children of cargo, not the script, so they stay out of the log.
        for tool, path in real.items():
            shim = shim_dir / tool
            shim.write_text(
                "#!/usr/bin/env bash\n"
                'parent=$(ps -o comm= -p "$PPID" 2>/dev/null || true)\n'
                'case "$parent" in\n'
                "  *cargo*) ;;\n"
                "  *)\n"
                f"    printf '%s %s\\n' {shlex.quote(tool)} \"$*\" >> {shlex.quote(str(log))}\n"
                "    ;;\n"
                "esac\n"
                f'exec {shlex.quote(path)} "$@"\n'
            )
            shim.chmod(0o755)
        env = self.make_env(cache=cache)
        env["PATH"] = f"{shim_dir}:{env.get('PATH', '')}"
        result = self.invoke("shell-env", cwd=self.root, cache=cache, env=env)
        self.assert_ok(result, "shell-env with instrumented rustc and cargo")
        calls = log.read_text().splitlines()
        self.assertEqual(
            calls.count("cargo -V"),
            1,
            f"cargo key calls: {calls}",
        )
        self.assertEqual(
            calls.count("rustc -vV"),
            1,
            f"rustc key calls: {calls}",
        )
        self.assertEqual(
            sum(1 for call in calls if call.startswith("cargo metadata ")),
            1,
            f"cargo metadata calls: {calls}",
        )

        # A warm cache with the template already promoted computes the key
        # once and never reruns workspace metadata.
        warm_cache = self.scratch / "key-once-warm-cache"
        build = self.shell_run(self.root, warm_cache, "cargo", "build")
        self.assert_ok(build, "cold build for warm key-once cache")
        self.assert_ok(
            self.invoke("promote", cwd=self.root, cache=warm_cache),
            "promote for warm key-once cache",
        )
        warm_key = self.key(cache=warm_cache)
        self.assertTrue(
            (warm_cache / "t" / warm_key).is_dir(),
            "template missing before warm key-once shell-env",
        )
        log.write_text("")
        warm_env = self.make_env(cache=warm_cache)
        warm_env["PATH"] = f"{shim_dir}:{warm_env.get('PATH', '')}"
        warm = self.invoke(
            "shell-env", cwd=self.root, cache=warm_cache, env=warm_env
        )
        self.assert_ok(warm, "warm shell-env with instrumented rustc and cargo")
        warm_calls = log.read_text().splitlines()
        self.assertEqual(
            warm_calls.count("cargo -V"),
            1,
            f"warm cargo key calls: {warm_calls}",
        )
        self.assertEqual(
            warm_calls.count("rustc -vV"),
            1,
            f"warm rustc key calls: {warm_calls}",
        )
        self.assertEqual(
            sum(1 for call in warm_calls if call.startswith("cargo metadata ")),
            0,
            f"warm cargo metadata calls: {warm_calls}",
        )

    @unittest.skipUnless(sys.platform == "darwin", "seeding is macOS-only")
    def test_36_promotion_trusts_only_matching_build_key(self) -> None:
        # A target built under key K1 whose manifest changed to K2 is not
        # promoted as K2 by its own shell-env or by a candidate scan, until a
        # real build under K2 leaves build output newer than the key stamp.
        with self.subTest(case="stale-key-rejected"):
            cache = self.scratch / "trust-key-cache"
            build = self.shell_run(self.root, cache, "cargo", "build")
            self.assert_ok(build, "cold build under K1")
            key1 = self.key(cache=cache)
            target = Path(self.target_dir(cache=cache))
            meta = target.parent / "meta"
            kept = [
                line
                for line in meta.read_text().splitlines()
                if line.startswith(
                    ("worktree=", "workspace=", "target=", "created=", "key=")
                )
            ]
            kept.append(f"keyed_at={int(time.time()) - 100}")
            meta.write_text("\n".join(kept) + "\n")
            self.set_tree_mtime(target, time.time() - 50)

            (self.root / "Cargo.toml").write_text(
                (self.root / "Cargo.toml").read_text() + "\n# key change K2\n"
            )
            (self.root / "crates" / "a" / "src" / "lib.rs").write_text(
                crate_a_lib(11, "a_is_11")
            )
            self.git_commit("key change K2")
            key2 = self.key(cache=cache)
            self.assertNotEqual(key1, key2, "manifest change did not change the key")
            tmpl2 = cache / "t" / key2

            own = self.invoke("shell-env", cwd=self.root, cache=cache)
            self.assert_ok(own, "shell-env with stale K1 build under K2")
            self.assertNotIn("[cache] promoting", own.stderr)
            self.assertNotIn("template promoted", own.stderr)
            self.assertFalse(tmpl2.exists(), "promoted stale K1 output as K2")

            b = self.clone_tree("trust-key-b")
            candidate = self.invoke("shell-env", cwd=b, cache=cache)
            self.assert_ok(candidate, "candidate scan with stale K1 build under K2")
            self.assertNotIn("[cache] promoting", candidate.stderr)
            self.assertNotIn("template promoted", candidate.stderr)
            self.assertFalse(tmpl2.exists(), "candidate scan promoted stale K1 output")

            rebuilt = self.shell_run(self.root, cache, "cargo", "build")
            self.assert_ok(rebuilt, "real build under K2")
            promoted = self.invoke("shell-env", cwd=self.root, cache=cache)
            self.assert_ok(promoted, "shell-env after real K2 build")
            self.assertIn(
                f"[cache] promoting {target} for key {key2} (root)",
                promoted.stderr,
            )
            self.assertIn(
                f"[cache] template promoted for key {key2} (root)", promoted.stderr
            )
            self.assertTrue(tmpl2.is_dir(), "K2 build was not promoted")

        # A same-key meta rewrite keeps the recorded keyed_at, so build output
        # newer than the preserved stamp still promotes; restamping now would
        # reject it.
        with self.subTest(case="same-key-stamp-preserved"):
            cache = self.scratch / "trust-same-key-cache"
            build = self.shell_run(self.root, cache, "cargo", "build")
            self.assert_ok(build, "cold build for same-key stamp")
            key = self.key(cache=cache)
            target = Path(self.target_dir(cache=cache))
            meta = target.parent / "meta"
            kept = [
                line
                for line in meta.read_text().splitlines()
                if line.startswith(
                    ("worktree=", "workspace=", "target=", "created=", "key=")
                )
            ]
            kept.append(f"keyed_at={int(time.time()) - 100}")
            meta.write_text("\n".join(kept) + "\n")
            self.set_tree_mtime(target, time.time() - 50)

            promoted = self.invoke("shell-env", cwd=self.root, cache=cache)
            self.assert_ok(promoted, "shell-env preserving the same-key stamp")
            self.assertIn(
                f"[cache] promoting {target} for key {key} (root)",
                promoted.stderr,
            )
            self.assertIn(
                f"[cache] template promoted for key {key} (root)", promoted.stderr
            )
            self.assertTrue(
                (cache / "t" / key).is_dir(), "same-key stamp was not preserved"
            )

        # A seeded target is trusted through its .forge-seed-key marker even
        # when the seeded payload is older than the key stamp.
        with self.subTest(case="seeded-marker-trusted"):
            cache = self.scratch / "trust-marker-cache"
            key = self.key(cache=cache)
            template = cache / "t" / key
            (template / "debug" / "build" / "payload").mkdir(parents=True)
            (template / "debug" / "build" / "payload" / "out.txt").write_text("seed\n")
            (template / ".forge-template-src").write_text("/tmp/old-template-target\n")

            b = self.clone_tree("trust-marker-b")
            self.assert_ok(self.invoke("seed", cwd=b, cache=cache), "seed marker target")
            b_target = Path(self.target_dir(cwd=b, cache=cache))
            marker = b_target / ".forge-seed-key"
            self.assertTrue(marker.is_file(), "seed marker missing")
            self.age_tree(b_target, 120)
            shutil.rmtree(template)

            c = self.clone_tree("trust-marker-c")
            promoted = self.invoke("shell-env", cwd=c, cache=cache)
            self.assert_ok(promoted, "shell-env promoting a seeded target")
            self.assertIn(
                f"[cache] template promoted for key {key} (root)", promoted.stderr
            )
            self.assertTrue(template.is_dir(), "seeded target was not promoted")
            self.assertEqual(
                (template / ".forge-template-src").read_text().strip(), str(b_target)
            )

    @unittest.skipUnless(sys.platform == "darwin", "seeding is macOS-only")
    def test_37_promotion_warns_when_workspace_metadata_fails(self) -> None:
        cache = self.scratch / "meta-fail-cache"
        build = self.shell_run(self.root, cache, "cargo", "build")
        self.assert_ok(build, "cold build")
        manifest = self.root / "crates" / "a" / "Cargo.toml"
        original = manifest.read_text()
        try:
            manifest.write_text(original + '\n[dependencies]\nabsent = "99.0.0"\n')
            key = self.key(cache=cache)
            dead_w = cache / "w" / "abcdefabcdef"
            dead_target = dead_w / "target"
            dead_build = dead_target / "debug" / "build"
            dead_build.mkdir(parents=True)
            (dead_build / "payload").write_text("cached\n")
            (dead_target / ".forge-seed-key").write_text(
                f"{key}|{cache / 't' / key}\n"
            )
            (dead_w / "meta").write_text(
                f"worktree={self.scratch / 'meta-fail-dead'}\n"
                "workspace=root\n"
                f"target={dead_target}\n"
                f"created=1\nkey={key}\nkeyed_at={int(time.time()) - 100}\n"
            )
            promoted = self.invoke("promote", cwd=self.root, cache=cache)
            self.assert_ok(promoted, "promote with unreadable workspace metadata")
            self.assertIn(
                f"[cache] promote skipped for key {key}: cannot read workspace metadata",
                promoted.stderr,
            )
            self.assertNotIn("[cache] promoting", promoted.stderr)
            self.assertFalse(
                (cache / "t" / key).exists(),
                "template created despite workspace metadata failure",
            )
            entries = sorted(p.name for p in (cache / "t").iterdir())
            self.assertEqual(entries, [], f"metadata failure left cache/t entries: {entries}")
        finally:
            manifest.write_text(original)

    @unittest.skipUnless(sys.platform == "darwin", "seeding is macOS-only")
    @unittest.skipIf(os.geteuid() == 0, "unreadable files are readable as root")
    def test_38_promotion_copy_failure_warns_and_tries_next_candidate(self) -> None:
        with self.subTest(case="copy-failure"):
            cache = self.scratch / "copy-fail-cache"
            build = self.shell_run(self.root, cache, "cargo", "build")
            self.assert_ok(build, "cold build")
            key = self.key(cache=cache)
            target = Path(self.target_dir(cache=cache))
            blocker = target / "debug" / "unreadable"
            blocker.write_text("secret\n")
            os.chmod(blocker, 0)
            try:
                promoted = self.invoke("promote", cwd=self.root, cache=cache)
                self.assert_ok(promoted, "promote with unreadable source file")
                self.assertIn(
                    f"[cache] promote skipped: copy failed for {target} (key {key})",
                    promoted.stderr,
                )
                self.assertFalse(
                    (cache / "t" / key).exists(), "template created on copy failure"
                )
                entries = sorted(p.name for p in (cache / "t").iterdir())
                self.assertEqual(
                    entries, [], f"copy failure left cache/t entries: {entries}"
                )
            finally:
                os.chmod(blocker, 0o644)

        with self.subTest(case="fallback-after-copy-skip"):
            cache = self.scratch / "fallback-cache"
            build = self.shell_run(self.root, cache, "cargo", "build")
            self.assert_ok(build, "live cached build")
            key = self.key(cache=cache)
            live_target = Path(self.target_dir(cache=cache))
            dead = self.clone_tree("fallback-dead")
            dead_build = self.shell_run(dead, cache, "cargo", "build")
            self.assert_ok(dead_build, "dead cached build")
            dead_target = Path(self.target_dir(cwd=dead, cache=cache))
            blocker = dead_target / "debug" / "unreadable"
            blocker.write_text("secret\n")
            os.chmod(blocker, 0)
            shutil.rmtree(dead)
            tmpl = cache / "t" / key
            if tmpl.exists():
                shutil.rmtree(tmpl)
            b = self.clone_tree("fallback-b")
            try:
                promoted = self.invoke("shell-env", cwd=b, cache=cache)
                self.assert_ok(promoted, "shell-env falling back to the second candidate")
                self.assertIn(
                    f"[cache] promote skipped: copy failed for {dead_target} (key {key})",
                    promoted.stderr,
                )
                self.assertIn(
                    f"[cache] template promoted for key {key} (root)", promoted.stderr
                )
                self.assertTrue(tmpl.is_dir(), "template missing after candidate fallback")
                self.assertEqual(
                    (tmpl / ".forge-template-src").read_text().strip(), str(live_target)
                )
                leftovers = [
                    p.name
                    for p in (cache / "t").iterdir()
                    if p.name.startswith(".tmp.")
                ]
                self.assertEqual(
                    leftovers,
                    [],
                    f"candidate fallback left staging dirs: {leftovers}",
                )
            finally:
                os.chmod(blocker, 0o644)

    @unittest.skipUnless(sys.platform == "darwin", "seeding is macOS-only")
    def test_39_shell_env_does_not_block_on_held_template_lock(self) -> None:
        cache = self.scratch / "nonblock-cache"
        build = self.shell_run(self.root, cache, "cargo", "build")
        self.assert_ok(build, "cold build")
        key = self.key(cache=cache)
        tmpl = cache / "t" / key
        lock = cache / "t" / f".lock.{key}"
        lock.mkdir(parents=True, exist_ok=True)
        (lock / "pid").write_text(f"{os.getpid()}\n{self.ps_start_token(os.getpid())}\n")
        b = self.clone_tree("nonblock-b")
        b_target = Path(self.target_dir(cwd=b, cache=cache))

        start = time.monotonic()
        second = self.invoke("shell-env", cwd=b, cache=cache)
        elapsed = time.monotonic() - start
        self.assert_ok(second, "shell-env with held template lock")
        self.assertLess(elapsed, 10.0, "shell-env waited on a held template lock")
        self.assertIn(
            f"[cache] promote skipped for key {key}: template lock busy", second.stderr
        )
        self.assertNotIn("[cache] promoting", second.stderr)
        self.assertNotIn("template promoted", second.stderr)
        self.assertFalse(tmpl.exists(), "promoted despite held template lock")
        self.assertIn("export FORGE_CHECK_CACHE_WS=root", second.stdout)
        self.assertIn("export CARGO_TARGET_DIR=", second.stdout)
        self.assertIn("export RUSTFLAGS=", second.stdout)
        self.assertFalse(
            (b_target / ".forge-seed-key").exists(),
            "seeded B while another promoter held the template lock",
        )
        self.assertTrue(lock.is_dir(), "lock owned by another process was removed")

        # Blocking promote reclaims a lock whose pid is alive but whose
        # process start token does not match (pid reuse).
        cache2 = self.scratch / "token-lock-cache"
        build2 = self.shell_run(self.root, cache2, "cargo", "build")
        self.assert_ok(build2, "cold build for token lock")
        key2 = self.key(cache=cache2)
        lock2 = cache2 / "t" / f".lock.{key2}"
        lock2.mkdir(parents=True)
        sleeper = subprocess.Popen(["sleep", "30"])
        try:
            (lock2 / "pid").write_text(f"{sleeper.pid}\nstale-start-token\n")
            start = time.monotonic()
            promoted = self.invoke("promote", cwd=self.root, cache=cache2)
            self.assert_ok(promoted, "promote reclaiming token-mismatched lock")
            self.assertLess(
                time.monotonic() - start, 5.0, "token-mismatched lock stalled promote"
            )
            self.assertTrue(
                (cache2 / "t" / key2).is_dir(), "promote did not reclaim stale token lock"
            )
            self.assertFalse(lock2.exists(), "token-mismatched lock kept after promote")
        finally:
            sleeper.kill()
            sleeper.wait(timeout=5)

    @unittest.skipUnless(sys.platform == "darwin", "seeding is macOS-only")
    def test_40_top_level_and_symlinked_lock_files_skip_promotion(self) -> None:
        with self.subTest(case="top-level-lock-held"):
            cache = self.scratch / "top-lock-cache"
            build = self.shell_run(self.root, cache, "cargo", "build")
            self.assert_ok(build, "cold build")
            key = self.key(cache=cache)
            target = Path(self.target_dir(cache=cache))
            tmpl = cache / "t" / key
            top_lock = target / ".cargo-lock"
            top_lock.write_text("")
            fd = os.open(top_lock, os.O_RDONLY)
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                skipped = self.invoke("shell-env", cwd=self.root, cache=cache)
                self.assert_ok(skipped, "shell-env with a held top-level lock")
                self.assertNotIn("template promoted", skipped.stderr)
                self.assertFalse(tmpl.exists(), "promoted with a held top-level lock")
                self.assertIn("export CARGO_TARGET_DIR=", skipped.stdout)
                fcntl.flock(fd, fcntl.LOCK_UN)
            finally:
                os.close(fd)
            promoted = self.invoke("shell-env", cwd=self.root, cache=cache)
            self.assert_ok(promoted, "shell-env after releasing the top-level lock")
            self.assertIn(
                f"[cache] template promoted for key {key} (root)", promoted.stderr
            )
            self.assertTrue(tmpl.is_dir(), "template missing after lock release")

        with self.subTest(case="symlinked-profile-lock"):
            cache = self.scratch / "symlink-lock-cache"
            build = self.shell_run(self.root, cache, "cargo", "build")
            self.assert_ok(build, "cold build")
            key = self.key(cache=cache)
            target = Path(self.target_dir(cache=cache))
            tmpl = cache / "t" / key
            lock = target / "debug" / ".cargo-lock"
            self.assertTrue(lock.is_file(), f"cargo build left no lock file {lock}")
            lock.unlink()
            link_target = self.scratch / "symlink-lock-target"
            link_target.write_text("not a lock\n")
            lock.symlink_to(link_target)
            skipped = self.invoke("shell-env", cwd=self.root, cache=cache)
            self.assert_ok(skipped, "shell-env with a symlinked profile lock")
            self.assertNotIn("template promoted", skipped.stderr)
            self.assertFalse(tmpl.exists(), "promoted with a symlinked profile lock")
            lock.unlink()
            promoted = self.invoke("shell-env", cwd=self.root, cache=cache)
            self.assert_ok(promoted, "shell-env after removing the symlinked lock")
            self.assertIn(
                f"[cache] template promoted for key {key} (root)", promoted.stderr
            )
            self.assertTrue(tmpl.is_dir(), "template missing after removing symlink lock")

        with self.subTest(case="symlinked-profile-dir"):
            cache = self.scratch / "symlink-profile-cache"
            build = self.shell_run(self.root, cache, "cargo", "build")
            self.assert_ok(build, "cold build")
            key = self.key(cache=cache)
            target = Path(self.target_dir(cache=cache))
            tmpl = cache / "t" / key
            outside = self.scratch / "symlink-profile-outside-debug"
            shutil.move(str(target / "debug"), str(outside))
            (target / "debug").symlink_to(outside)
            (target / ".forge-seed-key").write_text(f"{key}|{tmpl}\n")
            skipped = self.invoke("shell-env", cwd=self.root, cache=cache)
            self.assert_ok(skipped, "shell-env with a symlinked profile dir")
            self.assertIn(
                f"[cache] promote skipped: {target} has a symlinked profile "
                f"directory (key {key})",
                skipped.stderr,
            )
            self.assertNotIn("[cache] promoting", skipped.stderr)
            self.assertNotIn("template promoted", skipped.stderr)
            self.assertFalse(tmpl.exists(), "promoted with a symlinked profile dir")

    @unittest.skipUnless(sys.platform == "darwin", "seeding is macOS-only")
    def test_41_shell_env_writes_meta_when_key_fails(self) -> None:
        shim_dir = self.scratch / "rustc-fail-shim"
        shim_dir.mkdir()
        shim = shim_dir / "rustc"
        shim.write_text("#!/usr/bin/env bash\nexit 1\n")
        shim.chmod(0o755)
        cache = self.scratch / "key-fail-cache"
        fail_env = self.make_env(cache=cache)
        fail_env["PATH"] = f"{shim_dir}:{fail_env.get('PATH', '')}"

        result = self.invoke("shell-env", cwd=self.root, cache=cache, env=fail_env)
        self.assert_ok(result, "shell-env with a failing rustc")
        self.assertIn(
            "[cache] shell-env: cannot compute template key for workspace root",
            result.stderr,
        )
        self.assertIn("export FORGE_CHECK_CACHE_WS=root", result.stdout)
        self.assertIn("export CARGO_TARGET_DIR=", result.stdout)
        self.assertIn("export RUSTFLAGS=", result.stdout)
        target = Path(self.target_dir(cwd=self.root, cache=cache))
        self.assertIn(
            f"export SCCACHE_BASEDIRS={shlex.quote(str(target))}",
            result.stdout.splitlines(),
        )
        meta = target.parent / "meta"
        self.assertTrue(meta.is_file(), "shell-env wrote no meta when the key failed")
        text = meta.read_text()
        self.assertIn("workspace=root", text)
        lines = text.splitlines()
        self.assertFalse(any(line.startswith("key=") for line in lines), text)
        self.assertFalse(any(line.startswith("keyed_at=") for line in lines), text)

        b = self.clone_tree("key-fail-b")
        b_target = Path(self.target_dir(cwd=b, cache=cache))
        seed_failed = self.invoke("seed", cwd=b, cache=cache, env=fail_env)
        self.assert_ok(seed_failed, "seed with a failing rustc")
        self.assertIn(
            f"[cache] seed skipped for {b_target}: cannot compute template key",
            seed_failed.stderr,
        )
        b_meta = b_target.parent / "meta"
        self.assertTrue(
            b_meta.is_file(), "seed wrote no meta before the key computation"
        )
        self.assertFalse(
            any(line.startswith("key=") for line in b_meta.read_text().splitlines()),
            b_meta.read_text(),
        )

        promote_failed = self.invoke(
            "promote", cwd=self.root, cache=cache, env=fail_env
        )
        self.assert_ok(promote_failed, "promote with a failing rustc")
        self.assertIn(
            "[cache] promote skipped: cannot compute template key "
            "for workspace root",
            promote_failed.stderr,
        )
        self.assertEqual(
            [
                p.name
                for p in (cache / "t").iterdir()
                if not p.name.startswith(".")
            ],
            [],
            "promote created a template with a failing rustc",
        )

        # An empty key drops the key and epoch recorded by the good stamp so a
        # build under changed inputs cannot inherit it.
        ok = self.invoke("shell-env", cwd=self.root, cache=cache)
        self.assert_ok(ok, "shell-env with a working rustc")
        good = meta.read_text().splitlines()
        self.assertTrue(any(line.startswith("key=") for line in good), meta.read_text())
        self.assertTrue(
            any(line.startswith("keyed_at=") for line in good), meta.read_text()
        )
        again = self.invoke("shell-env", cwd=self.root, cache=cache, env=fail_env)
        self.assert_ok(again, "shell-env with failing rustc after a good stamp")
        self.assertTrue(meta.is_file(), "meta removed when the key failed")
        dropped = meta.read_text().splitlines()
        self.assertFalse(
            any(line.startswith("key=") for line in dropped), meta.read_text()
        )
        self.assertFalse(
            any(line.startswith("keyed_at=") for line in dropped), meta.read_text()
        )
        self.assertIn("workspace=root", dropped)

    @unittest.skipUnless(sys.platform == "darwin", "shell-env is macOS-only")
    def test_42_sccache_basedirs_absolute_and_colon_free(self) -> None:
        cache = self.scratch / "basedirs-cache"
        rel = "relative-target"
        rel_env = self.make_env(cache=cache, extra={"CARGO_TARGET_DIR": rel})
        relative = self.invoke("shell-env", cwd=self.root, env=rel_env)
        self.assert_ok(relative, "shell-env with a relative target")
        rel_lines = relative.stdout.splitlines()
        self.assertIn("export CARGO_TARGET_DIR=relative-target", rel_lines)
        self.assertIn(
            f"export SCCACHE_BASEDIRS={self.root / rel}", rel_lines
        )

        colon = self.scratch / "colon:target"
        colon_env = self.make_env(cache=cache, extra={"CARGO_TARGET_DIR": str(colon)})
        with_colon = self.invoke("shell-env", cwd=self.root, env=colon_env)
        self.assert_ok(with_colon, "shell-env with a colon target")
        colon_lines = with_colon.stdout.splitlines()
        self.assertFalse(
            any(line.startswith("export SCCACHE_BASEDIRS=") for line in colon_lines),
            f"colon target exported SCCACHE_BASEDIRS: {colon_lines}",
        )
        self.assertIn(f"export CARGO_TARGET_DIR={colon}", colon_lines)
        self.assertIn("export RUSTFLAGS=-D\\ warnings", colon_lines)

    def test_43_gc_keeps_dead_target_while_promotion_running(self) -> None:
        cache = self.scratch / "gc-promote-cache"
        self.assert_ok(self.invoke("ensure-root", cache=cache), "ensure-root")
        key = "aaaaaaaaaaaaaaaa"
        w = cache / "w" / "111111111111"
        target = w / "target"
        target.mkdir(parents=True)
        (target / "debug" / "build").mkdir(parents=True)
        (target / "debug" / "build" / "artifact").write_text("x\n")
        dead = self.scratch / "gc-promote-dead"
        dead.mkdir()
        (w / "meta").write_text(
            f"worktree={dead}\nworkspace=root\ntarget={target}\n"
            f"created=1\nkey={key}\nkeyed_at=1\n"
        )
        shutil.rmtree(dead)
        lock = cache / "t" / f".lock.{key}"
        lock.mkdir(parents=True)
        (lock / "pid").write_text(f"{os.getpid()}\n")

        dry = self.invoke("gc", "--dry-run", cache=cache)
        self.assert_ok(dry, "gc --dry-run while promotion lock held")
        self.assertIn(
            f"[gc] would keep dead worktree target {w} (promotion running)",
            dry.stdout,
        )
        self.assertNotIn(f"would remove dead worktree target {w}", dry.stdout)
        self.assertTrue(w.exists(), "--dry-run removed a locked dead target")
        self.assertTrue(lock.is_dir(), "--dry-run removed a held template lock dir")

        kept = self.invoke("gc", cache=cache)
        self.assert_ok(kept, "gc while promotion lock held")
        self.assertIn(
            f"[gc] kept dead worktree target {w} (promotion running)", kept.stdout
        )
        self.assertNotIn(f"removed dead worktree target {w}", kept.stdout)
        self.assertTrue(w.exists(), "gc removed a dead target while promotion lock held")
        self.assertTrue(lock.is_dir(), "gc removed a held template lock dir")

        shutil.rmtree(lock)
        removed = self.invoke("gc", cache=cache)
        self.assert_ok(removed, "gc after lock removed")
        self.assertIn(f"[gc] removed dead worktree target {w}", removed.stdout)
        self.assertFalse(
            w.exists(), "gc did not remove the dead target after lock removal"
        )
        self.assertFalse(
            lock.exists(), "gc left its key lock after removing the dead target"
        )

    @unittest.skipUnless(sys.platform == "darwin", "seeding is macOS-only")
    def test_44_promote_ignores_external_own_target(self) -> None:
        cache = self.scratch / "external-own-cache"
        key = self.key(cache=cache)
        outer = self.scratch / "external-own"
        target = outer / "target"
        build = target / "debug" / "build" / "marker"
        build.mkdir(parents=True)
        (build / "artifact").write_text("external\n")
        stamp = int(time.time()) - 100
        for path in (target / "debug", target / "debug" / "build"):
            os.utime(path, (stamp + 10, stamp + 10))
        (outer / "meta").write_text(
            f"worktree={self.root}\nworkspace=root\ntarget={target}\n"
            f"created=1\nkey={key}\nkeyed_at={stamp}\n"
        )
        before_meta = (outer / "meta").read_bytes()
        env = self.make_env(cache=cache, extra={"CARGO_TARGET_DIR": str(target)})
        result = self.invoke("shell-env", cwd=self.root, env=env)
        self.assert_ok(result, "shell-env with an external own target")
        self.assertNotIn("promoting", result.stderr)
        self.assertNotIn("promoted", result.stderr)
        self.assertFalse(
            (cache / "t" / key).exists(),
            "promoted a target outside the cache root",
        )
        self.assertEqual(
            (outer / "meta").read_bytes(),
            before_meta,
            "shell-env rewrote an external target's meta",
        )

        outer2 = self.scratch / "external-own-nometa"
        target2 = outer2 / "target"
        build2 = target2 / "debug" / "build"
        build2.mkdir(parents=True)
        (build2 / "artifact").write_text("external\n")
        env2 = self.make_env(cache=cache, extra={"CARGO_TARGET_DIR": str(target2)})
        result2 = self.invoke("shell-env", cwd=self.root, env=env2)
        self.assert_ok(result2, "shell-env with a meta-less external target")
        self.assertFalse(
            (outer2 / "meta").exists(),
            "shell-env created meta for an external target",
        )
        self.assertFalse(
            (target2 / ".forge-seed-key").exists(),
            "shell-env seeded a meta-less external target",
        )
        self.assertFalse(
            (cache / "t" / key).exists(),
            "promoted a meta-less external target",
        )

    @unittest.skipUnless(sys.platform == "darwin", "seeding is macOS-only")
    def test_45_cache_root_glob_metacharacters(self) -> None:
        cache = self.scratch / "cache-br[ack]et"
        build = self.shell_run(self.root, cache, "cargo", "build")
        self.assert_ok(build, "cold build with a bracket cache root")
        key = self.key(cache=cache)
        b = self.clone_tree("bracket-b")
        b_target = Path(self.target_dir(cwd=b, cache=cache))
        promoted = self.invoke("shell-env", cwd=b, cache=cache)
        self.assert_ok(promoted, "shell-env promoting across a bracket cache root")
        self.assertIn(
            f"[cache] template promoted for key {key} (root)", promoted.stderr
        )
        self.assertTrue(
            (cache / "t" / key).is_dir(), "template missing for bracket cache root"
        )
        self.assertTrue(
            (b_target / ".forge-seed-key").is_file(),
            "B not seeded for bracket cache root",
        )

    @unittest.skipUnless(sys.platform == "darwin", "seeding is macOS-only")
    def test_46_malformed_meta_and_parent_symlink(self) -> None:
        corruptions = (
            (
                "duplicate-key",
                lambda text, key: text.rstrip("\n") + f"\nkey={key}\n",
            ),
            (
                "bad-keyed-at",
                lambda text, key: re.sub(
                    r"^keyed_at=.*$", "keyed_at=abc", text, flags=re.MULTILINE
                ),
            ),
            (
                "zero-keyed-at",
                lambda text, key: re.sub(
                    r"^keyed_at=.*$", "keyed_at=0", text, flags=re.MULTILINE
                ),
            ),
        )
        for label, corrupt in corruptions:
            with self.subTest(case=label):
                cache = self.scratch / f"malformed-meta-{label}"
                build = self.shell_run(self.root, cache, "cargo", "build")
                self.assert_ok(build, "cold build for malformed meta")
                key = self.key(cache=cache)
                root_target = Path(self.target_dir(cache=cache))
                meta = root_target.parent / "meta"
                self.assertTrue(meta.is_file(), "source meta missing")
                lock = cache / "t" / f".lock.{key}"
                lock.mkdir(parents=True)
                (lock / "pid").write_text(
                    f"{os.getpid()}\n{self.ps_start_token(os.getpid())}\n"
                )
                healthy = self.clone_tree(f"malformed-healthy-{label}")
                try:
                    healthy_build = self.shell_run(healthy, cache, "cargo", "build")
                    self.assert_ok(healthy_build, "healthy cached build")
                finally:
                    shutil.rmtree(lock, ignore_errors=True)
                healthy_target = Path(self.target_dir(cwd=healthy, cache=cache))
                self.assertNotEqual(healthy_target, root_target)
                meta.write_text(corrupt(meta.read_text(), key))
                b = self.clone_tree(f"malformed-b-{label}")
                b_target = Path(self.target_dir(cwd=b, cache=cache))
                result = self.invoke("shell-env", cwd=b, cache=cache)
                self.assert_ok(result, f"shell-env with {label} meta")
                self.assertNotIn("Traceback", result.stderr)
                self.assertIn(
                    f"[cache] template promoted for key {key} (root)", result.stderr
                )
                tmpl = cache / "t" / key
                self.assertTrue(
                    tmpl.is_dir(),
                    f"healthy cached target was not promoted with {label} meta",
                )
                self.assertEqual(
                    (tmpl / ".forge-template-src").read_text().strip(),
                    str(healthy_target),
                )
                self.assertNotIn(
                    f"[cache] promoting {root_target} for key {key} (root)",
                    result.stderr,
                )
                self.assertTrue(
                    (b_target / ".forge-seed-key").is_file(),
                    f"B was not seeded from the healthy template with {label} meta",
                )

        with self.subTest(case="parent-symlink"):
            cache = self.scratch / "parent-symlink-cache"
            self.assert_ok(self.invoke("ensure-root", cache=cache), "ensure-root")
            key = self.key(cache=cache)
            outside = self.scratch / "parent-symlink-outside"
            outside_target = outside / "target"
            (outside_target / "debug" / "build").mkdir(parents=True)
            (outside_target / "debug" / "build" / "artifact").write_text("x\n")
            parent_link = cache / "w" / "111111111111"
            link_target = parent_link / "target"
            (outside / "meta").write_text(
                f"worktree={self.root}\nworkspace=root\ntarget={link_target}\n"
                f"created=1\nkey={key}\nkeyed_at={int(time.time()) - 100}\n"
            )
            parent_link.symlink_to(outside)
            b = self.clone_tree("parent-symlink-b")
            b_target = Path(self.target_dir(cwd=b, cache=cache))
            result = self.invoke("shell-env", cwd=b, cache=cache)
            self.assert_ok(result, "shell-env with a symlinked meta parent")
            self.assertNotIn("Traceback", result.stderr)
            self.assertNotIn("[cache] promoting", result.stderr)
            self.assertFalse(
                (cache / "t" / key).exists(),
                "promoted through a symlinked meta parent",
            )
            self.assertFalse(
                (b_target / ".forge-seed-key").exists(),
                "seeded B through a symlinked meta parent",
            )

    @unittest.skipUnless(sys.platform == "darwin", "seeding is macOS-only")
    def test_47_candidate_order_and_shell_workspace_cached_promotion(self) -> None:
        with self.subTest(case="own-before-cached"):
            cache = self.scratch / "order-own-cache"
            self.assert_ok(self.invoke("ensure-root", cache=cache), "ensure-root")
            key = self.key(cache=cache)
            lock = cache / "t" / f".lock.{key}"
            lock.mkdir(parents=True)
            (lock / "pid").write_text(
                f"{os.getpid()}\n{self.ps_start_token(os.getpid())}\n"
            )
            cached = self.clone_tree("order-own-cached")
            try:
                own_build = self.shell_run(self.root, cache, "cargo", "build")
                self.assert_ok(own_build, "own target build")
                cached_build = self.shell_run(cached, cache, "cargo", "build")
                self.assert_ok(cached_build, "cached target build")
            finally:
                shutil.rmtree(lock, ignore_errors=True)
            own_target = Path(self.target_dir(cache=cache))
            cached_target = Path(self.target_dir(cwd=cached, cache=cache))
            self.assertNotEqual(own_target, cached_target)
            promoted = self.invoke("shell-env", cwd=self.root, cache=cache)
            self.assert_ok(promoted, "shell-env promoting own before cached")
            tmpl = cache / "t" / key
            self.assertIn(
                f"[cache] promoting {own_target} for key {key} (root)",
                promoted.stderr,
            )
            self.assertNotIn(
                f"[cache] promoting {cached_target} for key {key} (root)",
                promoted.stderr,
            )
            self.assertEqual(
                (tmpl / ".forge-template-src").read_text().strip(),
                str(own_target),
            )

        with self.subTest(case="dead-before-live"):
            cache = self.scratch / "order-dead-cache"
            self.assert_ok(self.invoke("ensure-root", cache=cache), "ensure-root")
            key = self.key(cache=cache)
            lock = cache / "t" / f".lock.{key}"
            lock.mkdir(parents=True)
            (lock / "pid").write_text(
                f"{os.getpid()}\n{self.ps_start_token(os.getpid())}\n"
            )
            dead = self.clone_tree("order-dead-tree")
            live = self.clone_tree("order-live-tree")
            try:
                dead_build = self.shell_run(dead, cache, "cargo", "build")
                self.assert_ok(dead_build, "dead cached build")
                live_build = self.shell_run(live, cache, "cargo", "build")
                self.assert_ok(live_build, "live cached build")
            finally:
                shutil.rmtree(lock, ignore_errors=True)
            dead_target = Path(self.target_dir(cwd=dead, cache=cache))
            live_target = Path(self.target_dir(cwd=live, cache=cache))
            shutil.rmtree(dead)
            probe = self.clone_tree("order-probe-tree")
            promoted = self.invoke("shell-env", cwd=probe, cache=cache)
            self.assert_ok(promoted, "shell-env preferring the dead cached target")
            tmpl = cache / "t" / key
            self.assertIn(
                f"[cache] promoting {dead_target} for key {key} (root)",
                promoted.stderr,
            )
            self.assertNotIn(
                f"[cache] promoting {live_target} for key {key} (root)",
                promoted.stderr,
            )
            self.assertEqual(
                (tmpl / ".forge-template-src").read_text().strip(),
                str(dead_target),
            )

        with self.subTest(case="shell-workspace-candidate"):
            cache = self.scratch / "order-shell-cache"
            self.assert_ok(self.invoke("ensure-root", cache=cache), "ensure-root")
            shell_key = self.key("shell", cache=cache)
            w = cache / "w" / "abcdefabcdef"
            shell_target = w / "shell" / "target"
            (shell_target / "debug" / "build" / "payload").mkdir(parents=True)
            (shell_target / "debug" / "build" / "payload" / "out.txt").write_text(
                "shell\n"
            )
            tmpl = cache / "t" / shell_key
            (shell_target / ".forge-seed-key").write_text(
                f"{shell_key}|{tmpl}\n"
            )
            stamp = int(time.time()) - 100
            (w / "shell" / "meta").write_text(
                f"worktree={self.root}\nworkspace=shell\n"
                f"target={shell_target}\ncreated=1\n"
                f"key={shell_key}\nkeyed_at={stamp}\n"
            )
            b = self.clone_tree("order-shell-b")
            b_target = Path(self.target_dir("shell", cwd=b, cache=cache))
            promoted = self.invoke("shell-env", "shell", cwd=b, cache=cache)
            self.assert_ok(
                promoted, "shell-env shell promoting a cached shell target"
            )
            self.assertIn(
                f"[cache] promoting {shell_target} for key {shell_key} (shell)",
                promoted.stderr,
            )
            self.assertIn(
                f"[cache] template promoted for key {shell_key} (shell)",
                promoted.stderr,
            )
            self.assertEqual(
                (tmpl / ".forge-template-src").read_text().strip(),
                str(shell_target),
            )
            self.assertTrue(
                (b_target / ".forge-seed-key").is_file(),
                "B shell target was not seeded from the promoted shell template",
            )

    @unittest.skipUnless(sys.platform == "darwin", "seeding is macOS-only")
    def test_48_dead_locks_reclaimed_and_tokenless_live_lock_kept(self) -> None:
        with self.subTest(case="shell-env-reclaims-dead-template-lock"):
            cache = self.scratch / "reclaim-template-cache"
            build = self.shell_run(self.root, cache, "cargo", "build")
            self.assert_ok(build, "cold build")
            key = self.key(cache=cache)
            dead = subprocess.Popen(["true"])
            dead.wait()
            lock = cache / "t" / f".lock.{key}"
            lock.mkdir(parents=True)
            (lock / "pid").write_text(f"{dead.pid}\n")
            promoted = self.invoke("shell-env", cwd=self.root, cache=cache)
            self.assert_ok(promoted, "shell-env with a dead template lock")
            self.assertNotIn("template lock busy", promoted.stderr)
            self.assertIn(
                f"[cache] template promoted for key {key} (root)", promoted.stderr
            )
            self.assertTrue(
                (cache / "t" / key).is_dir(),
                "dead-owner template lock blocked promotion",
            )
            self.assertFalse(lock.exists(), "dead template lock kept after promote")

        with self.subTest(case="tokenless-live-pid-lock-kept"):
            cache = self.scratch / "tokenless-lock-cache"
            build = self.shell_run(self.root, cache, "cargo", "build")
            self.assert_ok(build, "cold build")
            key = self.key(cache=cache)
            lock = cache / "t" / f".lock.{key}"
            lock.mkdir(parents=True)
            (lock / "pid").write_text(f"{os.getpid()}\n")
            skipped = self.invoke("shell-env", cwd=self.root, cache=cache)
            self.assert_ok(skipped, "shell-env with a tokenless live pid lock")
            self.assertIn(
                f"[cache] promote skipped for key {key}: template lock busy",
                skipped.stderr,
            )
            self.assertNotIn("[cache] promoting", skipped.stderr)
            self.assertFalse(
                (cache / "t" / key).exists(),
                "promoted while a tokenless live pid held the lock",
            )
            self.assertTrue(
                lock.is_dir(), "tokenless live pid lock was reclaimed as dead"
            )

        with self.subTest(case="gc-reclaims-dead-key-lock-on-dead-target"):
            cache = self.scratch / "gc-dead-target-lock-cache"
            self.assert_ok(self.invoke("ensure-root", cache=cache), "ensure-root")
            key = "aaaaaaaaaaaaaaaa"
            w = cache / "w" / "111111111111"
            target = w / "target"
            target.mkdir(parents=True)
            dead_tree = self.scratch / "gc-dead-target-lock-worktree"
            dead_tree.mkdir()
            (w / "meta").write_text(
                f"worktree={dead_tree}\nworkspace=root\ntarget={target}\n"
                f"created=1\nkey={key}\nkeyed_at=1\n"
            )
            shutil.rmtree(dead_tree)
            dead = subprocess.Popen(["true"])
            dead.wait()
            lock = cache / "t" / f".lock.{key}"
            lock.mkdir(parents=True)
            (lock / "pid").write_text(f"{dead.pid}\n")
            removed = self.invoke("gc", cache=cache)
            self.assert_ok(removed, "gc with dead key lock on dead target")
            self.assertIn(f"[gc] removed dead worktree target {w}", removed.stdout)
            self.assertFalse(w.exists(), "dead target kept under a dead key lock")
            self.assertFalse(lock.exists(), "gc left a dead key lock")

        with self.subTest(case="gc-reclaims-dead-lock-on-template"):
            cache = self.scratch / "gc-dead-template-lock-cache"
            self.assert_ok(self.invoke("ensure-root", cache=cache), "ensure-root")
            k_root = self.key("root", cache=cache)
            k_shell = self.key("shell", cache=cache)
            dead_key = "bbbbbbbbbbbbbbbb"
            while dead_key in (k_root, k_shell):
                dead_key = "e" + dead_key[1:]
            tmpl = cache / "t" / dead_key
            tmpl.mkdir(parents=True)
            (tmpl / "payload").write_text("x\n")
            dead = subprocess.Popen(["true"])
            dead.wait()
            tlock = cache / "t" / f".lock.{dead_key}"
            tlock.mkdir()
            (tlock / "pid").write_text(f"{dead.pid}\n")
            removed = self.invoke("gc", cache=cache)
            self.assert_ok(removed, "gc with dead lock on unreferenced template")
            self.assertIn(
                f"[gc] removed unreferenced template {tmpl}", removed.stdout
            )
            self.assertFalse(tmpl.exists(), "template kept under a dead lock")
            self.assertFalse(tlock.exists(), "gc left a dead template lock")

        with self.subTest(case="aged-empty-lock-reclaim-and-refusal"):
            # Deterministic empty-owner fixtures: no seam needed. Each lock dir
            # is aged past the grace window: an absent or zero-byte pid file is
            # reclaimed; a newline-only pid file is refused because it is
            # non-empty while lock_pid reads empty, and a symlink pid entry
            # (including a dangling one) is refused because it is a
            # symlink/non-regular entry. Dead-pid reclaim lives in the earlier
            # subtests.
            refusal_kinds = ("newline", "dangling-symlink", "symlink-empty-file")
            for label, pid_kind in (
                ("aged-empty-no-pid", None),
                ("aged-zero-byte-pid", "empty"),
                ("aged-newline-pid-refused", "newline"),
                ("aged-dangling-symlink-pid-refused", "dangling-symlink"),
                ("aged-symlink-empty-file-pid-refused", "symlink-empty-file"),
            ):
                with self.subTest(lock=label):
                    cache = self.scratch / f"lock-empty-guard-{label}"
                    build = self.shell_run(self.root, cache, "cargo", "build")
                    self.assert_ok(build, f"cold build for {label}")
                    key = self.key(cache=cache)
                    lock = cache / "t" / f".lock.{key}"
                    lock.mkdir(parents=True)
                    pid = lock / "pid"
                    empty_target = self.scratch / f"lock-empty-guard-{label}-target"
                    if pid_kind == "empty":
                        pid.write_text("")
                    elif pid_kind == "newline":
                        pid.write_text("\n")
                    elif pid_kind == "dangling-symlink":
                        pid.symlink_to(lock / "missing-pid-target")
                    elif pid_kind == "symlink-empty-file":
                        empty_target.write_text("")
                        pid.symlink_to(empty_target)
                    aged = time.time() - 10
                    os.utime(lock, (aged, aged))
                    promoted = self.invoke("shell-env", cwd=self.root, cache=cache)
                    self.assert_ok(promoted, f"shell-env with {label} template lock")
                    if pid_kind in refusal_kinds:
                        self.assertIn(
                            f"[cache] promote skipped for key {key}: "
                            "template lock busy",
                            promoted.stderr,
                        )
                        self.assertNotIn("[cache] promoting", promoted.stderr)
                        self.assertNotIn("template promoted", promoted.stderr)
                        self.assertTrue(
                            lock.is_dir(), f"{label} lock dir removed on refusal"
                        )
                        if pid_kind == "newline":
                            self.assertEqual(
                                pid.read_text(), "\n", f"{label} pid file changed"
                            )
                        elif pid_kind == "dangling-symlink":
                            self.assertTrue(
                                pid.is_symlink(), f"{label} pid symlink removed"
                            )
                            self.assertEqual(
                                os.readlink(pid),
                                str(lock / "missing-pid-target"),
                                f"{label} pid symlink retargeted",
                            )
                            self.assertFalse(
                                (lock / "missing-pid-target").exists(),
                                f"{label} dangling pid symlink target created",
                            )
                        else:
                            self.assertTrue(
                                pid.is_symlink(), f"{label} pid symlink removed"
                            )
                            self.assertEqual(
                                os.readlink(pid),
                                str(empty_target),
                                f"{label} pid symlink retargeted",
                            )
                            self.assertEqual(
                                empty_target.read_text(),
                                "",
                                f"{label} pid symlink target changed",
                            )
                        self.assertFalse(
                            (cache / "t" / key).exists(),
                            f"{label} lock promoted despite refusal",
                        )
                    else:
                        self.assertNotIn("template lock busy", promoted.stderr)
                        self.assertIn(
                            f"[cache] template promoted for key {key} (root)",
                            promoted.stderr,
                        )
                        self.assertTrue(
                            (cache / "t" / key).is_dir(),
                            f"{label} lock blocked promotion",
                        )
                        self.assertFalse(
                            lock.exists(), f"{label} lock kept after promote"
                        )

    @unittest.skipUnless(sys.platform == "darwin", "seeding is macOS-only")
    def test_49_lock_token_independent_of_tz_and_locale(self) -> None:
        with self.subTest(case="live-holder-not-reclaimed"):
            cache = self.scratch / "tz-lock-cache"
            build = self.shell_run(self.root, cache, "cargo", "build")
            self.assert_ok(build, "cold build")
            key = self.key(cache=cache)
            lock = cache / "t" / f".lock.{key}"
            sleeper = subprocess.Popen(["sleep", "60"])
            try:
                lock.mkdir(parents=True)
                token = self.ps_start_token(sleeper.pid)
                (lock / "pid").write_text(f"{sleeper.pid}\n{token}\n")
                for label, extra in (
                    ("asia-kolkata", {"TZ": "Asia/Kolkata"}),
                    (
                        "los-angeles-c",
                        {"TZ": "America/Los_Angeles", "LC_ALL": "C"},
                    ),
                ):
                    with self.subTest(env=label):
                        env = self.make_env(cache, extra)
                        result = self.invoke("shell-env", cwd=self.root, env=env)
                        self.assert_ok(result, "shell-env under a different TZ")
                        self.assertIn(
                            f"[cache] promote skipped for key {key}: "
                            "template lock busy",
                            result.stderr,
                        )
                        self.assertNotIn("[cache] promoting", result.stderr)
                        self.assertFalse(
                            (cache / "t" / key).exists(),
                            "promoted over a live lock under a different TZ",
                        )
                        self.assertTrue(
                            lock.is_dir(),
                            "live lock reclaimed under a different TZ or locale",
                        )
            finally:
                sleeper.kill()
                sleeper.wait(timeout=5)

        with self.subTest(case="empty-ps-output-means-alive"):
            cache = self.scratch / "ps-fail-lock-cache"
            build = self.shell_run(self.root, cache, "cargo", "build")
            self.assert_ok(build, "cold build")
            key = self.key(cache=cache)
            lock = cache / "t" / f".lock.{key}"
            sleeper = subprocess.Popen(["sleep", "60"])
            try:
                lock.mkdir(parents=True)
                token = self.ps_start_token(sleeper.pid)
                (lock / "pid").write_text(f"{sleeper.pid}\n{token}\n")
                shim_dir = self.scratch / "ps-fail-shim"
                shim_dir.mkdir()
                shim = shim_dir / "ps"
                shim.write_text("#!/usr/bin/env bash\nexit 1\n")
                shim.chmod(0o755)
                env = self.make_env(cache)
                env["PATH"] = f"{shim_dir}:{env.get('PATH', '')}"
                result = self.invoke("shell-env", cwd=self.root, env=env)
                self.assert_ok(result, "shell-env with a failing ps")
                self.assertIn(
                    f"[cache] promote skipped for key {key}: template lock busy",
                    result.stderr,
                )
                self.assertNotIn("[cache] promoting", result.stderr)
                self.assertFalse(
                    (cache / "t" / key).exists(),
                    "promoted over a live lock when ps output was empty",
                )
                self.assertTrue(
                    lock.is_dir(), "live lock reclaimed when ps output was empty"
                )
            finally:
                sleeper.kill()
                sleeper.wait(timeout=5)

    def test_50_gc_keeps_dead_target_under_any_nested_key_lock(self) -> None:
        cache = self.scratch / "gc-nested-key-cache"
        self.assert_ok(self.invoke("ensure-root", cache=cache), "ensure-root")
        k_root = "aaaaaaaaaaaaaaaa"
        k_shell = "bbbbbbbbbbbbbbbb"
        w = cache / "w" / "111111111111"
        target = w / "target"
        shell_target = w / "shell" / "target"
        for t in (target, shell_target):
            (t / "debug" / "build").mkdir(parents=True)
            (t / "debug" / "build" / "artifact").write_text("x\n")
        dead = self.scratch / "gc-nested-key-dead"
        dead.mkdir()
        (w / "meta").write_text(
            f"worktree={dead}\nworkspace=root\ntarget={target}\n"
            f"created=1\nkey={k_root}\nkeyed_at=1\n"
        )
        (w / "shell" / "meta").write_text(
            f"worktree={dead}\nworkspace=shell\ntarget={shell_target}\n"
            f"created=1\nkey={k_shell}\nkeyed_at=1\n"
        )
        shutil.rmtree(dead)
        lock = cache / "t" / f".lock.{k_shell}"
        lock.mkdir(parents=True)
        (lock / "pid").write_text(
            f"{os.getpid()}\n{self.ps_start_token(os.getpid())}\n"
        )

        dry = self.invoke("gc", "--dry-run", cache=cache)
        self.assert_ok(dry, "gc --dry-run with a nested shell key lock")
        self.assertIn(
            f"[gc] would keep dead worktree target {w} (promotion running)",
            dry.stdout,
        )
        self.assertIn(
            f"[gc] would keep dead worktree target {w / 'shell'} "
            "(promotion running)",
            dry.stdout,
        )
        for line in dry.stdout.splitlines():
            if line.startswith("[gc] would remove dead worktree target"):
                self.fail(
                    f"dry-run planned removal under a held nested key lock: {line}"
                )
        self.assertTrue(w.exists(), "--dry-run removed a locked dead target")
        self.assertTrue(shell_target.exists(), "--dry-run removed a shell target")

        kept = self.invoke("gc", cache=cache)
        self.assert_ok(kept, "gc with a nested shell key lock")
        self.assertIn(
            f"[gc] kept dead worktree target {w} (promotion running)", kept.stdout
        )
        self.assertIn(
            f"[gc] kept dead worktree target {w / 'shell'} (promotion running)",
            kept.stdout,
        )
        for line in kept.stdout.splitlines():
            if line.startswith("[gc] removed dead worktree target"):
                self.fail(f"gc removed a target under a held nested key lock: {line}")
        self.assertTrue(w.exists(), "gc removed a dead target under a nested lock")
        self.assertTrue(target.exists(), "gc removed the root target under a lock")
        self.assertTrue(
            shell_target.exists(), "gc removed the shell target under a lock"
        )
        self.assertTrue(lock.is_dir(), "gc removed a live nested key lock")
        self.assertFalse(
            (cache / "t" / f".lock.{k_root}").exists(),
            "gc left its own acquired root lock behind",
        )

        shutil.rmtree(lock)
        removed = self.invoke("gc", cache=cache)
        self.assert_ok(removed, "gc after the nested key lock is removed")
        self.assertIn(
            f"[gc] removed dead worktree target {w}", removed.stdout
        )
        self.assertIn(
            f"[gc] removed dead worktree target {w / 'shell'}", removed.stdout
        )
        self.assertFalse(w.exists(), "dead parent target kept after lock release")
        self.assertFalse(lock.exists(), "gc left a lock after removing dead targets")

    @unittest.skipUnless(sys.platform == "darwin", "seeding is macOS-only")
    def test_51_keyed_at_sub_second_precision_and_legacy_integer(self) -> None:
        with self.subTest(case="sub-second-boundary"):
            cache = self.scratch / "keyed-at-cache"
            first = self.invoke("shell-env", cwd=self.root, cache=cache)
            self.assert_ok(first, "shell-env stamping meta")
            key = self.key(cache=cache)
            target = Path(self.target_dir(cache=cache))
            meta = target.parent / "meta"
            stamp_line = next(
                line
                for line in meta.read_text().splitlines()
                if line.startswith("keyed_at=")
            )
            keyed_at_str = stamp_line.split("=", 1)[1]
            self.assertIn(
                ".", keyed_at_str, f"keyed_at lacks sub-second precision: {stamp_line}"
            )
            keyed_at = float(keyed_at_str)
            self.assertGreater(keyed_at, 0)

            build = target / "debug" / "build"
            build.mkdir(parents=True)
            (build / "artifact").write_text("x\n")
            for path in (target / "debug", build):
                os.utime(path, (keyed_at - 0.2, keyed_at - 0.2))
            untrusted = self.invoke("promote", cwd=self.root, cache=cache)
            self.assert_ok(untrusted, "promote with output before keyed_at")
            self.assertNotIn("[cache] promoting", untrusted.stderr)
            self.assertFalse(
                (cache / "t" / key).exists(),
                "promoted output modified before keyed_at",
            )

            for path in (target / "debug", build):
                os.utime(path, (keyed_at + 0.2, keyed_at + 0.2))
            trusted = self.invoke("promote", cwd=self.root, cache=cache)
            self.assert_ok(trusted, "promote with output after keyed_at")
            self.assertIn(
                f"[cache] promoting {target} for key {key} (root)", trusted.stderr
            )
            self.assertIn(
                f"[cache] template promoted for key {key} (root)", trusted.stderr
            )
            self.assertTrue(
                (cache / "t" / key).is_dir(), "template missing after trusted build"
            )

        with self.subTest(case="cached-candidate-fractional-keyed-at"):
            cache = self.scratch / "keyed-at-candidate-cache"
            self.assert_ok(self.invoke("ensure-root", cache=cache), "ensure-root")
            key = self.key(cache=cache)
            w = cache / "w" / "abcdefabcdef"
            ctarget = w / "target"
            build = ctarget / "debug" / "build"
            build.mkdir(parents=True)
            (build / "artifact").write_text("x\n")
            now = time.time()
            for path in (ctarget / "debug", build):
                os.utime(path, (now, now))
            (w / "meta").write_text(
                f"worktree={self.root}\nworkspace=root\ntarget={ctarget}\n"
                f"created=1\nkey={key}\nkeyed_at={now - 100.25:.6f}\n"
            )
            b = self.clone_tree("keyed-at-b")
            promoted = self.invoke("shell-env", cwd=b, cache=cache)
            self.assert_ok(promoted, "shell-env promoting a fractional-keyed target")
            self.assertIn(
                f"[cache] promoting {ctarget} for key {key} (root)",
                promoted.stderr,
            )
            self.assertTrue(
                (cache / "t" / key).is_dir(),
                "fractional keyed_at candidate was not promoted",
            )

        with self.subTest(case="legacy-integer-keyed-at"):
            cache = self.scratch / "keyed-at-legacy-cache"
            key = self.key(cache=cache)
            target = Path(self.target_dir(cache=cache))
            build = target / "debug" / "build"
            build.mkdir(parents=True)
            (build / "artifact").write_text("x\n")
            stamp = int(time.time()) - 100
            other = time.time()
            for path in (target, target / "debug", build):
                os.utime(path, (other, other))
            meta = target.parent / "meta"
            meta.write_text(
                f"worktree={self.root}\nworkspace=root\ntarget={target}\n"
                f"created=1\nkey={key}\nkeyed_at={stamp}\n"
            )
            promoted = self.invoke("promote", cwd=self.root, cache=cache)
            self.assert_ok(promoted, "promote with legacy integer keyed_at")
            self.assertIn(
                f"[cache] promoting {target} for key {key} (root)", promoted.stderr
            )
            self.assertTrue(
                (cache / "t" / key).is_dir(),
                "legacy integer keyed_at was not parsed",
            )

    @unittest.skipUnless(sys.platform == "darwin", "seeding is macOS-only")
    def test_52_cache_root_trailing_slashes_normalized(self) -> None:
        for index, suffix in enumerate(("/", "//")):
            with self.subTest(suffix=suffix):
                cache = self.scratch / f"trailing-cache-{index}"
                override = str(cache) + suffix
                env = self.make_env(extra={"FORGE_CHECK_CACHE": override})
                root = self.invoke("root", env=env)
                self.assert_ok(root, "root with trailing slashes")
                self.assertEqual(
                    root.stdout.strip(),
                    str(cache),
                    "root printed the unnormalized override",
                )
                target_dir_out = self.invoke("target-dir", env=env)
                self.assert_ok(target_dir_out, "target-dir with trailing slashes")
                a_target_str = target_dir_out.stdout.strip()
                self.assertNotIn("//", a_target_str)
                build = self.shell_run(
                    self.root,
                    cache,
                    "cargo",
                    "build",
                    extra={"FORGE_CHECK_CACHE": override},
                )
                self.assert_ok(build, "cold build with trailing slash cache root")
                a_target = Path(a_target_str)
                meta = a_target.parent / "meta"
                self.assertTrue(meta.is_file(), "meta missing after cold shell-env")
                meta_target = next(
                    line.split("=", 1)[1]
                    for line in meta.read_text().splitlines()
                    if line.startswith("target=")
                )
                self.assertEqual(
                    meta_target, a_target_str, "meta target is not normalized"
                )
                key = self.key(env=env)
                b = self.clone_tree(f"trailing-b-{index}")
                b_env = self.make_env(extra={"FORGE_CHECK_CACHE": override})
                promoted = self.invoke("shell-env", cwd=b, env=b_env)
                self.assert_ok(
                    promoted, "shell-env B with trailing slash cache root"
                )
                self.assertIn(
                    f"[cache] promoting {a_target} for key {key} (root)",
                    promoted.stderr,
                )
                self.assertIn(
                    f"[cache] template promoted for key {key} (root)",
                    promoted.stderr,
                )
                tmpl = cache / "t" / key
                self.assertTrue(
                    tmpl.is_dir(), "template missing under trailing slash root"
                )
                b_dir = self.invoke("target-dir", cwd=b, env=b_env)
                self.assert_ok(b_dir, "target-dir for B with trailing slashes")
                b_target = Path(b_dir.stdout.strip())
                self.assertNotIn("//", str(b_target))
                marker = b_target / ".forge-seed-key"
                self.assertTrue(marker.is_file(), "B not seeded from template")
                key_field, tmpl_field = marker.read_text().strip().split("|", 1)
                self.assertEqual(key_field, key)
                self.assertNotIn("//", tmpl_field)
                self.assertEqual(tmpl_field, str(tmpl))
                b_meta_text = (b_target.parent / "meta").read_text()
                self.assertIn(f"target={b_target}", b_meta_text)
                self.assertNotIn("//", b_meta_text)

    @unittest.skipUnless(sys.platform == "darwin", "seeding is macOS-only")
    def test_53_gc_stages_removals_and_seed_lock_warnings(self) -> None:
        with self.subTest(case="gc-releases-key-lock-before-delete"):
            cache = self.scratch / "gc-stage-cache"
            self.assert_ok(self.invoke("ensure-root", cache=cache), "ensure-root")
            key = self.key("root", cache=cache)
            tmpl = cache / "t" / key
            tmpl.mkdir(parents=True)
            (tmpl / "payload.txt").write_text("template\n")
            (tmpl / ".forge-template-src").write_text(
                "/tmp/old-template-target\n"
            )
            w = cache / "w" / "111111111111"
            target = w / "target"
            (target / "debug" / "build").mkdir(parents=True)
            (target / "debug" / "build" / "artifact").write_text("x\n")
            dead = self.scratch / "gc-stage-dead"
            dead.mkdir()
            (w / "meta").write_text(
                f"worktree={dead}\nworkspace=root\ntarget={target}\n"
                f"created=1\nkey={key}\nkeyed_at=1\n"
            )
            shutil.rmtree(dead)
            other_key = "ffffffffffffffff"
            other_lock = cache / "t" / f".lock.{other_key}"
            other_lock.mkdir(parents=True)
            (other_lock / "pid").write_text(
                f"{os.getpid()}\n{self.ps_start_token(os.getpid())}\n"
            )

            removed = self.invoke("gc", cache=cache)
            self.assert_ok(removed, "gc removing a dead target of the current key")
            self.assertIn(f"[gc] removed dead worktree target {w}", removed.stdout)
            self.assertFalse(w.exists(), "dead target not removed")
            self.assertFalse(
                (cache / "t" / f".lock.{key}").exists(),
                "gc left its key lock behind after removing the dead target",
            )
            self.assertTrue(
                other_lock.is_dir(), "gc removed a lock held under another key"
            )
            leftovers = [
                p.name
                for p in (cache / "t").iterdir()
                if p.name.startswith(".tmp.gc.")
            ]
            self.assertEqual(leftovers, [], f"gc left staging entries: {leftovers}")
            self.assertTrue(tmpl.is_dir(), "current-key template was removed")

            b = self.clone_tree("gc-stage-b")
            b_target = Path(self.target_dir(cwd=b, cache=cache))
            seeded = self.invoke("shell-env", cwd=b, cache=cache)
            self.assert_ok(seeded, "shell-env seeding after gc")
            self.assertTrue(
                (b_target / ".forge-seed-key").is_file(),
                "seed after gc did not complete",
            )
            self.assertFalse(
                (cache / "t" / f".lock.{key}").exists(),
                "seed left its template lock behind",
            )

        with self.subTest(case="seed-directory-lock-warning"):
            cache = self.scratch / "seed-lock-warn-cache"
            self.assert_ok(self.invoke("ensure-root", cache=cache), "ensure-root")
            key = self.key(cache=cache)
            tmpl = cache / "t" / key
            tmpl.mkdir(parents=True)
            (tmpl / "payload.txt").write_text("template\n")
            (tmpl / ".forge-template-src").write_text(
                "/tmp/old-template-target\n"
            )
            b = self.clone_tree("seed-dir-lock-b")
            b_target = Path(self.target_dir(cwd=b, cache=cache))
            b_target.parent.mkdir(parents=True)
            blocker = b_target.parent / ".lock"
            blocker.write_text("not a directory\n")
            result = self.invoke("seed", cwd=b, cache=cache)
            self.assert_ok(result, "seed with a file at the parent lock path")
            self.assertIn(
                f"[cache] seed skipped for {b_target} (key {key}): "
                "directory lock busy",
                result.stderr,
            )
            self.assertFalse(b_target.exists(), "seed proceeded under a busy lock")
            self.assertTrue(blocker.is_file(), "seed replaced the lock file")
            blocker.unlink()

        with self.subTest(case="seed-template-lock-warning"):
            cache = self.scratch / "seed-tlock-warn-cache"
            self.assert_ok(self.invoke("ensure-root", cache=cache), "ensure-root")
            key = self.key(cache=cache)
            tmpl = cache / "t" / key
            tmpl.mkdir(parents=True)
            (tmpl / "payload.txt").write_text("template\n")
            (tmpl / ".forge-template-src").write_text(
                "/tmp/old-template-target\n"
            )
            tlock = cache / "t" / f".lock.{key}"
            tlock.write_text("not a directory\n")
            c = self.clone_tree("seed-tlock-warn-c")
            c_target = Path(self.target_dir(cwd=c, cache=cache))
            result = self.invoke("seed", cwd=c, cache=cache)
            self.assert_ok(result, "seed with a file at the template lock path")
            self.assertIn(
                f"[cache] seed skipped for {c_target} (key {key}): "
                "template lock busy",
                result.stderr,
            )
            self.assertFalse(c_target.exists(), "seed proceeded under a busy tlock")
            self.assertFalse(
                (c_target.parent / ".lock").exists(),
                "seed left its directory lock behind after the tlock failure",
            )
            tlock.unlink()
            retried = self.invoke("seed", cwd=c, cache=cache)
            self.assert_ok(retried, "seed after removing the template lock file")
            self.assertTrue(
                (c_target / ".forge-seed-key").is_file(),
                "seed did not complete after the template lock cleared",
            )

    @unittest.skipUnless(sys.platform == "darwin", "seeding is macOS-only")
    @unittest.skipIf(os.geteuid() == 0, "unreadable files are readable as root")
    def test_54_promotion_stops_after_two_copy_failures(self) -> None:
        cache = self.scratch / "copy-cap-cache"
        build = self.shell_run(self.root, cache, "cargo", "build")
        self.assert_ok(build, "live cached build")
        key = self.key(cache=cache)
        live_target = Path(self.target_dir(cache=cache))
        blockers: list[Path] = []
        for name in ("cap-dead-1", "cap-dead-2"):
            dead = self.clone_tree(name)
            dead_build = self.shell_run(dead, cache, "cargo", "build")
            self.assert_ok(dead_build, f"dead cached build {name}")
            dead_target = Path(self.target_dir(cwd=dead, cache=cache))
            blocker = dead_target / "debug" / "unreadable"
            blocker.write_text("secret\n")
            os.chmod(blocker, 0)
            blockers.append(blocker)
            shutil.rmtree(dead)
        tmpl = cache / "t" / key
        if tmpl.exists():
            shutil.rmtree(tmpl)
        probe = self.clone_tree("copy-cap-probe")
        try:
            promoted = self.invoke("shell-env", cwd=probe, cache=cache)
            self.assert_ok(promoted, "shell-env with two broken candidates")
            copy_lines = [
                line
                for line in promoted.stderr.splitlines()
                if "[cache] promote skipped: copy failed for" in line
            ]
            self.assertEqual(
                len(copy_lines), 2, f"copy failure lines: {promoted.stderr}"
            )
            self.assertIn(
                f"[cache] promote failed for key {key}: "
                "2 copy failures in a row; stopping",
                promoted.stderr,
            )
            self.assertNotIn(
                f"[cache] promoting {live_target}", promoted.stderr
            )
            self.assertFalse(
                tmpl.exists(),
                "promoted a live candidate after two copy failures",
            )
            entries = sorted(p.name for p in (cache / "t").iterdir())
            self.assertEqual(
                entries, [], f"copy failure cap left cache/t entries: {entries}"
            )
        finally:
            for blocker in blockers:
                os.chmod(blocker, 0o644)

    @unittest.skipUnless(sys.platform == "darwin", "seeding is macOS-only")
    def test_55_promote_reports_busy_and_outputless_before_promoting(self) -> None:
        with self.subTest(case="busy-cargo-lock"):
            cache = self.scratch / "busy-skip-cache"
            build = self.shell_run(self.root, cache, "cargo", "build")
            self.assert_ok(build, "cold build")
            key = self.key(cache=cache)
            target = Path(self.target_dir(cache=cache))
            tmpl = cache / "t" / key
            lock_path = target / "debug" / ".cargo-lock"
            self.assertTrue(
                lock_path.is_file(), f"cargo build left no lock file {lock_path}"
            )
            fd = os.open(lock_path, os.O_RDONLY)
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                skipped = self.invoke("shell-env", cwd=self.root, cache=cache)
                self.assert_ok(skipped, "shell-env with a held cargo lock")
                self.assertIn(
                    f"[cache] promote skipped: {target} is busy or locked "
                    f"(key {key})",
                    skipped.stderr,
                )
                self.assertNotIn("[cache] promoting", skipped.stderr)
                self.assertFalse(tmpl.exists(), "promoted a busy target")
                fcntl.flock(fd, fcntl.LOCK_UN)
            finally:
                os.close(fd)
            promoted = self.invoke("shell-env", cwd=self.root, cache=cache)
            self.assert_ok(promoted, "shell-env after the lock is released")
            self.assertIn(
                f"[cache] promoting {target} for key {key} (root)",
                promoted.stderr,
            )
            self.assertIn(
                f"[cache] template promoted for key {key} (root)", promoted.stderr
            )
            self.assertTrue(
                tmpl.is_dir(), "template missing after the lock was released"
            )

        with self.subTest(case="trusted-target-without-build-dir"):
            cache = self.scratch / "outputless-skip-cache"
            self.assert_ok(self.invoke("ensure-root", cache=cache), "ensure-root")
            key = self.key(cache=cache)
            target = Path(self.target_dir(cache=cache))
            (target / "debug" / "deps").mkdir(parents=True)
            (target / "debug" / "deps" / "note.txt").write_text("x\n")
            now = time.time()
            for path in (target / "debug", target / "debug" / "deps"):
                os.utime(path, (now, now))
            (target.parent / "meta").write_text(
                f"worktree={self.root}\nworkspace=root\ntarget={target}\n"
                f"created=1\nkey={key}\nkeyed_at={now - 100.0:.6f}\n"
            )
            result = self.invoke("promote", cwd=self.root, cache=cache)
            self.assert_ok(result, "promote a trusted target without a build dir")
            self.assertIn(
                f"[cache] promote skipped: no build output in {target} "
                f"(key {key})",
                result.stderr,
            )
            self.assertNotIn("[cache] promoting", result.stderr)
            self.assertFalse(
                (cache / "t" / key).exists(),
                "promoted a target with no build output directory",
            )

    @unittest.skipUnless(sys.platform == "darwin", "seeding is macOS-only")
    def test_56_key_change_clears_marker_and_repairs_malformed_keyed_at(self) -> None:
        with self.subTest(case="key-round-trip-marker-cleared"):
            cache = self.scratch / "round-trip-cache"
            self.assert_ok(self.invoke("ensure-root", cache=cache), "ensure-root")
            key1 = self.key(cache=cache)
            tmpl = cache / "t" / key1
            tmpl.mkdir(parents=True)
            (tmpl / "payload.txt").write_text("template\n")
            (tmpl / ".forge-template-src").write_text(
                "/tmp/old-template-target\n"
            )
            b = self.clone_tree("round-trip-b")
            b_target = Path(self.target_dir(cwd=b, cache=cache))
            manifest = b / "crates" / "a" / "Cargo.toml"
            original = manifest.read_text()
            seeded = self.invoke("shell-env", cwd=b, cache=cache)
            self.assert_ok(seeded, "shell-env seeding B under key1")
            marker = b_target / ".forge-seed-key"
            self.assertTrue(marker.is_file(), "B was not seeded")
            self.assertIn(f"{key1}|", marker.read_text())
            shutil.rmtree(tmpl)

            manifest.write_text(original + "\n# key2 change\n")
            key2 = self.key(cwd=b, cache=cache)
            self.assertNotEqual(key1, key2)
            changed = self.invoke("shell-env", cwd=b, cache=cache)
            self.assert_ok(changed, "shell-env after the key changed")
            self.assertFalse(marker.exists(), "key change left the old seed marker")
            self.assertFalse((cache / "t" / key2).exists())

            build2 = self.shell_run(b, cache, "cargo", "build")
            self.assert_ok(build2, "build under key2")
            manifest.write_text(original)
            self.assertEqual(self.key(cwd=b, cache=cache), key1)
            back = self.invoke("shell-env", cwd=b, cache=cache)
            self.assert_ok(back, "shell-env back under key1")
            self.assertNotIn("[cache] promoting", back.stderr)
            self.assertFalse(
                (cache / "t" / key1).exists(),
                "promoted stale key2 outputs as key1",
            )
            self.assertFalse(marker.exists(), "marker reappeared after key round trip")

            (b / "crates" / "a" / "src" / "lib.rs").write_text(
                crate_a_lib(11, "a_is_11")
            )
            build1 = self.shell_run(b, cache, "cargo", "build")
            self.assert_ok(build1, "rebuild under key1")
            promoted = self.invoke("shell-env", cwd=b, cache=cache)
            self.assert_ok(promoted, "shell-env promoting the key1 rebuild")
            self.assertIn(
                f"[cache] promoting {b_target} for key {key1} (root)",
                promoted.stderr,
            )
            self.assertTrue(
                (cache / "t" / key1).is_dir(),
                "key1 template missing after the key1 rebuild",
            )

        with self.subTest(case="keyless-write-clears-marker"):
            cache = self.scratch / "keyless-marker-cache"
            self.assert_ok(self.invoke("ensure-root", cache=cache), "ensure-root")
            key1 = self.key(cache=cache)
            tmpl = cache / "t" / key1
            tmpl.mkdir(parents=True)
            (tmpl / "payload.txt").write_text("template\n")
            (tmpl / ".forge-template-src").write_text(
                "/tmp/old-template-target\n"
            )
            b = self.clone_tree("keyless-marker-b")
            b_target = Path(self.target_dir(cwd=b, cache=cache))
            seeded = self.invoke("shell-env", cwd=b, cache=cache)
            self.assert_ok(seeded, "shell-env seeding B under key1")
            marker = b_target / ".forge-seed-key"
            self.assertTrue(marker.is_file(), "B was not seeded")
            shutil.rmtree(tmpl)

            shim_dir = self.scratch / "keyless-rustc-fail"
            shim_dir.mkdir()
            shim = shim_dir / "rustc"
            shim.write_text("#!/usr/bin/env bash\nexit 1\n")
            shim.chmod(0o755)
            fail_env = self.make_env(cache=cache)
            fail_env["PATH"] = f"{shim_dir}:{fail_env.get('PATH', '')}"
            keyless = self.invoke("shell-env", cwd=b, cache=cache, env=fail_env)
            self.assert_ok(keyless, "keyless shell-env with a failing rustc")
            self.assertFalse(
                marker.exists(), "keyless shell-env left the old seed marker"
            )
            meta = b_target.parent / "meta"
            self.assertTrue(meta.is_file(), "meta missing after keyless shell-env")
            self.assertFalse(
                any(
                    line.startswith("key=")
                    for line in meta.read_text().splitlines()
                ),
                meta.read_text(),
            )

            build_env = self.make_env(
                cache=cache, extra={"CARGO_TARGET_DIR": str(b_target)}
            )
            build = subprocess.run(
                ["cargo", "build"],
                cwd=str(b),
                env=build_env,
                capture_output=True,
                text=True,
            )
            self.assert_ok(build, "build under the seeded target")
            self.age_tree(b_target, 120)

            reverted = self.invoke("shell-env", cwd=b, cache=cache)
            self.assert_ok(reverted, "shell-env reverting to the original key")
            self.assertNotIn("[cache] promoting", reverted.stderr)
            self.assertFalse(
                (cache / "t" / key1).exists(),
                "promoted stale outputs after key revert without a marker",
            )
            self.assertFalse(marker.exists(), "marker reappeared on key revert")

            (b / "crates" / "a" / "src" / "lib.rs").write_text(
                crate_a_lib(11, "a_is_11")
            )
            rebuild = self.shell_run(b, cache, "cargo", "build")
            self.assert_ok(rebuild, "rebuild under the original key")
            promoted = self.invoke("shell-env", cwd=b, cache=cache)
            self.assert_ok(promoted, "shell-env promoting the key1 rebuild")
            self.assertIn(
                f"[cache] promoting {b_target} for key {key1} (root)",
                promoted.stderr,
            )
            self.assertTrue(
                (cache / "t" / key1).is_dir(),
                "key1 template missing after the key1 rebuild",
            )

        for value in ("abc", "0"):
            with self.subTest(case=f"malformed-keyed-at-{value}"):
                cache = self.scratch / f"repair-keyed-at-{value}"
                self.assert_ok(self.invoke("ensure-root", cache=cache), "ensure-root")
                key = self.key(cache=cache)
                target = Path(self.target_dir(cache=cache))
                build = target / "debug" / "build"
                build.mkdir(parents=True)
                old = time.time() - 1000
                for path in (target, target / "debug", build):
                    os.utime(path, (old, old))
                meta = target.parent / "meta"
                meta.write_text(
                    f"worktree={self.root}\nworkspace=root\ntarget={target}\n"
                    f"created=1\nkey={key}\nkeyed_at={value}\n"
                )
                repaired = self.invoke("shell-env", cwd=self.root, cache=cache)
                self.assert_ok(repaired, "shell-env repairing malformed keyed_at")
                text = meta.read_text()
                stamp_line = next(
                    line
                    for line in text.splitlines()
                    if line.startswith("keyed_at=")
                )
                repaired_at = float(stamp_line.split("=", 1)[1])
                self.assertGreater(
                    repaired_at, 0, f"keyed_at not repaired: {stamp_line}"
                )
                self.assertNotIn(f"keyed_at={value}\n", text + "\n")
                now = time.time()
                for path in (target / "debug", build):
                    os.utime(path, (now, now))
                promoted = self.invoke("promote", cwd=self.root, cache=cache)
                self.assert_ok(promoted, "promote after keyed_at repair")
                self.assertIn(
                    f"[cache] promoting {target} for key {key} (root)",
                    promoted.stderr,
                )
                self.assertTrue(
                    (cache / "t" / key).is_dir(),
                    "template missing after keyed_at repair",
                )

    @unittest.skipUnless(sys.platform == "darwin", "seeding is macOS-only")
    def test_57_strip_reports_failures_and_cleans_readonly_staging(self) -> None:
        with self.subTest(case="clean-strip-readonly-profile"):
            target = self.scratch / "strip-readonly-target"
            debug = target / "debug"
            debug.mkdir(parents=True)
            (debug / "a").write_text("x\n")
            os.chmod(debug, 0o555)
            try:
                stripped = self.invoke(
                    "clean-strip", str(target), str(self.root)
                )
                self.assertNotEqual(
                    stripped.returncode,
                    0,
                    "clean-strip succeeded with an unwritable profile dir:\n"
                    f"{stripped.stdout}{stripped.stderr}",
                )
            finally:
                os.chmod(debug, 0o755)

        with self.subTest(case="promote-cleans-readonly-staging"):
            cache = self.scratch / "readonly-staging-cache"
            build = self.shell_run(self.root, cache, "cargo", "build")
            self.assert_ok(build, "cold build")
            key = self.key(cache=cache)
            target = Path(self.target_dir(cache=cache))
            debug = target / "debug"
            (debug / "a").write_text("uplifted\n")
            os.chmod(debug, 0o555)
            try:
                promoted = self.invoke("promote", cwd=self.root, cache=cache)
                self.assert_ok(promoted, "promote with a read-only profile dir")
                self.assertIn(
                    f"[cache] promote failed for {target} (key {key}): "
                    "strip failed",
                    promoted.stderr,
                )
                self.assertFalse(
                    (cache / "t" / key).exists(),
                    "template created despite strip failure",
                )
                entries = sorted(p.name for p in (cache / "t").iterdir())
                self.assertEqual(
                    entries,
                    [],
                    f"strip failure left cache/t entries: {entries}",
                )
            finally:
                os.chmod(debug, 0o755)

    def test_58_gc_sweeps_stale_seed_staging_in_worktree_dirs(self) -> None:
        cache = self.scratch / "gc-seed-stage-cache"
        self.assert_ok(self.invoke("ensure-root", cache=cache), "ensure-root")
        live_w = cache / "w" / "111111111111"
        live_target = live_w / "target"
        live_target.mkdir(parents=True)
        (live_target / "file").write_text("live\n")
        (live_w / "meta").write_text(
            f"worktree={self.root}\nworkspace=root\ntarget={live_target}\n"
            "created=1\n"
        )
        old = time.time() - 3 * 86400
        aged = live_w / ".seed.12345"
        aged.mkdir()
        (aged / "partial").write_text("x\n")
        os.utime(aged, (old, old))
        fresh = live_w / ".seed.54321"
        fresh.mkdir()
        (fresh / "partial").write_text("x\n")
        shell_w = live_w / "shell"
        shell_target = shell_w / "target"
        shell_target.mkdir(parents=True)
        (shell_w / "meta").write_text(
            f"worktree={self.root}\nworkspace=shell\ntarget={shell_target}\n"
            "created=1\n"
        )
        aged_shell = shell_w / ".seed.22222"
        aged_shell.mkdir()
        (aged_shell / "partial").write_text("x\n")
        os.utime(aged_shell, (old, old))
        link_target = self.scratch / "gc-seed-link-target"
        link_target.mkdir()
        symlink_stage = live_w / ".seed.symlink"
        symlink_stage.symlink_to(link_target)
        os.utime(symlink_stage, (old, old), follow_symlinks=False)

        dry = self.invoke("gc", "--dry-run", cache=cache)
        self.assert_ok(dry, "gc --dry-run with stale seed staging")
        self.assertIn(
            f"[gc] would remove stale staging dir {aged}", dry.stdout
        )
        self.assertIn(
            f"[gc] would remove stale staging dir {aged_shell}", dry.stdout
        )
        self.assertNotIn(f"[gc] would remove stale staging dir {fresh}", dry.stdout)
        self.assertNotIn(
            f"[gc] would remove stale staging dir {symlink_stage}", dry.stdout
        )
        self.assertTrue(aged.exists(), "--dry-run removed stale seed staging")

        real = self.invoke("gc", cache=cache)
        self.assert_ok(real, "gc with stale seed staging")
        self.assertIn(f"[gc] removed stale staging dir {aged}", real.stdout)
        self.assertIn(f"[gc] removed stale staging dir {aged_shell}", real.stdout)
        self.assertFalse(aged.exists(), "gc kept aged seed staging dir")
        self.assertFalse(aged_shell.exists(), "gc kept aged shell seed staging dir")
        self.assertTrue(fresh.is_dir(), "gc removed fresh seed staging dir")
        self.assertTrue(
            symlink_stage.is_symlink(), "gc removed a symlinked seed staging entry"
        )
        self.assertTrue(link_target.is_dir(), "gc removed the symlink target")
        self.assertTrue(live_target.is_dir(), "gc removed a live worktree target")
        self.assertTrue((live_w / "meta").is_file(), "gc removed live meta")
        self.assertTrue(shell_target.is_dir(), "gc removed a live shell target")
        self.assertTrue((shell_w / "meta").is_file(), "gc removed live shell meta")

    @unittest.skipUnless(sys.platform == "darwin", "seeding is macOS-only")
    def test_59_promote_direct_trust_rejections(self) -> None:
        stamp = int(time.time()) - 100

        def cold_build(cache: Path) -> tuple[str, Path, Path]:
            build = self.shell_run(self.root, cache, "cargo", "build")
            self.assert_ok(build, "cold build for direct promote trust")
            key = self.key(cache=cache)
            target = Path(self.target_dir(cache=cache))
            meta = target.parent / "meta"
            self.assertTrue(meta.is_file(), "source meta missing")
            return key, target, meta

        def assert_rejected(cache: Path, key: str, context: str) -> None:
            result = self.invoke("promote", cwd=self.root, cache=cache)
            self.assert_ok(result, context)
            self.assertNotIn("[cache] promoting", result.stderr)
            self.assertFalse(
                (cache / "t" / key).exists(), f"promoted despite {context}"
            )

        with self.subTest(case="different-key"):
            cache = self.scratch / "direct-trust-different-key"
            key, target, meta = cold_build(cache)
            other_key = (
                "0000000000000000"
                if key != "0000000000000000"
                else "1111111111111111"
            )
            text = re.sub(
                r"^key=.*$", f"key={other_key}", meta.read_text(), flags=re.MULTILINE
            )
            text = re.sub(
                r"^keyed_at=.*$", f"keyed_at={stamp}", text, flags=re.MULTILINE
            )
            meta.write_text(text)
            self.set_tree_mtime(target, time.time() - 10)
            assert_rejected(cache, key, "a different meta key")

        with self.subTest(case="duplicate-key"):
            cache = self.scratch / "direct-trust-duplicate-key"
            key, _target, meta = cold_build(cache)
            meta.write_text(meta.read_text().rstrip("\n") + f"\nkey={key}\n")
            assert_rejected(cache, key, "a duplicate meta key")

        with self.subTest(case="bad-keyed-at"):
            cache = self.scratch / "direct-trust-bad-keyed-at"
            key, _target, meta = cold_build(cache)
            meta.write_text(
                re.sub(
                    r"^keyed_at=.*$",
                    "keyed_at=abc",
                    meta.read_text(),
                    flags=re.MULTILINE,
                )
            )
            assert_rejected(cache, key, "a non-numeric keyed_at")

        with self.subTest(case="zero-keyed-at"):
            cache = self.scratch / "direct-trust-zero-keyed-at"
            key, _target, meta = cold_build(cache)
            meta.write_text(
                re.sub(
                    r"^keyed_at=.*$",
                    "keyed_at=0",
                    meta.read_text(),
                    flags=re.MULTILINE,
                )
            )
            assert_rejected(cache, key, "a zero keyed_at")

        with self.subTest(case="nan-keyed-at"):
            cache = self.scratch / "direct-trust-nan-keyed-at"
            key, _target, meta = cold_build(cache)
            meta.write_text(
                re.sub(
                    r"^keyed_at=.*$",
                    "keyed_at=nan",
                    meta.read_text(),
                    flags=re.MULTILINE,
                )
            )
            assert_rejected(cache, key, "a nan keyed_at")

    @unittest.skipUnless(sys.platform == "darwin", "seeding is macOS-only")
    def test_60_seed_without_key_preserves_meta_stamp(self) -> None:
        cache = self.scratch / "seed-key-reset-cache"
        build = self.shell_run(self.root, cache, "cargo", "build")
        self.assert_ok(build, "cold build through shell-env")
        key = self.key(cache=cache)
        target = Path(self.target_dir(cache=cache))
        meta = target.parent / "meta"
        self.assertTrue(meta.is_file(), "source meta missing")
        before = {
            line.split("=", 1)[0]: line.split("=", 1)[1]
            for line in meta.read_text().splitlines()
            if "=" in line
        }
        self.assertEqual(before.get("key"), key, meta.read_text())
        self.assertTrue(before.get("keyed_at"), meta.read_text())

        seeded = self.invoke("seed", cwd=self.root, cache=cache)
        self.assert_ok(seeded, "seed with no key argument")
        after = {
            line.split("=", 1)[0]: line.split("=", 1)[1]
            for line in meta.read_text().splitlines()
            if "=" in line
        }
        self.assertEqual(
            after.get("keyed_at"),
            before.get("keyed_at"),
            "seed without a key rewrote keyed_at",
        )
        self.assertEqual(after.get("key"), key, "seed without a key dropped the key")

        promoted = self.invoke("shell-env", cwd=self.root, cache=cache)
        self.assert_ok(promoted, "shell-env promoting the warm target")
        self.assertIn(
            f"[cache] promoting {target} for key {key} (root)", promoted.stderr
        )
        self.assertIn(
            f"[cache] template promoted for key {key} (root)", promoted.stderr
        )
        self.assertTrue(
            (cache / "t" / key).is_dir(), "template missing after promotion"
        )

    @unittest.skipUnless(sys.platform == "darwin", "remove-tree escalation is macOS-only")
    @unittest.skipIf(os.geteuid() == 0, "permissions are bypassed as root")
    def test_61_gc_and_promote_remove_readonly_trees(self) -> None:
        with self.subTest(case="gc-dead-target-readonly-subdir"):
            cache = self.scratch / "ro-dead-target-cache"
            self.assert_ok(self.invoke("ensure-root", cache=cache), "ensure-root")
            w = cache / "w" / "111111111111"
            target = w / "target"
            ro = target / "debug" / "readonly"
            ro.mkdir(parents=True)
            (ro / "file").write_text("x\n")
            dead = self.scratch / "ro-dead-target-worktree"
            dead.mkdir()
            (w / "meta").write_text(
                f"worktree={dead}\nworkspace=root\ntarget={target}\n"
                "created=1\nkey=aaaaaaaaaaaaaaaa\nkeyed_at=1\n"
            )
            shutil.rmtree(dead)
            os.chmod(ro, 0o555)
            try:
                removed = self.invoke("gc", cache=cache)
                self.assert_ok(removed, "gc with a 0555 dead target")
                self.assertIn(
                    f"[gc] removed dead worktree target {w}", removed.stdout
                )
                self.assertFalse(w.exists(), "read-only dead target kept")
                staged = [
                    p.name
                    for p in (cache / "t").iterdir()
                    if p.name.startswith(".tmp.gc.")
                ]
                self.assertEqual(staged, [], f"gc left staging leftovers: {staged}")
            finally:
                if ro.exists():
                    os.chmod(ro, 0o755)

        with self.subTest(case="gc-unreferenced-template-readonly-subdir"):
            cache = self.scratch / "ro-template-cache"
            self.assert_ok(self.invoke("ensure-root", cache=cache), "ensure-root")
            keys = (self.key("root", cache=cache), self.key("shell", cache=cache))
            dead_key = "bbbbbbbbbbbbbbbb"
            while dead_key in keys:
                dead_key = "c" + dead_key[1:]
            tmpl = cache / "t" / dead_key
            ro = tmpl / "readonly"
            ro.mkdir(parents=True)
            (ro / "file").write_text("x\n")
            os.chmod(ro, 0o555)
            try:
                removed = self.invoke("gc", cache=cache)
                self.assert_ok(removed, "gc with a 0555 unreferenced template")
                self.assertIn(
                    f"[gc] removed unreferenced template {tmpl}", removed.stdout
                )
                self.assertFalse(tmpl.exists(), "read-only unreferenced template kept")
                staged = [
                    p.name
                    for p in (cache / "t").iterdir()
                    if p.name.startswith(".tmp.gc.")
                ]
                self.assertEqual(staged, [], f"gc left staging leftovers: {staged}")
            finally:
                if ro.exists():
                    os.chmod(ro, 0o755)

        with self.subTest(case="gc-stale-staging-readonly-subdir"):
            cache = self.scratch / "ro-staging-cache"
            self.assert_ok(self.invoke("ensure-root", cache=cache), "ensure-root")
            d = cache / "t" / ".tmp.stale.999"
            ro = d / "readonly"
            ro.mkdir(parents=True)
            (ro / "file").write_text("x\n")
            os.chmod(ro, 0o555)
            old = time.time() - 3 * 86400
            os.utime(d, (old, old))
            try:
                removed = self.invoke("gc", cache=cache)
                self.assert_ok(removed, "gc with a 0555 stale staging dir")
                self.assertIn(f"[gc] removed stale staging dir {d}", removed.stdout)
                self.assertFalse(d.exists(), "read-only stale staging dir kept")
            finally:
                if ro.exists():
                    os.chmod(ro, 0o755)

        with self.subTest(case="gc-node-modules-readonly-subdir"):
            cache = self.scratch / "ro-nm-cache"
            self.assert_ok(self.invoke("ensure-root", cache=cache), "ensure-root")
            nm = cache / "nm"
            now = time.time()
            oldest = nm / "oldest tmpl"
            middle = nm / "middle tmpl"
            newest = nm / "newest tmpl"
            for d, name in (
                (oldest, "oldest"),
                (middle, "middle"),
                (newest, "newest"),
            ):
                d.mkdir(parents=True)
                (d / "pkg").write_text(name)
                os.utime(d, (now, now))
            ro = oldest / "readonly"
            ro.mkdir()
            (ro / "file").write_text("x\n")
            os.chmod(ro, 0o555)
            os.utime(oldest, (now - 300, now - 300))
            os.utime(middle, (now - 200, now - 200))
            os.utime(newest, (now - 100, now - 100))
            try:
                dry = self.invoke("gc", "--dry-run", cache=cache)
                self.assert_ok(dry, "gc --dry-run with a 0555 nm template")
                self.assertIn(
                    f"[gc] would remove unreferenced node_modules template {oldest}",
                    dry.stdout,
                )
                self.assertTrue(oldest.is_dir(), "--dry-run removed a nm template")

                real = self.invoke("gc", cache=cache)
                self.assert_ok(real, "gc with a 0555 nm template")
                self.assertIn(
                    f"[gc] removed unreferenced node_modules template {oldest}",
                    real.stdout,
                )
                self.assertNotIn(
                    "could not remove unreferenced node_modules template",
                    real.stderr,
                )
                self.assertFalse(oldest.exists(), "read-only nm template kept")
                self.assertTrue(middle.is_dir(), "nm middle template removed")
                self.assertTrue(newest.is_dir(), "nm newest template removed")
            finally:
                if ro.exists():
                    os.chmod(ro, 0o755)

        with self.subTest(case="promote-removes-readonly-stale-template"):
            cache = self.scratch / "ro-promote-cache"
            build = self.shell_run(self.root, cache, "cargo", "build")
            self.assert_ok(build, "cold build")
            key = self.key(cache=cache)
            tmpl = cache / "t" / key
            ro = tmpl / "readonly"
            ro.mkdir(parents=True)
            (ro / "file").write_text("stale\n")
            os.chmod(ro, 0o555)
            try:
                promoted = self.invoke("promote", cwd=self.root, cache=cache)
                self.assert_ok(promoted, "promote over a 0555 stale template")
                self.assertIn(
                    f"[cache] template promoted for key {key} (root)", promoted.stderr
                )
                self.assertTrue(tmpl.is_dir(), "template missing after promote")
                self.assertTrue(
                    (tmpl / ".forge-template-src").is_file(),
                    "promoted template lacks metadata",
                )
                self.assertFalse(
                    (tmpl / "readonly").exists(),
                    "stale template contents survived promote",
                )
            finally:
                if ro.exists():
                    os.chmod(ro, 0o755)

        with self.subTest(case="promote-keeps-undeletable-stale-template"):
            cache = self.scratch / "uchg-template-cache"
            self.assert_ok(self.invoke("ensure-root", cache=cache), "ensure-root")
            key = self.key(cache=cache)
            tmpl = cache / "t" / key
            (tmpl / "sub").mkdir(parents=True)
            locked = tmpl / "sub" / "immutable"
            locked.write_text("keep\n")
            subprocess.run(["chflags", "uchg", str(locked)], check=True)
            try:
                promoted = self.invoke("promote", cwd=self.root, cache=cache)
                self.assert_ok(promoted, "promote over an undeletable stale template")
                self.assertIn(
                    f"[cache] promote skipped for key {key}: "
                    "cannot remove stale template",
                    promoted.stderr,
                )
                self.assertNotIn("[cache] promoting", promoted.stderr)
                self.assertTrue(
                    tmpl.exists(), "undeletable template removed unexpectedly"
                )
                self.assertFalse(
                    (cache / "t" / f".lock.{key}").exists(),
                    "promote kept the template lock after stale removal failure",
                )
                staging = [
                    p.name
                    for p in (cache / "t").iterdir()
                    if p.name.startswith(".tmp.")
                ]
                self.assertEqual(
                    staging, [], f"stale-template failure left staging: {staging}"
                )
            finally:
                subprocess.run(["chflags", "nouchg", str(locked)], check=False)

    def test_62_gc_skips_template_sweep_when_keys_unavailable(self) -> None:
        cache = self.scratch / "gc-nokeys-cache"
        self.assert_ok(self.invoke("ensure-root", cache=cache), "ensure-root")
        k_root = self.key("root", cache=cache)
        k_shell = self.key("shell", cache=cache)
        dead_key = "bbbbbbbbbbbbbbbb"
        while dead_key in (k_root, k_shell):
            dead_key = "c" + dead_key[1:]
        for name in (k_root, k_shell, dead_key):
            d = cache / "t" / name
            d.mkdir(parents=True, exist_ok=True)
            (d / "payload").write_text("x" * 4096)

        shim_dir = self.scratch / "gc-nokeys-shim"
        shim_dir.mkdir()
        shim = shim_dir / "rustc"
        shim.write_text("#!/usr/bin/env bash\nexit 1\n")
        shim.chmod(0o755)
        fail_env = self.make_env(cache=cache)
        fail_env["PATH"] = f"{shim_dir}:{fail_env.get('PATH', '')}"
        warning = (
            "[cache] gc skipped unreferenced-template sweep: "
            "cannot compute current template keys"
        )

        dry = self.invoke("gc", "--dry-run", cache=cache, env=fail_env)
        self.assert_ok(dry, "gc --dry-run with unavailable keys")
        self.assertIn(warning, dry.stderr)
        self.assertNotIn("would remove unreferenced template", dry.stdout)
        for name in (k_root, k_shell, dead_key):
            self.assertTrue((cache / "t" / name).is_dir(), f"dry-run removed {name}")

        real = self.invoke("gc", cache=cache, env=fail_env)
        self.assert_ok(real, "gc with unavailable keys")
        self.assertIn(warning, real.stderr)
        self.assertNotIn("removed unreferenced template", real.stdout)
        for name in (k_root, k_shell, dead_key):
            self.assertTrue(
                (cache / "t" / name).is_dir(),
                f"gc removed {name} when current keys were unavailable",
            )

        cap_env = {**fail_env, "FORGE_CHECK_CACHE_MAX_GB": "0"}
        over = self.invoke("gc", cache=cache, env=cap_env)
        self.assertNotEqual(over.returncode, 0, "gc over cap did not fail")
        self.assertIn(warning, over.stderr)
        self.assertIn("FORGE_CHECK_CACHE_MAX_GB=0", over.stderr)
        self.assertNotIn("current-key template", over.stderr)

        normal = self.invoke("gc", cache=cache)
        self.assert_ok(normal, "gc with available keys")
        self.assertNotIn(warning, normal.stderr)
        self.assertIn(
            f"[gc] removed unreferenced template {cache / 't' / dead_key}",
            normal.stdout,
        )
        self.assertFalse(
            (cache / "t" / dead_key).exists(), "unreferenced template kept"
        )
        self.assertTrue((cache / "t" / k_root).is_dir(), "current root template removed")
        self.assertTrue(
            (cache / "t" / k_shell).is_dir(), "current shell template removed"
        )

    @unittest.skipUnless(sys.platform == "darwin", "seeding is macOS-only")
    def test_63_lock_reclaim_serialized_and_gc_sweeps_lock_leftovers(self) -> None:
        with self.subTest(case="concurrent-reclaim-single-promotion"):
            for round_index in range(3):
                cache = self.scratch / f"reclaim-race-cache-{round_index}"
                build = self.shell_run(self.root, cache, "cargo", "build")
                self.assert_ok(build, "cold build for concurrent reclaim")
                key = self.key(cache=cache)
                dead = subprocess.Popen(["true"])
                dead.wait()
                lock = cache / "t" / f".lock.{key}"
                lock.mkdir(parents=True)
                (lock / "pid").write_text(f"{dead.pid}\n")
                env = self.make_env(cache=cache)
                procs = [
                    subprocess.Popen(
                        [str(SCRIPT), "shell-env"],
                        cwd=str(self.root),
                        env=env,
                        stdout=subprocess.PIPE,
                        stderr=subprocess.PIPE,
                        text=True,
                    )
                    for _ in range(4)
                ]
                promoted_lines = []
                for proc in procs:
                    out, err = proc.communicate(timeout=120)
                    self.assertEqual(proc.returncode, 0, out + err)
                    promoted_lines.extend(
                        line
                        for line in err.splitlines()
                        if "[cache] template promoted" in line
                    )
                self.assertEqual(
                    len(promoted_lines),
                    1,
                    f"round {round_index} promote lines: {promoted_lines}",
                )
                tmpl = cache / "t" / key
                self.assertTrue(
                    tmpl.is_dir(), "template missing after concurrent reclaim"
                )
                self.assertTrue(
                    (tmpl / ".forge-template-src").is_file(),
                    "template lacks usable metadata",
                )
                nested = [
                    p for p in tmpl.rglob("*") if p.name.startswith(".tmp.")
                ]
                self.assertEqual(
                    nested, [], f"staging path nested in template: {nested}"
                )
                leftovers = [
                    p.name for p in (cache / "t").iterdir() if p.name != key
                ]
                self.assertEqual(
                    leftovers,
                    [],
                    f"round {round_index} left entries under t/: {leftovers}",
                )

        with self.subTest(case="gc-sweeps-aged-lock-reclaim-leftovers"):
            cache = self.scratch / "gc-lock-leftover-cache"
            self.assert_ok(self.invoke("ensure-root", cache=cache), "ensure-root")
            old = time.time() - 3 * 86400
            fresh = time.time()
            stale_old = cache / "t" / ".lock.aaaaaaaaaaaaaaaa.stale.123"
            reclaim_old = cache / "t" / ".lock.aaaaaaaaaaaaaaaa.reclaim"
            stale_fresh = cache / "t" / ".lock.bbbbbbbbbbbbbbbb.stale.456"
            reclaim_fresh = cache / "t" / ".lock.bbbbbbbbbbbbbbbb.reclaim"
            for d, stamp in (
                (stale_old, old),
                (reclaim_old, old),
                (stale_fresh, fresh),
                (reclaim_fresh, fresh),
            ):
                d.mkdir(parents=True)
                os.utime(d, (stamp, stamp))

            live_w = cache / "w" / "111111111111"
            live_target = live_w / "target"
            live_target.mkdir(parents=True)
            (live_target / "file").write_text("live\n")
            (live_w / "meta").write_text(
                f"worktree={self.root}\nworkspace=root\ntarget={live_target}\n"
                "created=1\n"
            )
            shell_w = live_w / "shell"
            shell_target = shell_w / "target"
            shell_target.mkdir(parents=True)
            (shell_w / "meta").write_text(
                f"worktree={self.root}\nworkspace=shell\ntarget={shell_target}\n"
                "created=1\n"
            )
            other_w = cache / "w" / "222222222222"
            other_target = other_w / "target"
            other_target.mkdir(parents=True)
            (other_target / "file").write_text("live\n")
            (other_w / "meta").write_text(
                f"worktree={self.root}\nworkspace=root\ntarget={other_target}\n"
                "created=1\n"
            )
            other_shell = other_w / "shell"
            other_shell_target = other_shell / "target"
            other_shell_target.mkdir(parents=True)
            (other_shell / "meta").write_text(
                f"worktree={self.root}\nworkspace=shell\ntarget={other_shell_target}\n"
                "created=1\n"
            )
            aged_seed = [
                live_w / ".lock.reclaim",
                live_w / ".lock.stale.789",
                live_w / ".lock.reclaim.stale.789",
                shell_w / ".lock.reclaim",
                shell_w / ".lock.stale.789",
                shell_w / ".lock.reclaim.stale.789",
            ]
            fresh_seed = [
                other_w / ".lock.reclaim",
                other_w / ".lock.stale.321",
                other_w / ".lock.reclaim.stale.321",
                other_shell / ".lock.reclaim",
                other_shell / ".lock.stale.321",
                other_shell / ".lock.reclaim.stale.321",
            ]
            for d, stamp in [(d, old) for d in aged_seed] + [
                (d, fresh) for d in fresh_seed
            ]:
                d.mkdir(parents=True)
                os.utime(d, (stamp, stamp))
            aged_stage = live_w / ".seed.4242"
            aged_stage.mkdir()
            os.utime(aged_stage, (old, old))
            link_target = self.scratch / "gc-lock-link-target"
            link_target.mkdir()
            symlink_lock = live_w / ".lock.stale.link"
            symlink_lock.symlink_to(link_target)
            os.utime(symlink_lock, (old, old), follow_symlinks=False)

            dry = self.invoke("gc", "--dry-run", cache=cache)
            self.assert_ok(dry, "gc --dry-run with lock reclaim leftovers")
            for aged in [stale_old, reclaim_old] + aged_seed:
                self.assertIn(
                    f"[gc] would remove stale lock leftover {aged}", dry.stdout
                )
                self.assertTrue(aged.is_dir(), "--dry-run removed a lock leftover")
            self.assertIn(
                f"[gc] would remove stale staging dir {aged_stage}", dry.stdout
            )
            for kept in [stale_fresh, reclaim_fresh] + fresh_seed + [symlink_lock]:
                self.assertNotIn(
                    f"[gc] would remove stale lock leftover {kept}", dry.stdout
                )
            self.assertTrue(
                symlink_lock.is_symlink(), "--dry-run removed a symlinked lock leftover"
            )
            self.assertTrue(live_target.is_dir(), "--dry-run removed a live target")
            self.assertTrue((live_w / "meta").is_file(), "--dry-run removed live meta")

            real = self.invoke("gc", cache=cache)
            self.assert_ok(real, "gc with lock reclaim leftovers")
            for aged in [stale_old, reclaim_old] + aged_seed:
                self.assertIn(f"[gc] removed stale lock leftover {aged}", real.stdout)
                self.assertFalse(aged.exists(), f"aged lock leftover kept: {aged}")
            self.assertIn(
                f"[gc] removed stale staging dir {aged_stage}", real.stdout
            )
            self.assertFalse(aged_stage.exists(), "aged staging dir kept")
            for kept in [stale_fresh, reclaim_fresh] + fresh_seed:
                self.assertTrue(kept.is_dir(), f"fresh lock leftover removed: {kept}")
            self.assertTrue(
                symlink_lock.is_symlink(), "gc removed a symlinked lock leftover"
            )
            self.assertTrue(link_target.is_dir(), "gc removed the symlink target")
            self.assertTrue(live_target.is_dir(), "gc removed a live target")
            self.assertTrue((live_w / "meta").is_file(), "gc removed live meta")
            self.assertTrue(other_target.is_dir(), "gc removed a live target")
            self.assertTrue((other_w / "meta").is_file(), "gc removed live meta")
            self.assertTrue(other_shell_target.is_dir(), "gc removed a live shell target")
            self.assertTrue(
                (other_shell / "meta").is_file(), "gc removed live shell meta"
            )

        with self.subTest(case="gc-sweeps-w-parent-containment"):
            cache = self.scratch / "gc-w-parent-cache"
            self.assert_ok(self.invoke("ensure-root", cache=cache), "ensure-root")
            old = time.time() - 3 * 86400
            outside_w = self.scratch / "gc-w-parent-outside-w"
            outside_shell = self.scratch / "gc-w-parent-outside-shell"
            outside_w.mkdir()
            outside_shell.mkdir()
            outside_entries = [
                outside_w / ".lock.reclaim",
                outside_w / ".lock.reclaim.stale.789",
                outside_w / ".seed.111",
                outside_shell / ".lock.reclaim",
                outside_shell / ".seed.222",
            ]
            for d in outside_entries:
                d.mkdir(parents=True)
                os.utime(d, (old, old))
            link_w = cache / "w" / "333333333333"
            link_w.symlink_to(outside_w)
            real_w = cache / "w" / "444444444444"
            real_w.mkdir(parents=True)
            link_shell = real_w / "shell"
            link_shell.symlink_to(outside_shell)

            dry = self.invoke("gc", "--dry-run", cache=cache)
            self.assert_ok(dry, "gc --dry-run with symlinked w parents")
            self.assertNotIn("stale lock leftover", dry.stdout)
            self.assertNotIn("stale staging dir", dry.stdout)
            for d in outside_entries:
                self.assertNotIn(str(d), dry.stdout)
                self.assertNotIn(str(d), dry.stderr)
                self.assertTrue(d.is_dir(), f"--dry-run removed outside entry: {d}")
            self.assertTrue(link_w.is_symlink(), "--dry-run removed symlinked w dir")
            self.assertTrue(link_shell.is_symlink(), "--dry-run removed shell symlink")

            real = self.invoke("gc", cache=cache)
            self.assert_ok(real, "gc with symlinked w parents")
            self.assertNotIn("stale lock leftover", real.stdout)
            self.assertNotIn("stale staging dir", real.stdout)
            for d in outside_entries:
                self.assertNotIn(str(d), real.stdout)
                self.assertNotIn(str(d), real.stderr)
                self.assertTrue(d.is_dir(), f"gc removed outside entry: {d}")
            self.assertTrue(link_w.is_symlink(), "gc removed symlinked w dir")
            self.assertTrue(link_shell.is_symlink(), "gc removed shell symlink")
            self.assertTrue(outside_w.is_dir(), "gc removed outside w directory")
            self.assertTrue(outside_shell.is_dir(), "gc removed outside shell directory")
            self.assertTrue(real_w.is_dir(), "gc removed real w directory")

        with self.subTest(case="gc-dead-target-parent-containment"):
            cache = self.scratch / "gc-dead-target-parent-cache"
            self.assert_ok(self.invoke("ensure-root", cache=cache), "ensure-root")
            dead = self.scratch / "gc-dead-target-parent-dead"
            outside_leaf = self.scratch / "gc-dead-target-parent-outside-leaf"
            outside_top = self.scratch / "gc-dead-target-parent-outside-top"
            outside_shell = self.scratch / "gc-dead-target-parent-outside-shell"
            leaf_shell = outside_leaf / "shell"
            leaf_target = leaf_shell / "target"
            (leaf_target / "debug" / "build").mkdir(parents=True)
            leaf_victim = leaf_target / "victim.txt"
            leaf_victim.write_text("outside\n")
            (leaf_shell / "meta").write_text(
                f"worktree={dead}\nworkspace=shell\ntarget={leaf_target}\n"
                "created=1\n"
            )
            leaf_link = cache / "w" / "555555555555"
            leaf_link.symlink_to(outside_leaf)

            top_target = outside_top / "target"
            (top_target / "debug" / "build").mkdir(parents=True)
            top_victim = top_target / "victim.txt"
            top_victim.write_text("outside\n")
            (outside_top / "meta").write_text(
                f"worktree={dead}\nworkspace=root\ntarget={top_target}\n"
                "created=1\n"
            )
            top_link = cache / "w" / "666666666666"
            top_link.symlink_to(outside_top)

            real_shell_parent = cache / "w" / "777777777777"
            real_shell_parent.mkdir(parents=True)
            outside_shell_leaf = outside_shell / "leaf"
            shell_target = outside_shell_leaf / "target"
            (shell_target / "debug" / "build").mkdir(parents=True)
            shell_victim = shell_target / "victim.txt"
            shell_victim.write_text("outside\n")
            (outside_shell_leaf / "meta").write_text(
                f"worktree={dead}\nworkspace=shell\ntarget={shell_target}\n"
                "created=1\n"
            )
            shell_link = real_shell_parent / "shell"
            shell_link.symlink_to(outside_shell_leaf)

            real_w = cache / "w" / "888888888888"
            real_target = real_w / "target"
            (real_target / "debug" / "build").mkdir(parents=True)
            (real_target / "debug" / "build" / "artifact").write_text("x\n")
            (real_w / "meta").write_text(
                f"worktree={dead}\nworkspace=root\ntarget={real_target}\n"
                "created=1\n"
            )
            outside_paths = (
                outside_leaf,
                outside_top,
                outside_shell,
            )
            links = (leaf_link, top_link, shell_link)
            victims = (leaf_victim, top_victim, shell_victim)

            dry = self.invoke("gc", "--dry-run", cache=cache)
            self.assert_ok(dry, "gc --dry-run with symlinked dead-target parents")
            dry_out = dry.stdout + dry.stderr
            for path in outside_paths:
                self.assertNotIn(
                    str(path), dry_out, f"--dry-run printed outside path {path}"
                )
            for link in links:
                self.assertNotIn(
                    str(link), dry_out, f"--dry-run printed symlink path {link}"
                )
            self.assertIn(
                f"[gc] would remove dead worktree target {real_w}", dry.stdout
            )
            for link in links:
                self.assertTrue(link.is_symlink(), f"--dry-run removed {link}")
            for victim in victims:
                self.assertTrue(victim.is_file(), f"--dry-run removed {victim}")
            self.assertTrue(real_w.exists(), "--dry-run removed real dead target")

            real = self.invoke("gc", cache=cache)
            self.assert_ok(real, "gc with symlinked dead-target parents")
            real_out = real.stdout + real.stderr
            for path in outside_paths:
                self.assertNotIn(
                    str(path), real_out, f"gc printed outside path {path}"
                )
            for link in links:
                self.assertNotIn(str(link), real_out, f"gc printed symlink path {link}")
            self.assertIn(f"[gc] removed dead worktree target {real_w}", real.stdout)
            self.assertFalse(real_w.exists(), "real dead target kept")
            for link in links:
                self.assertTrue(link.is_symlink(), f"gc removed {link}")
            for victim in victims:
                self.assertTrue(victim.is_file(), f"gc removed {victim}")
            self.assertTrue((leaf_shell / "meta").is_file(), "gc removed outside meta")
            self.assertTrue((outside_top / "meta").is_file(), "gc removed outside meta")
            self.assertTrue(
                (outside_shell_leaf / "meta").is_file(), "gc removed outside meta"
            )

    def test_64_gc_live_only_marker_scan(self) -> None:
        with self.subTest(case="dead-target-marker-ignored"):
            cache = self.scratch / "gc-live-marker-cache"
            self.assert_ok(self.invoke("ensure-root", cache=cache), "ensure-root")
            keys = (self.key("root", cache=cache), self.key("shell", cache=cache))
            dead_key = "bbbbbbbbbbbbbbbb"
            while dead_key in keys:
                dead_key = "c" + dead_key[1:]
            tmpl = cache / "t" / dead_key
            tmpl.mkdir(parents=True)
            (tmpl / "payload").write_text("x\n")
            w = cache / "w" / "111111111111"
            target = w / "target"
            (target / "debug" / "build").mkdir(parents=True)
            (target / "debug" / "build" / "artifact").write_text("x\n")
            (target / ".forge-seed-key").write_text(f"{dead_key}|{tmpl}\n")
            dead = self.scratch / "gc-live-marker-dead"
            dead.mkdir()
            (w / "meta").write_text(
                f"worktree={dead}\nworkspace=root\ntarget={target}\n"
                f"created=1\nkey={dead_key}\nkeyed_at={int(time.time()) - 100}\n"
            )
            shutil.rmtree(dead)

            dry = self.invoke("gc", "--dry-run", cache=cache)
            self.assert_ok(dry, "gc --dry-run with dead target marker")
            self.assertIn(
                f"[gc] would remove dead worktree target {w}", dry.stdout
            )
            self.assertIn(
                f"[gc] would remove unreferenced template {tmpl}", dry.stdout
            )
            self.assertTrue(w.exists(), "--dry-run removed the dead target")
            self.assertTrue(tmpl.is_dir(), "--dry-run removed the template")

            real = self.invoke("gc", cache=cache)
            self.assert_ok(real, "gc with dead target marker")
            self.assertIn(f"[gc] removed dead worktree target {w}", real.stdout)
            self.assertIn(
                f"[gc] removed unreferenced template {tmpl}", real.stdout
            )
            self.assertFalse(w.exists(), "dead target kept")
            self.assertFalse(tmpl.exists(), "unreferenced template kept")

        with self.subTest(case="dead-target-with-live-key-lock-keeps-template"):
            cache = self.scratch / "gc-live-marker-lock-cache"
            self.assert_ok(self.invoke("ensure-root", cache=cache), "ensure-root")
            keys = (self.key("root", cache=cache), self.key("shell", cache=cache))
            dead_key = "bbbbbbbbbbbbbbbb"
            while dead_key in keys:
                dead_key = "c" + dead_key[1:]
            tmpl = cache / "t" / dead_key
            tmpl.mkdir(parents=True)
            (tmpl / "payload").write_text("x\n")
            w = cache / "w" / "222222222222"
            target = w / "target"
            (target / "debug" / "build").mkdir(parents=True)
            (target / "debug" / "build" / "artifact").write_text("x\n")
            (target / ".forge-seed-key").write_text(f"{dead_key}|{tmpl}\n")
            dead = self.scratch / "gc-live-marker-lock-dead"
            dead.mkdir()
            (w / "meta").write_text(
                f"worktree={dead}\nworkspace=root\ntarget={target}\n"
                f"created=1\nkey={dead_key}\nkeyed_at={int(time.time()) - 100}\n"
            )
            shutil.rmtree(dead)
            lock = cache / "t" / f".lock.{dead_key}"
            lock.mkdir(parents=True)
            (lock / "pid").write_text(
                f"{os.getpid()}\n{self.ps_start_token(os.getpid())}\n"
            )
            kept = self.invoke("gc", cache=cache)
            self.assert_ok(kept, "gc with live-held key lock on dead target")
            self.assertIn(
                f"[gc] kept dead worktree target {w} (promotion running)",
                kept.stdout,
            )
            self.assertTrue(w.exists(), "dead target removed under live key lock")
            self.assertTrue(tmpl.is_dir(), "template removed under live key lock")

    @unittest.skipUnless(sys.platform == "darwin", "seeding is macOS-only")
    def test_65_skip_path_warnings(self) -> None:
        with self.subTest(case="seed-parent-mkdir-failure"):
            cache = self.scratch / "seed-parent-cache"
            self.assert_ok(self.invoke("ensure-root", cache=cache), "ensure-root")
            key = self.key(cache=cache)
            tmpl = cache / "t" / key
            tmpl.mkdir(parents=True)
            (tmpl / "payload.txt").write_text("template\n")
            (tmpl / ".forge-template-src").write_text(
                "/tmp/old-template-target\n"
            )
            target = Path(self.target_dir(cache=cache))
            parent = target.parent
            parent.mkdir(parents=True, exist_ok=True)
            shutil.rmtree(parent)
            parent.write_text("not a dir\n")
            result = self.invoke("seed", cwd=self.root, cache=cache)
            self.assert_ok(result, "seed with a blocked target parent")
            self.assertIn(
                f"[cache] seed failed for {target} (key {key}): "
                "cannot create target parent",
                result.stderr,
            )
            self.assertFalse(
                target.exists(), "seed created a target under a blocked parent"
            )

        with self.subTest(case="shell-env-outside-git-worktree"):
            cache = self.scratch / "outside-git-cache"
            self.assert_ok(self.invoke("ensure-root", cache=cache), "ensure-root")
            nongit = self.scratch / "not-a-repo"
            nongit.mkdir()
            result = self.invoke("shell-env", cwd=nongit, cache=cache)
            self.assert_ok(result, "shell-env outside a git worktree")
            self.assertEqual(
                result.stdout, "", "shell-env emitted exports outside git"
            )
            self.assertIn(
                "[cache] shell-env skipped: cannot resolve target dir "
                "for workspace root",
                result.stderr,
            )

        with self.subTest(case="gc-unreferenced-template-lock-lines"):
            cache = self.scratch / "gc-template-lock-cache"
            self.assert_ok(self.invoke("ensure-root", cache=cache), "ensure-root")
            keys = (self.key("root", cache=cache), self.key("shell", cache=cache))
            dead_key = "bbbbbbbbbbbbbbbb"
            while dead_key in keys:
                dead_key = "c" + dead_key[1:]
            tmpl = cache / "t" / dead_key
            tmpl.mkdir(parents=True)
            (tmpl / "payload").write_text("x\n")
            lock = cache / "t" / f".lock.{dead_key}"
            lock.mkdir(parents=True)
            (lock / "pid").write_text(
                f"{os.getpid()}\n{self.ps_start_token(os.getpid())}\n"
            )
            dry = self.invoke("gc", "--dry-run", cache=cache)
            self.assert_ok(dry, "gc --dry-run with live-held template lock")
            self.assertIn(
                f"[gc] would keep unreferenced template {tmpl} "
                "(promotion running)",
                dry.stdout,
            )
            self.assertNotIn(
                f"would remove unreferenced template {tmpl}", dry.stdout
            )
            self.assertTrue(tmpl.is_dir(), "--dry-run removed the template")
            self.assertTrue(lock.is_dir(), "--dry-run removed the held lock")

            real = self.invoke("gc", cache=cache)
            self.assert_ok(real, "gc with live-held template lock")
            self.assertIn(
                f"[gc] kept unreferenced template {tmpl} (promotion running)",
                real.stdout,
            )
            self.assertNotIn(f"removed unreferenced template {tmpl}", real.stdout)
            self.assertTrue(tmpl.is_dir(), "gc removed a template with a held lock")
            self.assertTrue(lock.is_dir(), "gc removed the held template lock")

    @unittest.skipUnless(sys.platform == "darwin", "seeding is macOS-only")
    def test_66_trailing_slash_cargo_target_dir(self) -> None:
        cache = self.scratch / "slash-target-cache"
        plain = self.target_dir("root", cache=cache)
        self.assertRegex(plain, r"/w/[0-9a-f]{12}/target$")
        with_slash = plain + "/"
        env = self.make_env(cache=cache, extra={"CARGO_TARGET_DIR": with_slash})
        shell = self.invoke("shell-env", cwd=self.root, env=env)
        self.assert_ok(shell, "shell-env with a trailing-slash target")
        target = Path(plain)
        meta = target.parent / "meta"
        self.assertTrue(meta.is_file(), "meta missing at the normalized path")
        text = meta.read_text()
        self.assertIn(f"target={target}\n", text)
        self.assertIn(f"key={self.key(cache=cache)}", text)
        self.assertIn("keyed_at=", text)
        lines = shell.stdout.splitlines()
        self.assertIn(
            f"export CARGO_TARGET_DIR={shlex.quote(plain)}", lines
        )
        self.assertNotIn(
            f"export CARGO_TARGET_DIR={shlex.quote(with_slash)}", lines
        )
        build = self.shell_run(
            self.root,
            cache,
            "cargo",
            "build",
            extra={"CARGO_TARGET_DIR": with_slash},
        )
        self.assert_ok(build, "cold build with trailing-slash target")
        key = self.key(cache=cache)
        promoted = self.invoke("promote", cwd=self.root, cache=cache, env=env)
        self.assert_ok(promoted, "promote with trailing-slash target")
        self.assertIn(
            f"[cache] template promoted for key {key} (root)", promoted.stderr
        )
        self.assertTrue(
            (cache / "t" / key).is_dir(),
            "template missing after trailing-slash target promotion",
        )

    @unittest.skipUnless(sys.platform == "darwin", "seeding is macOS-only")
    def test_67_signal_releases_directory_lock(self) -> None:
        cache = self.scratch / "signal-lock-cache"
        self.assert_ok(self.invoke("ensure-root", cache=cache), "ensure-root")
        key = self.key(cache=cache)
        tmpl = cache / "t" / key
        tmpl.mkdir(parents=True)
        (tmpl / "payload.txt").write_text("template\n")
        (tmpl / ".forge-template-src").write_text("/tmp/old-template-target\n")
        tlock = cache / "t" / f".lock.{key}"
        tlock.mkdir()
        (tlock / "pid").write_text(
            f"{os.getpid()}\n{self.ps_start_token(os.getpid())}\n"
        )
        b = self.clone_tree("signal-lock-b")
        b_target = Path(self.target_dir(cwd=b, cache=cache))
        parent_lock = b_target.parent / ".lock"
        proc = subprocess.Popen(
            [str(SCRIPT), "seed"],
            cwd=str(b),
            env=self.make_env(cache=cache),
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        try:
            self.wait_for_path(parent_lock / "pid")
            os.kill(proc.pid, signal.SIGTERM)
            out, err = proc.communicate(timeout=10)
            self.assertEqual(
                proc.returncode, 143, f"seed exit status: {out}\n{err}"
            )
            self.assertFalse(
                parent_lock.exists(), "SIGTERM left the directory lock behind"
            )
            self.assertTrue(tlock.is_dir(), "held template lock was removed")
            self.assertFalse(b_target.exists(), "SIGTERM left a target behind")
            staging = [
                p.name
                for p in b_target.parent.iterdir()
                if p.name.startswith(".seed.")
            ]
            self.assertEqual(staging, [], f"SIGTERM left seed staging: {staging}")
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.communicate(timeout=5)
            shutil.rmtree(tlock, ignore_errors=True)

    @unittest.skipUnless(sys.platform == "darwin", "seeding is macOS-only")
    def test_68_promote_record_failure_stops_candidates(self) -> None:
        cache = self.scratch / "record-fail-cache"
        dead = self.clone_tree("record-fail-dead")
        dead_build = self.shell_run(dead, cache, "cargo", "build")
        self.assert_ok(dead_build, "dead cached build")
        dead_target = Path(self.target_dir(cwd=dead, cache=cache))
        ref = dead_target / "debug" / "deps" / "ref.bin"
        ref.parent.mkdir(parents=True, exist_ok=True)
        ref.write_bytes(b"\0" + str(dead_target).encode() + b"\0")
        shutil.rmtree(dead)

        live = self.clone_tree("record-fail-live")
        live_build = self.shell_run(live, cache, "cargo", "build")
        self.assert_ok(live_build, "live cached build")
        live_target = Path(self.target_dir(cwd=live, cache=cache))

        key = self.key(cache=cache)
        probe = self.clone_tree("record-fail-probe")
        result = self.invoke("shell-env", cwd=probe, cache=cache)
        self.assert_ok(result, "shell-env with an unowned binary reference")
        self.assertIn(
            f"[cache] promote failed for {dead_target} (key {key}): record failed",
            result.stderr,
        )
        self.assertNotIn("template promoted", result.stderr)
        self.assertFalse(
            (cache / "t" / key).exists(),
            "template created despite record failure",
        )
        self.assertNotIn(f"[cache] promoting {live_target}", result.stderr)
        entries = sorted(p.name for p in (cache / "t").iterdir())
        self.assertEqual(
            entries, [], f"record failure left cache/t entries: {entries}"
        )

    @unittest.skipUnless(sys.platform == "darwin", "seeding is macOS-only")
    def test_69_symlinked_template_skips_promote_and_seed(self) -> None:
        cache = self.scratch / "symlink-template-cache"
        self.assert_ok(self.invoke("ensure-root", cache=cache), "ensure-root")
        key = self.key(cache=cache)
        outside = self.scratch / "symlink-template-outside"
        outside.mkdir()
        (outside / "payload.txt").write_text("outside\n")
        tmpl = cache / "t" / key
        tmpl.symlink_to(outside)

        promoted = self.invoke("promote", cwd=self.root, cache=cache)
        self.assert_ok(promoted, "promote with a symlinked template")
        self.assertIn(
            f"[cache] promote skipped for key {key}: template path is a symlink",
            promoted.stderr,
        )

        shell = self.invoke("shell-env", cwd=self.root, cache=cache)
        self.assert_ok(shell, "shell-env with a symlinked template")
        self.assertIn(
            f"[cache] promote skipped for key {key}: template path is a symlink",
            shell.stderr,
        )
        self.assertTrue(tmpl.is_symlink(), "template symlink was replaced")
        self.assertEqual(
            sorted(p.name for p in outside.iterdir()),
            ["payload.txt"],
            "shell-env modified the symlink target",
        )
        self.assertEqual((outside / "payload.txt").read_text(), "outside\n")
        target = Path(self.target_dir(cwd=self.root, cache=cache))
        self.assertFalse(
            (target / ".forge-seed-key").exists(),
            "seeded from a symlinked template",
        )

    @unittest.skipUnless(sys.platform == "darwin", "seeding is macOS-only")
    def test_70_seed_template_disappeared_after_lock(self) -> None:
        cache = self.scratch / "disappear-lock-cache"
        self.assert_ok(self.invoke("ensure-root", cache=cache), "ensure-root")
        key = self.key(cache=cache)
        tmpl = cache / "t" / key
        tmpl.mkdir(parents=True)
        (tmpl / "payload.txt").write_text("template\n")
        (tmpl / ".forge-template-src").write_text("/tmp/old-template-target\n")
        tlock = cache / "t" / f".lock.{key}"
        tlock.mkdir()
        (tlock / "pid").write_text(
            f"{os.getpid()}\n{self.ps_start_token(os.getpid())}\n"
        )
        b = self.clone_tree("disappear-lock-b")
        b_target = Path(self.target_dir(cwd=b, cache=cache))
        parent_lock = b_target.parent / ".lock"
        proc = subprocess.Popen(
            [str(SCRIPT), "seed"],
            cwd=str(b),
            env=self.make_env(cache=cache),
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        try:
            self.wait_for_path(parent_lock / "pid")
            shutil.rmtree(tmpl)
            shutil.rmtree(tlock)
            out, err = proc.communicate(timeout=10)
            self.assertEqual(
                proc.returncode, 0, f"seed exit status: {out}\n{err}"
            )
            self.assertIn(
                f"[cache] seed skipped for {b_target} (key {key}): "
                "template disappeared",
                err,
            )
            self.assertFalse(b_target.exists(), "seed installed a target")
            self.assertFalse(
                parent_lock.exists(), "seed left its directory lock behind"
            )
            self.assertFalse(tlock.exists(), "seed left its template lock behind")
            staging = [
                p.name
                for p in b_target.parent.iterdir()
                if p.name.startswith(".seed.")
            ]
            self.assertEqual(staging, [], f"seed left staging: {staging}")
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.communicate(timeout=5)
            shutil.rmtree(tlock, ignore_errors=True)

    @unittest.skipUnless(sys.platform == "darwin", "seeding is macOS-only")
    def test_71_reclaim_identity_and_stale_mutex(self) -> None:
        with self.subTest(case="empty-owner-concurrent-reclaim"):
            for round_index in range(3):
                cache = self.scratch / f"empty-owner-race-cache-{round_index}"
                build = self.shell_run(self.root, cache, "cargo", "build")
                self.assert_ok(build, "cold build for empty-owner reclaim race")
                key = self.key(cache=cache)
                tmpl = cache / "t" / key
                self.assertFalse(tmpl.exists(), "template exists before promotion")
                lock = cache / "t" / f".lock.{key}"
                lock.mkdir(parents=True)
                aged = time.time() - 10
                os.utime(lock, (aged, aged))
                clones = [
                    self.clone_tree(f"empty-owner-race-{round_index}-{i}")
                    for i in range(6)
                ]
                env = self.make_env(cache=cache)
                procs = [
                    subprocess.Popen(
                        [str(SCRIPT), "shell-env"],
                        cwd=str(clone),
                        env=env,
                        stdout=subprocess.PIPE,
                        stderr=subprocess.PIPE,
                        text=True,
                    )
                    for clone in clones
                ]
                promoted_lines = []
                for proc in procs:
                    out, err = proc.communicate(timeout=120)
                    self.assertEqual(proc.returncode, 0, out + err)
                    promoted_lines.extend(
                        line
                        for line in err.splitlines()
                        if "[cache] template promoted" in line
                    )
                self.assertEqual(
                    len(promoted_lines),
                    1,
                    f"round {round_index} promote lines: {promoted_lines}",
                )
                self.assertTrue(
                    tmpl.is_dir(), "template missing after concurrent reclaim"
                )
                self.assertTrue(
                    (tmpl / ".forge-template-src").is_file(),
                    "template lacks usable metadata",
                )
                nested = [
                    p for p in tmpl.rglob("*") if p.name.startswith(".tmp.")
                ]
                self.assertEqual(
                    nested, [], f"staging path nested in template: {nested}"
                )
                leftovers = [
                    p.name for p in (cache / "t").iterdir() if p.name != key
                ]
                self.assertEqual(
                    leftovers,
                    [],
                    f"round {round_index} left entries under t/: {leftovers}",
                )

        with self.subTest(case="aged-empty-observation-lock-rechecked"):
            for mode in ("replaced", "refreshed"):
                with self.subTest(mode=mode):
                    cache = self.scratch / f"fresh-empty-lock-{mode}-cache"
                    build = self.shell_run(self.root, cache, "cargo", "build")
                    self.assert_ok(build, "cold build for fresh empty lock race")
                    key = self.key(cache=cache)
                    tmpl = cache / "t" / key
                    lock = cache / "t" / f".lock.{key}"
                    lock.mkdir(parents=True)
                    aged = time.time() - 10
                    os.utime(lock, (aged, aged))
                    mutex = cache / "t" / f".lock.{key}.reclaim"
                    mutex.mkdir()
                    (mutex / "pid").write_text(
                        f"{os.getpid()}\n{self.ps_start_token(os.getpid())}\n"
                    )
                    proc = subprocess.Popen(
                        [str(SCRIPT), "shell-env"],
                        cwd=str(self.root),
                        env=self.make_env(cache=cache),
                        stdout=subprocess.PIPE,
                        stderr=subprocess.PIPE,
                        text=True,
                    )
                    try:
                        self.wait_for_child_sleep(proc.pid)
                        if mode == "replaced":
                            lock.rmdir()
                            lock.mkdir()
                        else:
                            now = time.time()
                            os.utime(lock, (now, now))
                        shutil.rmtree(mutex)
                        out, err = proc.communicate(timeout=30)
                        self.assertEqual(
                            proc.returncode, 0, f"shell-env exit: {out}\n{err}"
                        )
                        self.assertIn(
                            f"[cache] promote skipped for key {key}: "
                            "template lock busy",
                            err,
                        )
                        self.assertNotIn("template promoted", err)
                        self.assertNotIn("[cache] promoting", err)
                        self.assertFalse(
                            tmpl.exists(), f"promoted over a fresh lock ({mode})"
                        )
                        self.assertTrue(lock.is_dir(), f"fresh lock reclaimed ({mode})")
                    finally:
                        if proc.poll() is None:
                            proc.kill()
                            proc.communicate(timeout=5)
                        shutil.rmtree(mutex, ignore_errors=True)

        with self.subTest(case="stale-mutex-reclaimed-and-live-kept"):
            cache = self.scratch / "dead-mutex-cache"
            build = self.shell_run(self.root, cache, "cargo", "build")
            self.assert_ok(build, "cold build with dead-owner mutex")
            key = self.key(cache=cache)
            dead = subprocess.Popen(["true"])
            dead.wait()
            lock = cache / "t" / f".lock.{key}"
            lock.mkdir(parents=True)
            (lock / "pid").write_text(f"{dead.pid}\n")
            mutex = cache / "t" / f".lock.{key}.reclaim"
            mutex.mkdir()
            (mutex / "pid").write_text(f"{dead.pid}\n")
            promoted = self.invoke("promote", cwd=self.root, cache=cache)
            self.assert_ok(promoted, "promote with a dead-owner stale mutex")
            self.assertIn(
                f"[cache] template promoted for key {key} (root)", promoted.stderr
            )
            self.assertTrue((cache / "t" / key).is_dir(), "template missing")
            leftovers = [
                p.name for p in (cache / "t").iterdir() if p.name != key
            ]
            self.assertEqual(
                leftovers,
                [],
                f"dead-owner mutex reclaim left entries: {leftovers}",
            )

            cache = self.scratch / "aged-empty-mutex-cache"
            build = self.shell_run(self.root, cache, "cargo", "build")
            self.assert_ok(build, "cold build with aged empty mutex")
            key = self.key(cache=cache)
            aged = time.time() - 10
            lock = cache / "t" / f".lock.{key}"
            lock.mkdir(parents=True)
            os.utime(lock, (aged, aged))
            mutex = cache / "t" / f".lock.{key}.reclaim"
            mutex.mkdir()
            os.utime(mutex, (aged, aged))
            promoted = self.invoke("promote", cwd=self.root, cache=cache)
            self.assert_ok(promoted, "promote with an aged empty stale mutex")
            self.assertIn(
                f"[cache] template promoted for key {key} (root)", promoted.stderr
            )
            self.assertTrue((cache / "t" / key).is_dir(), "template missing")
            leftovers = [
                p.name for p in (cache / "t").iterdir() if p.name != key
            ]
            self.assertEqual(
                leftovers,
                [],
                f"aged empty mutex reclaim left entries: {leftovers}",
            )

            cache = self.scratch / "live-mutex-cache"
            build = self.shell_run(self.root, cache, "cargo", "build")
            self.assert_ok(build, "cold build with live mutex")
            key = self.key(cache=cache)
            dead = subprocess.Popen(["true"])
            dead.wait()
            lock = cache / "t" / f".lock.{key}"
            lock.mkdir(parents=True)
            (lock / "pid").write_text(f"{dead.pid}\n")
            mutex = cache / "t" / f".lock.{key}.reclaim"
            mutex.mkdir()
            owner = f"{os.getpid()}\n{self.ps_start_token(os.getpid())}\n"
            (mutex / "pid").write_text(owner)
            skipped = self.invoke("shell-env", cwd=self.root, cache=cache)
            self.assert_ok(skipped, "shell-env with a live template mutex")
            self.assertIn(
                f"[cache] promote skipped for key {key}: template lock busy",
                skipped.stderr,
            )
            self.assertNotIn("[cache] promoting", skipped.stderr)
            self.assertNotIn("template promoted", skipped.stderr)
            self.assertFalse(
                (cache / "t" / key).exists(), "promoted under a live mutex"
            )
            self.assertTrue(mutex.is_dir(), "live mutex reclaimed")
            self.assertEqual(
                (mutex / "pid").read_text(),
                owner,
                "live mutex owner changed",
            )
            stale = [
                p.name
                for p in (cache / "t").iterdir()
                if ".stale." in p.name or p.name.endswith(".reclaim")
            ]
            self.assertEqual(
                stale,
                [f".lock.{key}.reclaim"],
                f"stale mutex leftovers: {stale}",
            )

    def test_72_gc_unreferenced_template_malformed_lock(self) -> None:
        for kind in ("file", "symlink"):
            with self.subTest(kind=kind):
                cache = self.scratch / f"gc-template-badlock-{kind}"
                self.assert_ok(self.invoke("ensure-root", cache=cache), "ensure-root")
                keys = (
                    self.key("root", cache=cache),
                    self.key("shell", cache=cache),
                )
                dead_key = "bbbbbbbbbbbbbbbb"
                while dead_key in keys:
                    dead_key = "c" + dead_key[1:]
                tmpl = cache / "t" / dead_key
                tmpl.mkdir(parents=True)
                (tmpl / "payload").write_text("x\n")
                lock = cache / "t" / f".lock.{dead_key}"
                if kind == "file":
                    lock.write_text("not a directory\n")
                else:
                    outside = self.scratch / f"gc-template-badlock-target-{kind}"
                    outside.write_text("target\n")
                    lock.symlink_to(outside)

                dry = self.invoke("gc", "--dry-run", cache=cache)
                self.assert_ok(
                    dry, f"gc --dry-run with a {kind} template lock path"
                )
                self.assertIn(
                    f"[gc] would keep unreferenced template {tmpl} "
                    "(lock path is not a usable lock directory)",
                    dry.stdout,
                )
                self.assertNotIn(
                    f"[gc] would keep unreferenced template {tmpl} "
                    "(promotion running)",
                    dry.stdout,
                )
                self.assertNotIn(
                    f"would remove unreferenced template {tmpl}", dry.stdout
                )
                self.assertTrue(tmpl.is_dir(), f"--dry-run removed template ({kind})")
                if kind == "file":
                    self.assertTrue(lock.is_file(), "dry-run removed lock file")
                else:
                    self.assertTrue(lock.is_symlink(), "dry-run removed lock symlink")

                real = self.invoke("gc", cache=cache)
                self.assert_ok(real, f"gc with a {kind} template lock path")
                self.assertIn(
                    f"[gc] kept unreferenced template {tmpl} "
                    "(lock path is not a usable lock directory)",
                    real.stdout,
                )
                self.assertNotIn(
                    f"[gc] kept unreferenced template {tmpl} (promotion running)",
                    real.stdout,
                )
                self.assertNotIn(
                    f"removed unreferenced template {tmpl}", real.stdout
                )
                self.assertTrue(tmpl.is_dir(), f"gc removed template ({kind})")
                if kind == "file":
                    self.assertTrue(lock.is_file(), "gc removed lock file")
                else:
                    self.assertTrue(lock.is_symlink(), "gc removed lock symlink")

    @unittest.skipUnless(sys.platform == "darwin", "seeding is macOS-only")
    @unittest.skipIf(os.geteuid() == 0, "unreadable files are readable as root")
    def test_73_copy_failure_counter_resets_after_busy_skip(self) -> None:
        cache = self.scratch / "copy-reset-cache"
        build = self.shell_run(self.root, cache, "cargo", "build")
        self.assert_ok(build, "live cached build")
        key = self.key(cache=cache)
        live_target = Path(self.target_dir(cache=cache))
        blockers: list[Path] = []
        dead: dict[str, tuple[Path, Path]] = {}
        for name, created in (
            ("reset-copy-fail-1", 300),
            ("reset-busy", 200),
            ("reset-copy-fail-2", 100),
        ):
            tree = self.clone_tree(name)
            dead_build = self.shell_run(tree, cache, "cargo", "build")
            self.assert_ok(dead_build, f"dead cached build {name}")
            dead_target = Path(self.target_dir(cwd=tree, cache=cache))
            meta = dead_target.parent / "meta"
            self.assertTrue(meta.is_file(), f"dead candidate meta missing: {name}")
            meta.write_text(
                re.sub(
                    r"^created=.*$",
                    f"created={created}",
                    meta.read_text(),
                    flags=re.MULTILINE,
                )
            )
            dead[name] = (tree, dead_target)
        fail_1 = dead["reset-copy-fail-1"][1]
        busy = dead["reset-busy"][1]
        fail_2 = dead["reset-copy-fail-2"][1]
        for target in (fail_1, fail_2):
            blocker = target / "debug" / "unreadable"
            blocker.write_text("secret\n")
            os.chmod(blocker, 0)
            blockers.append(blocker)
        busy_lock = busy / "debug" / ".cargo-lock"
        self.assertTrue(
            busy_lock.is_file(), f"cargo build left no lock file {busy_lock}"
        )
        fd = os.open(busy_lock, os.O_RDONLY)
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            for _name, (tree, _target) in dead.items():
                shutil.rmtree(tree)
            tmpl = cache / "t" / key
            if tmpl.exists():
                shutil.rmtree(tmpl)
            self.assertFalse(tmpl.exists(), "template exists before promotion")
            probe = self.clone_tree("reset-probe")
            promoted = self.invoke("shell-env", cwd=probe, cache=cache)
            self.assert_ok(promoted, "shell-env falling through to the live target")
            err = promoted.stderr
            markers = [
                f"[cache] promote skipped: copy failed for {fail_1} (key {key})",
                f"[cache] promote skipped: {busy} is busy or locked (key {key})",
                f"[cache] promote skipped: copy failed for {fail_2} (key {key})",
                f"[cache] template promoted for key {key} (root)",
            ]
            positions = []
            for marker in markers:
                self.assertIn(marker, err)
                positions.append(err.index(marker))
            self.assertEqual(
                positions,
                sorted(positions),
                f"candidate order not copy-fail, busy, copy-fail, live:\n{err}",
            )
            self.assertNotIn("copy failures in a row; stopping", err)
            self.assertTrue(tmpl.is_dir(), "template missing after live promotion")
            self.assertEqual(
                (tmpl / ".forge-template-src").read_text().strip(),
                str(live_target),
                "template source is not the healthy live candidate",
            )
            entries = sorted(p.name for p in (cache / "t").iterdir())
            self.assertEqual(
                entries, [key], f"promotion left cache/t entries: {entries}"
            )
        finally:
            fcntl.flock(fd, fcntl.LOCK_UN)
            os.close(fd)
            for blocker in blockers:
                if blocker.exists():
                    os.chmod(blocker, 0o644)


if __name__ == "__main__":
    unittest.main()
