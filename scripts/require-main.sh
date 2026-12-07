#!/usr/bin/env bash
# Refuse to build an install from anything but main.
#
# `just release` publishes whatever the checkout holds, and `just install` /
# the three client recipes are the build steps it calls. A checkout behind
# origin/main therefore builds yesterday's code and every artefact says today's
# version, with nothing in the build output disagreeing. That happened on
# 2026-11-07: five merged fixes were "installed" from the release commit
# because the local main was five commits stale.
#
# So: fast-forward a clean main (the common case needs no ceremony), and refuse
# everything else - a dirty tree, another branch, or a main that cannot
# fast-forward. A commit carrying a tag is allowed, because `just release`
# builds the version commit after tagging it and before pushing it.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

if [ -n "$(git status --porcelain)" ]; then
    echo "[ERROR] working tree dirty - commit or stash before building an install" >&2
    exit 1
fi

branch=$(git rev-parse --abbrev-ref HEAD)
if [ "$branch" != "main" ]; then
    echo "[ERROR] on '$branch', not main - installs are built from main" >&2
    exit 1
fi

# The fetch is bounded the way forge's network git children are bounded
# (crates/forge-agent/src/env/git_command.rs and the `ssh_is_forges` rule in
# git_diff.rs): no prompt path, http aborts below a trickle, and forge's ssh
# flags apply only when the user named no ssh command of their own. Those
# settings bound a working http transfer, an ssh connect, and a silent ssh
# peer (the keepalives end one after about thirty seconds), but not an http
# connect or DNS stall, a peer that answers keepalives while sending nothing,
# or a user's own ssh command with no timeouts of its own - so the fetch also
# runs under a wall clock: a backstop well above an ordinary transfer, not
# the stall detector, and FORGE_FETCH_BOUND raises it when a link needs
# longer than the default.
export GIT_TERMINAL_PROMPT=0
unset GIT_ASKPASS SSH_ASKPASS

forge_ssh="ssh -o BatchMode=yes -o ConnectTimeout=15 -o ServerAliveInterval=10 -o ServerAliveCountMax=3"
if [ -n "${GIT_SSH_COMMAND+x}" ] || [ -n "${GIT_SSH+x}" ]; then
    : # the environment carries the user's own ssh command
else
    ssh_probe_status=0
    core_ssh=$(git config --get core.sshCommand) || ssh_probe_status=$?
    if [ "$ssh_probe_status" -eq 0 ]; then
        case "$core_ssh" in
            # A non-whitespace value is the user's own command. Empty or
            # whitespace only counts as no command, per ssh_is_forges; git
            # itself would try to run the empty value and fail, so installing
            # forge's command here is a repair, not a rewrite of anything
            # that could have worked.
            *[![:space:]]*) ;;
            *) export GIT_SSH_COMMAND="$forge_ssh" ;;
        esac
    elif [ "$ssh_probe_status" -eq 1 ] && [ -z "$core_ssh" ]; then
        # Exit 1 with nothing on stdout: no such key.
        export GIT_SSH_COMMAND="$forge_ssh"
    else
        # Any other probe result leaves the question open: forge never
        # overwrites a command it could not read, and says the bounds are off.
        echo "[WARN] core.sshCommand could not be read (git config exited $ssh_probe_status) - forge's ssh bounds are not applied" >&2
    fi
fi

# TERM first, then KILL; --no-auto-gc, like fetch_base, so a killed child
# leaves no maintenance daemon behind. The wall clock is a backstop, not the
# stall detector - the low-speed abort and the ssh keepalives are those - and
# FORGE_FETCH_BOUND raises it when a link needs longer than the default.
fetch_bound=${FORGE_FETCH_BOUND:-300}
case "$fetch_bound" in
    *[!0-9]*)
        echo "[ERROR] FORGE_FETCH_BOUND must be a whole number of seconds, got '$fetch_bound'" >&2
        exit 1
        ;;
