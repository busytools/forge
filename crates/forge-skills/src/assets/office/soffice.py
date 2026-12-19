"""
Helper for running LibreOffice (soffice) in environments where AF_UNIX
sockets may be blocked (e.g., sandboxed VMs).  Detects the restriction
at runtime and applies an LD_PRELOAD shim if needed.

Usage:
    from office.soffice import run_soffice

    result = run_soffice(["--headless", "--convert-to", "pdf", "input.docx"])

Call soffice through run_soffice, not through subprocess with get_soffice_env():
the env dict carries the shim but names no user profile, and a non-root sandbox
cannot bootstrap the default one -- soffice aborts with "User installation could
not be completed" and converts nothing. get_soffice_env() stays public for the
callers that build their own argv (they must pass -env:UserInstallation too).
"""

from __future__ import annotations

import atexit
import contextlib
import os
import re
import shutil
import socket
import stat
import subprocess
import tempfile
import zipfile
from collections.abc import Iterable
from pathlib import Path


def get_soffice_env() -> dict:
    env = os.environ.copy()
    env["SAL_USE_VCLPLUGIN"] = "svp"

    if _needs_shim():
        shim = _ensure_shim()
        env["LD_PRELOAD"] = str(shim)

    return env


def run_soffice(args: Iterable[str], **kwargs) -> subprocess.CompletedProcess:
    args = list(args)
    with contextlib.ExitStack() as stack:
        if not any(str(a).startswith("-env:UserInstallation") for a in args):
            profile = stack.enter_context(
                tempfile.TemporaryDirectory(prefix="lo_profile_", ignore_cleanup_errors=True)
            )
            args = [f"-env:UserInstallation={Path(profile).as_uri()}"] + args
        if _draws_the_document(args):
            copies = Path(stack.enter_context(
                tempfile.TemporaryDirectory(prefix="lo_input_", ignore_cleanup_errors=True)
            ))
            args = [_without_outside_links(str(a), copies / str(i)) for i, a in enumerate(args)]
        kwargs.setdefault("timeout", 120)
        return subprocess.run(["soffice"] + args, env=get_soffice_env(), **kwargs)



_SHIM_DIR: Path | None = None

_DRAWN_FORMATS = frozenset(
    {"pdf", "png", "jpg", "jpeg", "gif", "bmp", "tif", "tiff", "webp", "svg", "eps", "emf", "wmf"}
)
_WEB_OR_MAIL = re.compile(r"^(?:https?|mailto):", re.I)
_RELS_NS = "http://schemas.openxmlformats.org/package/2006/relationships"
_NO_RELS = f'<Relationships xmlns="{_RELS_NS}"/>'.encode()
_MAX_RELS_BYTES = 32 * 1024 * 1024


def _draws_the_document(args: list) -> bool:
    for flag, value in zip(args, args[1:]):
        if str(flag) in ("--convert-to", "-convert-to"):
            return str(value).split(":")[0].lower() in _DRAWN_FORMATS
    return False


def _cut_outside_links(rels: bytes) -> bytes | None:
    from defusedxml import ElementTree

    try:
        root = ElementTree.fromstring(rels)
    except (ElementTree.ParseError, ValueError, LookupError):
        return _NO_RELS
    cut = False
    for entry in root.iter():
        if entry.get("TargetMode", "Internal") == "Internal":
            continue
        if _WEB_OR_MAIL.match(entry.get("Target", "")):
            continue
        entry.set("TargetMode", "External")
        entry.set("Target", "about:blank")
        cut = True
    if not cut:
        return None
    for element in root.iter():
        element.tag = element.tag.rsplit("}", 1)[-1]
    root.set("xmlns", _RELS_NS)
    return ElementTree.tostring(root)


def _without_outside_links(arg: str, folder: Path) -> str:

    if not os.path.isfile(arg) or not zipfile.is_zipfile(arg):
        return arg
    with open(arg, "rb") as file:
        if file.read(4) != b"PK\x03\x04":  
            return arg
    with zipfile.ZipFile(arg) as package:
        cut = {}
        for member in package.infolist():
            if member.filename.lower().endswith(".rels"):
                try:
                    data = package.read(member) if member.file_size <= _MAX_RELS_BYTES else None
                except Exception:  
                    data = None
                rels = _NO_RELS if data is None else _cut_outside_links(data)
                if rels is not None:
                    cut[member.filename] = rels
        if not cut:
            return arg
        folder.mkdir()
        copy = folder / Path(arg).name
        with zipfile.ZipFile(copy, "w") as out:
            for member in package.infolist():
                entry = zipfile.ZipInfo(member.filename, member.date_time)
                entry.compress_type = member.compress_type
                if member.filename in cut:
                    entry.compress_type = zipfile.ZIP_DEFLATED  
                    out.writestr(entry, cut[member.filename])
                else:
                    with package.open(member) as source, out.open(entry, "w", force_zip64=True) as target:
                        shutil.copyfileobj(source, target)
    return str(copy)


