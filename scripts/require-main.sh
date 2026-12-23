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
# (crates/forge-env/src/git_command.rs and the `ssh_is_forges` rule in
# git_diff.rs): no terminal prompt path (a configured core.askPass is still
# consulted), http aborts below a trickle, and forge's ssh flags apply only
# when the user named no ssh command of their own. Those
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
        echo "[ERROR] FORGE_FETCH_BOUND must be a whole number of seconds between 1 and 86400, got '${FORGE_FETCH_BOUND:-}'" >&2
        exit 1
        ;;
esac
# Leading zeros are decimal here, not bash's octal: 010 would otherwise mean
# 8, and 08 or 09 would fail the arithmetic and leave the bound unenforced.
fetch_bound=${fetch_bound#"${fetch_bound%%[!0]*}"}
# Bash arithmetic wraps a value too long for it (2^64 reads as 0, which would
# kill at once), so the range is checked on the digits - at most five, the
# most 86400 has - and on the value; an all-zero value is no bound at all.
case "$fetch_bound" in
    ""|??????*)
        echo "[ERROR] FORGE_FETCH_BOUND must be a whole number of seconds between 1 and 86400, got '${FORGE_FETCH_BOUND:-}'" >&2
        exit 1
        ;;
esac
fetch_bound=$((10#$fetch_bound))
if [ "$fetch_bound" -gt 86400 ]; then
    echo "[ERROR] FORGE_FETCH_BOUND must be a whole number of seconds between 1 and 86400, got '${FORGE_FETCH_BOUND:-}'" >&2
    exit 1
fi
# The take-down walks the fetch's children with pgrep, or with ps and awk
# where pgrep is absent; with none of them the walk would silently see
# nothing and kill the root alone, so say so up front.
if ! command -v pgrep >/dev/null 2>&1 &&
    { ! command -v ps >/dev/null 2>&1 || ! command -v awk >/dev/null 2>&1; }; then
    echo "[WARN] no pgrep and no ps+awk on PATH - the fetch take-down cannot walk its children" >&2
fi
# The fetch stays in the guard's own process group, so a helper that reads
# the terminal (the user's own ssh command prompting for a passphrase or host
# key) runs in the foreground group and is not stopped with SIGTTIN. The
# bound is enforced by a detached background watchdog that takes the fetch's
# child tree down: children are TERMed first and the walk repeats until no
# new child appears, the root is signalled last, and the walk runs again
# after it for anything still reachable; every pid seen while the root was
# alive is KILLed by pid afterwards, so a helper whose parent died is still
# ended. A helper that leaves the tree before a walk sees it - through a
# double fork, any reparenting such as an intermediate parent exiting, or a
# fork during the take-down that outlives its parent - is the known
# residual, as is a pid seen earlier and reaped and reused before the KILL
# pass - a window kill_subtree widens to the pid's whole subtree. The
# watchdog's own streams are detached so it never holds them either.
fetch_pid=""
watchdog_pid=""
if ! fetch_stop_marker=$(mktemp "${TMPDIR:-/tmp}/forge-fetch-stop.XXXXXX" 2>/dev/null); then
    fetch_stop_marker=$(mktemp "/tmp/forge-fetch-stop.XXXXXX" 2>/dev/null) || {
        echo "[ERROR] could not create the fetch stop marker under TMPDIR or /tmp" >&2
        exit 1
    }
fi
# The marker exists from here on and stays empty until the watchdog fires;
# creating it at fire time would let a vanishing TMPDIR end the watchdog
# silently with the bound unenforced. A TERM in the window before the full
# cleanup trap is installed would otherwise leave the empty file behind;
# SIGKILL still can, and nothing can run then.
trap 'rm -f "$fetch_stop_marker"' EXIT
child_pids() {
    # pgrep where it exists; ps otherwise, because a PATH without pgrep
    # would otherwise degrade the walk to the root alone and let the helper
    # survive holding the caller's pipes.
    if command -v pgrep >/dev/null 2>&1; then
        pgrep -P "$1" 2>/dev/null
        return 0
    fi
    ps -A -o pid= -o ppid= 2>/dev/null | awk -v parent="$1" '$2 == parent { print $1 }' 2>/dev/null
}
fetch_tree_children() {
    local parent=$1 child
    for child in $(child_pids "$parent"); do
        fetch_tree_children "$child"
        printf '%s\n' "$child"
    done
}
fetch_seen=""
take_down() {
    local signal=$1 pids pid last="" rounds=0
    while [ "$rounds" -lt 50 ]; do
        rounds=$((rounds + 1))
        pids=$(fetch_tree_children "$fetch_pid")
        [ -n "$pids" ] || return 0
        fetch_seen=$(printf '%s\n%s\n' "$fetch_seen" "$pids")
        # No change since the last pass means the survivors ignore this
        # signal; the next phase, or the KILL pass, is what ends them.
        [ "$pids" = "$last" ] && return 0
        last=$pids
        for pid in $pids; do
            kill -"$signal" "$pid" 2>/dev/null || true
        done
        sleep 0.04
    done
}
kill_subtree() {
    # KILL everything under one pid, children first, then the pid itself.
    # A pid seen while the root was alive can still fork (its own TERM
    # handling, for instance) after the last tree walk; walking under it
    # before it dies is what reaches that child.
    local root=$1 pids pid last="" rounds=0
    while [ "$rounds" -lt 50 ]; do
        rounds=$((rounds + 1))
        pids=$(fetch_tree_children "$root")
        [ -n "$pids" ] || break
        [ "$pids" = "$last" ] && break
        last=$pids
        for pid in $pids; do
            kill -KILL "$pid" 2>/dev/null || true
        done
        sleep 0.02
    done
    kill -KILL "$root" 2>/dev/null || true
}
stop_fetch() {
    [ -n "$fetch_pid" ] || return 0
    local pid
    fetch_seen=""
    # Children first, root last, and the walk repeats after the root's own
    # signal: a helper forked in the window between a walk and the root's
    # TERM would otherwise escape the tree it was forked into.
    take_down TERM
    kill -TERM "$fetch_pid" 2>/dev/null || true
    # A helper forked in response to the root's signal needs a moment to
    # exist and initialise before a walk can see and signal it.
    sleep 0.05
    take_down TERM
    sleep 0.25
    # Every pid seen while the root was alive is KILLed with anything still
    # under it: once the root dies, its children reparent and leave the tree
    # the walks are rooted at, but their pids are still known, and a child
    # one of them forks in its own TERM handling is under it until it dies.
    for pid in $fetch_seen; do
        kill_subtree "$pid"
    done
    kill_subtree "$fetch_pid"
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
            if ! printf x >"$fetch_stop_marker" 2>/dev/null; then
                stop_fetch
                exit 2
            fi
            stop_fetch
            exit 3
        fi
        sleep 0.2
    done
) </dev/null >/dev/null 2>&1 &
watchdog_pid=$!
fetch_stopped=0
fetch_status=0
wait "$fetch_pid" 2>/dev/null || fetch_status=$?
# The parent is done with this pid: the watchdog holds its own copy, and a
# signal in the wait below must not run stop_fetch on a reaped pid.
fetch_pid=""
# The watchdog's exit status is the fire signal: 3 fired and wrote the
# marker, 2 fired and could not (a marker whose directory vanished). It is
# read after the wait, so a marker written and then removed with its
# directory still reports the stop.
watchdog_status=0
wait "$watchdog_pid" 2>/dev/null || watchdog_status=$?
fetch_stopped=0
if [ "$watchdog_status" -eq 2 ] || [ "$watchdog_status" -eq 3 ]; then
    fetch_stopped=1
fi
[ -s "$fetch_stop_marker" ] && fetch_stopped=1
watchdog_pid=""
trap - INT TERM HUP EXIT
rm -f "$fetch_stop_marker"
if [ "$fetch_status" -ne 0 ]; then
    if [ "$fetch_stopped" -eq 1 ]; then
        echo "[ERROR] fetching origin/main did not finish within ${fetch_bound}s - the transfer may still be healthy; run 'git fetch origin main' by hand, or raise FORGE_FETCH_BOUND, and retry" >&2
    else
        if [ -n "${SSH_AUTH_SOCK:-}" ]; then
            echo "[ERROR] fetching origin/main failed - git's line above says why; check the network, a credential, the host key, or the agent socket (${SSH_AUTH_SOCK}), then retry" >&2
        else
            echo "[ERROR] fetching origin/main failed - git's line above says why; check the network, a credential, or the host key, then retry" >&2
        fi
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
