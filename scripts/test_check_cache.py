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

        alt_script = self.scratch / "check_cache_v4.sh"
        original = SCRIPT.read_text()
        alt_text = original.replace('SCHEME="v3"', 'SCHEME="v4"', 1)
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
        target1 = Path(self.target_dir(cache=cache1))
        (target1 / "debug" / "deps").mkdir(parents=True)
        (target1 / "debug" / "deps" / "note.txt").write_text("x\n")
        self.assert_ok(self.invoke("promote", cache=cache1), "promote without build dir")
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

        dry = self.invoke("gc", "--dry-run")
        self.assert_ok(dry, "gc --dry-run")
        self.assertIn(f"[gc] would remove dead worktree target {dead_w}", dry.stdout)
        self.assertIn(f"would remove unreferenced template {tdir / dead_key}", dry.stdout)
        self.assertIn("would remove stale staging dir", dry.stdout)
        self.assertTrue(dead_w.exists(), "--dry-run removed a dead target")
        self.assertTrue((tdir / dead_key).is_dir(), "--dry-run removed a template")
        self.assertTrue(stale.exists(), "--dry-run removed a staging dir")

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

        # shell-env emits nothing on a read-only root.
        ro_cache = self.scratch / "ro-cache"
        self.assert_ok(self.invoke("ensure-root", cache=ro_cache), "ensure-root ro")
        os.chmod(ro_cache, 0o500)
        try:
            ro = self.invoke("shell-env", cwd=b, cache=ro_cache)
            self.assert_ok(ro, "shell-env read-only root")
            self.assertEqual(
                ro.stdout, "", "shell-env emitted exports on a read-only root"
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
            self.assert_ok(
                self.invoke("seed", cwd=c, cache=cache), "seed with failing copy"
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
        self.assertEqual(marker(template(cache, shell_key)), "client-tauri-test")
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
        self.assertEqual(marker(template(cache, shell_key)), "client-tauri-test")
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
        build_dir = built_target / "debug" / "build" / "payload"
        build_dir.mkdir(parents=True)
        (build_dir / "out.txt").write_text("built\n")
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


if __name__ == "__main__":
    unittest.main()
