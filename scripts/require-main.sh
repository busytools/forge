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
# runs under a wall clock. That clock is only a backstop, not the stall
# detector: it is generous enough that a healthy transfer finishes under it
# however slow the link is, and FORGE_FETCH_BOUND overrides it.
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
# leaves no maintenance daemon behind. The wall clock is the backstop only:
# the low-speed abort and the ssh keepalives are the stall bounds, so 300 s
# kills no healthy fetch and FORGE_FETCH_BOUND lets a very slow one raise it.
fetch_bound=${FORGE_FETCH_BOUND:-300}
case "$fetch_bound" in
    *[!0-9]*)
        echo "[ERROR] FORGE_FETCH_BOUND must be a whole number of seconds, got '$fetch_bound'" >&2
        exit 1
        ;;
esac
# The kill below goes to the fetch's whole process group, not git alone:
# git's remote helper (ssh, an http child) inherits the caller's pipes, so a
# helper left alive holds them open and a capturing caller waits past the
# bound. `set -m` gives the background job a process group of its own.
set -m
fetch_pid=""
# The guard itself may be signalled (a supervisor, Ctrl-C): take the fetch
# group down with it rather than leaving a child nothing bounds any more.
stop_fetch() {
    [ -n "$fetch_pid" ] || return 0
    kill -TERM -- "-$fetch_pid" 2>/dev/null || true
    kill -KILL -- "-$fetch_pid" 2>/dev/null || true
}
trap 'stop_fetch; exit 1' INT TERM HUP
trap stop_fetch EXIT
git -c http.lowSpeedLimit=1000 -c http.lowSpeedTime=20 fetch --quiet --no-auto-gc origin main &
fetch_pid=$!
fetch_deadline=$((SECONDS + fetch_bound))
fetch_stopped=0
while kill -0 "$fetch_pid" 2>/dev/null; do
    if [ "$SECONDS" -ge "$fetch_deadline" ]; then
        fetch_stopped=1
        kill -TERM -- "-$fetch_pid" 2>/dev/null || true
        for _ in 1 2 3 4 5; do
            kill -0 "$fetch_pid" 2>/dev/null || break
            sleep 0.05
        done
        kill -KILL -- "-$fetch_pid" 2>/dev/null || true
        break
    fi
    sleep 0.2
done
fetch_status=0
wait "$fetch_pid" 2>/dev/null || fetch_status=$?
set +m
fetch_pid=""
trap - INT TERM HUP EXIT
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
