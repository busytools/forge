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
# settings bound a working http transfer and an ssh connect, but not an http
# connect or DNS stall, an ssh data stall, or a user's own ssh command with no
# timeouts of its own - so the fetch also runs under the wall-clock budget
# fetch_base gives its child (`DISPLAY_FETCH_BUDGET` in git_diff.rs) and is
# stopped at it.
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
            # A non-whitespace value is the user's own command; empty or
            # whitespace only is git's own "unset".
            *[![:space:]]*) ;;
            *) export GIT_SSH_COMMAND="$forge_ssh" ;;
        esac
    elif [ "$ssh_probe_status" -eq 1 ] && [ -z "$core_ssh" ]; then
        # Exit 1 with nothing on stdout: no such key.
        export GIT_SSH_COMMAND="$forge_ssh"
    fi
    # Any other probe result leaves the question open: forge never overwrites
    # a command it could not read.
fi

# TERM first, then KILL; --no-auto-gc, like fetch_base, so a killed child
# leaves no maintenance daemon behind.
fetch_bound=30
git -c http.lowSpeedLimit=1000 -c http.lowSpeedTime=20 fetch --quiet --no-auto-gc origin main &
fetch_pid=$!
fetch_deadline=$((SECONDS + fetch_bound))
fetch_stopped=0
while kill -0 "$fetch_pid" 2>/dev/null; do
    if [ "$SECONDS" -ge "$fetch_deadline" ]; then
        fetch_stopped=1
        kill -TERM "$fetch_pid" 2>/dev/null || true
        for _ in 1 2 3 4 5; do
            kill -0 "$fetch_pid" 2>/dev/null || break
            sleep 0.05
        done
        kill -KILL "$fetch_pid" 2>/dev/null || true
        break
    fi
    sleep 0.2
done
fetch_status=0
wait "$fetch_pid" 2>/dev/null || fetch_status=$?
if [ "$fetch_status" -ne 0 ]; then
    if [ "$fetch_stopped" -eq 1 ]; then
        echo "[ERROR] fetching origin/main did not finish within ${fetch_bound}s - check the network and retry" >&2
    else
        echo "[ERROR] fetching origin/main failed - git's line above says why; check the network, a credential, or the host key, then retry" >&2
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