def _needs_shim() -> bool:
    try:
        s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        s.close()
        return False
    except OSError:
        return True


def _shim_dir() -> Path:
    global _SHIM_DIR
    if _SHIM_DIR is None:
        # Private per-process directory (mode 0o700) so no other local user
        # can plant a prebuilt shim or source file on a predictable path in
        # the shared temp directory.
        _SHIM_DIR = Path(tempfile.mkdtemp(prefix="lo-shim-"))
        atexit.register(shutil.rmtree, _SHIM_DIR, ignore_errors=True)
    return _SHIM_DIR


def _reusable_shim(shim: Path) -> bool:
    try:
        info = shim.lstat()
    except OSError:
        return False
    return stat.S_ISREG(info.st_mode) and info.st_uid == os.getuid()


def _ensure_shim() -> Path:
    folder = _shim_dir()
    shim = folder / "lo_socket_shim.so"
    if _reusable_shim(shim):
        return shim

    shim.unlink(missing_ok=True)
    src = folder / "lo_socket_shim.c"
    with open(src, "x", encoding="utf-8") as handle:
        handle.write(_SHIM_SOURCE)
    try:
        try:
            subprocess.run(
                ["gcc", "-shared", "-fPIC", "-o", str(shim), str(src), "-ldl"],
                check=True,
                capture_output=True,
                text=True,
                timeout=60,
            )
        except FileNotFoundError as e:
            raise RuntimeError(
                "gcc is required to build the LibreOffice AF_UNIX shim; "
                "install gcc or allow AF_UNIX sockets"
            ) from e
        except subprocess.TimeoutExpired as e:
            raise RuntimeError(
                f"gcc timed out building the LibreOffice AF_UNIX shim: {e}"
            ) from e
        except subprocess.CalledProcessError as e:
            detail = " ".join((e.stderr or "").split())
            if len(detail) > 200:
                detail = detail[:200] + "..."
            if detail:
                detail = f"gcc exited {e.returncode}: {detail}"
            else:
                detail = f"gcc exited {e.returncode}"
            raise RuntimeError(
                f"gcc failed to build the LibreOffice AF_UNIX shim: {detail}"
            ) from e
        except OSError as e:
            raise RuntimeError(
                f"Could not run gcc to build the LibreOffice AF_UNIX shim: {e}"
            ) from e
    except BaseException:
        shim.unlink(missing_ok=True)
        raise
    finally:
        src.unlink(missing_ok=True)
    return shim