esac
# Leading zeros are decimal here, not bash's octal: 010 would otherwise mean
# 8, and 08 or 09 would fail the arithmetic and leave the bound unenforced.
fetch_bound=$((10#$fetch_bound))
# The fetch stays in the guard's own process group, so a helper that reads
# the terminal (the user's own ssh command prompting for a passphrase or host
# key) runs in the foreground group and is not stopped with SIGTTIN. The
# bound is enforced by a detached background watchdog that kills the fetch's
# child tree: the pids are snapshotted children first while the tree is
# intact, then TERMed and KILLed, so no remote helper survives holding the
# caller's pipes. The watchdog's own streams are detached so it never holds
# them either.
fetch_pid=""
watchdog_pid=""
fetch_stop_marker=$(mktemp "${TMPDIR:-/tmp}/forge-fetch-stop.XXXXXX")
rm -f "$fetch_stop_marker"
fetch_tree_pids() {
    local parent=$1 child
    for child in $(pgrep -P "$parent" 2>/dev/null); do
        fetch_tree_pids "$child"
    done
    printf '%s\n' "$parent"
}
stop_fetch() {
    [ -n "$fetch_pid" ] || return 0
    local pids pid
    pids=$(fetch_tree_pids "$fetch_pid")
    for pid in $pids; do
        kill -TERM "$pid" 2>/dev/null || true
    done
    sleep 0.25
    for pid in $pids; do
        kill -KILL "$pid" 2>/dev/null || true
    done
}
stop_watchdog() {
    # Wait rather than kill: the watchdog's poll ends it once the fetch is
    # gone, and a killed background job is a notice on bash 3.2.
    [ -n "$watchdog_pid" ] || return 0
    wait "$watchdog_pid" 2>/dev/null || true
}
cleanup_fetch() {
    stop_fetch
    stop_watchdog
    rm -f "$fetch_stop_marker"
}
trap 'cleanup_fetch; exit 1' INT TERM HUP
trap cleanup_fetch EXIT
# The refspec is explicit, as fetch_base's is: a checkout whose own
# remote.origin.fetch does not map main would otherwise leave origin/main
# stale under a bare `fetch origin main` and the guard would pass the stale
# tree. --no-write-fetch-head keeps their FETCH_HEAD as it was.
git -c http.lowSpeedLimit=1000 -c http.lowSpeedTime=20 \
    fetch --quiet --no-auto-gc --no-write-fetch-head origin \
    +refs/heads/main:refs/remotes/origin/main &
fetch_pid=$!
(
    watchdog_deadline=$((SECONDS + fetch_bound))
    while kill -0 "$fetch_pid" 2>/dev/null; do
        if [ "$SECONDS" -ge "$watchdog_deadline" ]; then
            : >"$fetch_stop_marker"
            stop_fetch
            exit 0
        fi
        sleep 0.2
    done
) </dev/null >/dev/null 2>&1 &
watchdog_pid=$!
fetch_stopped=0
fetch_status=0
wait "$fetch_pid" 2>/dev/null || fetch_status=$?
if [ -e "$fetch_stop_marker" ]; then
    fetch_stopped=1
    # The watchdog is inside (or just past) its kill sequence; wait for it so
    # a helper that ignored TERM still gets its KILL.
    wait "$watchdog_pid" 2>/dev/null || true
fi
watchdog_pid=""
fetch_pid=""
trap - INT TERM HUP EXIT
rm -f "$fetch_stop_marker"
if [ "$fetch_status" -ne 0 ]; then
    if [ "$fetch_stopped" -eq 1 ]; then
        echo "[ERROR] fetching origin/main did not finish within ${fetch_bound}s - the transfer may still be healthy; run 'git fetch origin main' by hand, or raise FORGE_FETCH_BOUND, and retry" >&2
    else
        echo "[ERROR] fetching origin/main failed - git's line above says why; check the network, a credential, or the host key, then retry" >&2
    fi
    # A killed fetch can leave the ref lock behind, and the retry then fails
    # with git's "cannot lock ref" - which reads as more of the same trouble
    # unless the lock is named. Never removed here: another git may hold it.
    fetch_lock=$(git rev-parse --git-path refs/remotes/origin/main.lock)
    if [ -e "$fetch_lock" ]; then
        echo "[ERROR] $fetch_lock exists - remove it once no other git runs, then retry" >&2
    fi
    exit 1
fi

if [ "$(git rev-parse HEAD)" != "$(git rev-parse origin/main)" ]; then
    if tag=$(git describe --exact-match --tags HEAD 2>/dev/null); then
        echo "[OK] building from $(git rev-parse --short HEAD) ($tag), the commit this release tagged"
        exit 0
    fi
    if ! git merge --ff-only --quiet origin/main; then
        echo "[ERROR] local main cannot fast-forward to origin/main (HEAD $(git rev-parse --short HEAD), origin/main $(git rev-parse --short origin/main)) - resolve it before building an install" >&2
        exit 1
    fi
    echo "[OK] fast-forwarded main to $(git rev-parse --short HEAD)"
fi

echo "[OK] building from $(git rev-parse --short HEAD): $(git log -1 --pretty=%s)"