_SHIM_SOURCE = r"""
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/socket.h>
#include <unistd.h>

static int (*real_socket)(int, int, int);
static int (*real_socketpair)(int, int, int, int[2]);
static int (*real_listen)(int, int);
static int (*real_accept)(int, struct sockaddr *, socklen_t *);
static int (*real_close)(int);
static int (*real_read)(int, void *, size_t);

/* Per-FD bookkeeping (FDs >= 1024 are passed through unshimmed).
 * Shared entries are accessed with __atomic_* because close() can run
 * on one thread while accept() or another close() touches the same fd. */
static int is_shimmed[1024];
static int is_listener[1024];
static int peer_of[1024];
static int wake_r[1024];            /* accept() blocks reading this */
static int wake_w[1024];            /* close()  writes to this      */

static int state_lock;

static void lock_state(void) {
    while (__atomic_test_and_set(&state_lock, __ATOMIC_ACQUIRE)) {
    }
}

static void unlock_state(void) {
    __atomic_clear(&state_lock, __ATOMIC_RELEASE);
}

__attribute__((constructor))
static void init(void) {
    real_socket     = dlsym(RTLD_NEXT, "socket");
    real_socketpair = dlsym(RTLD_NEXT, "socketpair");
    real_listen     = dlsym(RTLD_NEXT, "listen");
    real_accept     = dlsym(RTLD_NEXT, "accept");
    real_close      = dlsym(RTLD_NEXT, "close");
    real_read       = dlsym(RTLD_NEXT, "read");
    for (int i = 0; i < 1024; i++) {
        is_listener[i] = -1;
        peer_of[i]     = -1;
        wake_r[i]      = -1;
        wake_w[i]      = -1;
    }
}

/* ---- socket ---------------------------------------------------------- */
int socket(int domain, int type, int protocol) {
    if (domain == AF_UNIX) {
        int fd = real_socket(domain, type, protocol);
        if (fd >= 0) return fd;
        /* socket(AF_UNIX) blocked - fall back to socketpair(). */
        int sv[2];
        if (real_socketpair(domain, type, protocol, sv) == 0) {
            if (sv[0] >= 0 && sv[0] < 1024) {
                int wp[2];
                int has_wake_pipe = pipe(wp) == 0;
                lock_state();
                __atomic_store_n(&peer_of[sv[0]], sv[1], __ATOMIC_RELAXED);
                if (has_wake_pipe) {
                    __atomic_store_n(&wake_r[sv[0]], wp[0], __ATOMIC_RELAXED);
                    __atomic_store_n(&wake_w[sv[0]], wp[1], __ATOMIC_RELAXED);
                }
                __atomic_store_n(&is_shimmed[sv[0]], 1, __ATOMIC_RELEASE);
                unlock_state();
            }
            return sv[0];
        }
        errno = EPERM;
        return -1;
    }
    return real_socket(domain, type, protocol);
}

/* ---- listen ---------------------------------------------------------- */
int listen(int sockfd, int backlog) {
    if (sockfd >= 0 && sockfd < 1024) {
        lock_state();
        if (__atomic_load_n(&is_shimmed[sockfd], __ATOMIC_ACQUIRE)) {
            __atomic_store_n(&is_listener[sockfd], 1, __ATOMIC_RELEASE);
            unlock_state();
            return 0;
        }
        unlock_state();
    }
    return real_listen(sockfd, backlog);
}

/* ---- accept ---------------------------------------------------------- */
int accept(int sockfd, struct sockaddr *addr, socklen_t *addrlen) {
    if (sockfd >= 0 && sockfd < 1024) {
        lock_state();
        int shimmed = __atomic_load_n(&is_shimmed[sockfd], __ATOMIC_ACQUIRE);
        int r = -1;
        if (shimmed) {
            r = __atomic_exchange_n(&wake_r[sockfd], -1, __ATOMIC_ACQ_REL);
        }
        unlock_state();
        if (shimmed) {
            /* Block until close() writes to the wake pipe, taking ownership
             * of the read end atomically so close() cannot close it under us. */
            if (r >= 0) {
                char buf;
                while (real_read(r, &buf, 1) < 0 && errno == EINTR) {
                }
                real_close(r);
            }
            errno = ECONNABORTED;
            return -1;
        }
    }
    return real_accept(sockfd, addr, addrlen);
}

/* ---- close ----------------------------------------------------------- */
int close(int fd) {
    if (fd >= 0 && fd < 1024) {
        lock_state();
        int claimed =
            __atomic_exchange_n(&is_shimmed[fd], 0, __ATOMIC_ACQ_REL);
        int was_listener = -1;
        int ww = -1;
        int wr = -1;
        int peer = -1;
        if (claimed) {
            was_listener =
                __atomic_exchange_n(&is_listener[fd], -1, __ATOMIC_ACQ_REL);
            ww = __atomic_exchange_n(&wake_w[fd], -1, __ATOMIC_ACQ_REL);
            wr = __atomic_exchange_n(&wake_r[fd], -1, __ATOMIC_ACQ_REL);
            peer = __atomic_exchange_n(&peer_of[fd], -1, __ATOMIC_ACQ_REL);
        }
        unlock_state();
        if (claimed) {
            if (ww >= 0) {                      /* unblock accept() */
                char c = 0;
                write(ww, &c, 1);
                real_close(ww);
            }
            if (wr >= 0) real_close(wr);
            if (peer >= 0) real_close(peer);

            if (was_listener == 1)
                _exit(0);                        /* conversion done - exit */
        }
    }
    return real_close(fd);
}
"""



if __name__ == "__main__":
    import sys
    result = run_soffice(sys.argv[1:])
    sys.exit(result.returncode)
