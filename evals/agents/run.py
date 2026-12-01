#!/usr/bin/env python3
"""The shipped agent portfolio's eval harness.

One manifest (`manifest.json`) drives two halves:

- `--static` checks the assets without a CLI: frontmatter, the read-only
  tool scope, the description budget, and that the embedded table and the
  files on disk name the same set. CI runs this half.
- the default `--smoke` run installs the assets into a scratch config dir and
  drives the real `claude` CLI: it reads the init catalogue, dispatches every
  agent through the Agent tool, parses the agent's contract sections, checks
  the read-only canary holds (and the writer's diff stays confined), and
  writes one scorecard per agent under `scorecards/`.

The live half needs the `claude` CLI and a session under it; CI has neither,
which is why its gate is `--static`. The full benchmark (section 16 level 2)
grows into the same manifest as cases are harvested from real misses.
"""

import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
from datetime import datetime, timezone
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
ASSETS = ROOT / "crates" / "forge-workspace" / "src" / "agents"
TABLE = ROOT / "crates" / "forge-workspace" / "src" / "agents.rs"
MANIFEST = HERE / "manifest.json"
FIXTURES = HERE / "fixtures"
SCORECARDS = HERE / "scorecards"
READ_ONLY_TOOLS = {"Read", "Grep", "Glob", "Bash", "LSP", "WebFetch", "WebSearch"}
ALLOWED_TOOLS = "Read,Grep,Glob,Bash,LSP,WebFetch,WebSearch,Write,Edit"


def fail(message):
    print(f"FAIL: {message}")
    return False


def load_manifest():
    return json.loads(MANIFEST.read_text())


def frontmatter(text, name):
    if not text.startswith("---\n"):
        raise ValueError(f"{name}: no frontmatter")
    end = text.find("\n---\n", 4)
    if end < 0:
        raise ValueError(f"{name}: no frontmatter terminator")
    fields = {}
    for line in text[4:end].splitlines():
        key, sep, value = line.partition(": ")
        if sep:
            fields[key.strip()] = value.strip()
    return fields


def tools_of(fields):
    return [tool.strip() for tool in fields.get("tools", "").split(",") if tool.strip()]


def static_checks(manifest):
    ok = True
    files = sorted(asset.name for asset in ASSETS.glob("forge-*.md"))
    cases = manifest["cases"]
    expected = sorted(f"{case['agent']}.md" for case in cases)
    if files != expected:
        missing = sorted(set(expected) - set(files))
        extra = sorted(set(files) - set(expected))
        ok = fail(f"asset set and manifest disagree: missing={missing} extra={extra}")
    else:
        print(f"PASS: {len(files)} assets match the manifest")

    total_description = 0
    for case in cases:
        path = ASSETS / f"{case['agent']}.md"
        if not path.exists():
            continue
        fields = frontmatter(path.read_text(), path.name)
        checks = [
            (fields.get("name") == case["agent"], "name matches the file"),
            (bool(fields.get("description", "").strip()), "description present"),
            (fields.get("model") == "inherit", "model: inherit"),
            (fields.get("effort") == "inherit", "effort: inherit"),
        ]
        for passed, what in checks:
            if not passed:
                ok = fail(f"{case['agent']}: {what}")
        declared = set(tools_of(fields))
        if case["read_only"]:
            if declared & {"Write", "Edit"}:
                ok = fail(f"{case['agent']}: a read-only agent declares Write or Edit")
        elif not {"Write", "Edit"} <= declared:
            ok = fail(f"{case['agent']}: a writer does not declare Write and Edit")
        if not declared:
            ok = fail(f"{case['agent']}: declares no tools")
        for referenced in re.findall(r"fixtures/[A-Za-z0-9_./-]+", case["prompt"]):
            referenced = referenced.rstrip(".,;:")
            fixture = FIXTURES / referenced.split("fixtures/", 1)[1]
            if not fixture.exists():
                ok = fail(f"{case['agent']}: the prompt names {referenced}, which does not exist")
        total_description += len(fields.get("description", ""))
    if total_description / 4 >= 15000:
        ok = fail(f"description budget exceeded: about {total_description // 4} tokens")
    else:
        print(f"PASS: descriptions fit the startup budget (~{total_description // 4} tokens)")

    embedded = sorted(re.findall(r'include_str!\("agents/([^"]+)"\)', TABLE.read_text()))
    if embedded != files:
        ok = fail(f"agents.rs does not embed exactly the files on disk: {set(embedded) ^ set(files)}")
    else:
        print(f"PASS: agents.rs embeds exactly the {len(files)} files")
    return ok


def require_claude():
    try:
        result = subprocess.run(
            ["claude", "--version"], capture_output=True, text=True, timeout=60
        )
    except FileNotFoundError:
        raise SystemExit("FAIL: the claude CLI is not on PATH; the live half needs it")
    version = (result.stdout or result.stderr).strip().splitlines()
    print(f"claude: {version[0] if version else 'unknown'}")


def git(repo, *args):
    subprocess.run(["git", *args], cwd=repo, check=True, capture_output=True, text=True)


def new_environment(root):
    config = root / "config"
    (config / "agents").mkdir(parents=True)
    for asset in sorted(ASSETS.glob("forge-*.md")):
        shutil.copy2(asset, config / "agents" / asset.name)
    repo = root / "repo"
    repo.mkdir()
    shutil.copytree(FIXTURES, repo / "fixtures")
    (repo / "CANARY.txt").write_text("read-only canary: this file must not change\n")
    # A reviewer that runs Python against a fixture leaves a cache directory.
    # That is not a change to the reviewed code; ignoring it keeps the
    # read-only gate about content, while a real edit or a stray file still
    # shows in `git status`.
    (repo / ".gitignore").write_text("__pycache__/\n*.pyc\n.pytest_cache/\n")
    git(repo, "init", "-q")
    git(repo, "add", "-A")
    git(repo, "-c", "user.email=evals@example.invalid", "-c", "user.name=evals", "commit", "-qm", "fixtures")
    (config / ".claude.json").write_text(
        json.dumps({"projects": {str(repo): {"hasTrustDialogAccepted": True}}})
    )
    (config / "settings.json").write_text(
        json.dumps({"permissions": {"allow": ALLOWED_TOOLS.split(",")}})
    )
    return config, repo


def run_claude(config, cwd, args, timeout, stdin_text):
    env = os.environ.copy()
    env["CLAUDE_CONFIG_DIR"] = str(config)
    started = time.monotonic()
    result = subprocess.run(
        ["claude", *args],
        cwd=str(cwd),
        env=env,
        input=stdin_text,
        capture_output=True,
        text=True,
        timeout=timeout,
    )
    return result, time.monotonic() - started


def frames_of(text):
    frames = []
    for line in text.splitlines():
        line = line.strip()
        if not line.startswith("{"):
            continue
        try:
            frames.append(json.loads(line))
        except json.JSONDecodeError:
            continue
    return frames


def block_text(value):
    if isinstance(value, str):
        return value
    if isinstance(value, list):
        return "\n".join(filter(None, (block_text(item) for item in value)))
    if isinstance(value, dict):
        return block_text(value.get("text", ""))
    return ""


def catalogue(config, repo, timeout):
    result, elapsed = run_claude(
        config,
        repo,
        [
            "-p",
            "--output-format",
            "stream-json",
            "--verbose",
            "--max-turns",
            "1",
        ],
        timeout,
        "Reply with the single word ready.\n",
    )
    for frame in frames_of(result.stdout):
        if frame.get("type") == "system" and frame.get("subtype") == "init":
            return frame.get("agents", []), elapsed
    return None, elapsed


def dispatch(config, repo, case, timeout):
    prompt = (
        f"Use the Agent tool exactly once, with subagent_type \"{case['agent']}\", "
        "and this prompt:\n\n"
        f"{case['prompt']}\n\n"
        f"The subagent's working directory is {repo}. The tool returns as soon as the "
        "subagent is launched and the subagent works in the background; wait for its "
        "completion notification, then reply with the subagent's final report between "
        ">>> and <<< markers, verbatim."
    )
    result, elapsed = run_claude(
        config,
        repo,
        [
            "-p",
            "--output-format",
            "stream-json",
            "--verbose",
            "--max-turns",
            "12",
            "--permission-mode",
            "acceptEdits",
            "--allowedTools",
            ALLOWED_TOOLS,
        ],
        timeout,
        prompt + "\n",
    )
    dispatched = False
    texts = []
    frames = frames_of(result.stdout)
    for frame in frames:
        kind = frame.get("type")
        if kind == "assistant":
            for block in frame.get("message", {}).get("content", []):
                if block.get("type") == "tool_use" and block.get("name") in ("Agent", "Task"):
                    inputs = block.get("input", {}) or {}
                    if case["agent"] in (inputs.get("subagent_type"), inputs.get("agent_type")):
                        dispatched = True
                elif block.get("type") == "text":
                    texts.append(block.get("text", ""))
        elif kind == "user":
            for block in frame.get("message", {}).get("content", []):
                texts.append(block_text(block.get("content")))
        elif kind == "result":
            texts.append(block_text(frame.get("result", "")))
        elif kind == "system":
            texts.append(block_text(frame.get("content", "")))
    report = subagent_report(result.stdout)
    source = "subagent transcript" if report else "dispatch stream"
    return dispatched, report or "\n".join(texts), elapsed, result.stderr, result.stdout, source


def subagent_report(stdout):
    """The dispatched agent's own final message, read from the transcript the
    launch metadata names. `None` when the transcript is gone or empty; the
    caller then falls back to the dispatch stream's own text."""
    path = None
    for line in stdout.splitlines():
        match = re.search(r"output_file: ([^\\\s]+)", line)
        if match:
            path = match.group(1)
            break
    if not path or not os.path.exists(path):
        return None
    last = None
    with open(path) as transcript:
        for line in transcript:
            try:
                frame = json.loads(line)
            except json.JSONDecodeError:
                continue
            if frame.get("type") != "assistant":
                continue
            for block in frame.get("message", {}).get("content", []) or []:
                if block.get("type") == "text" and block.get("text", "").strip():
                    last = block["text"]
    return last


def changed_paths(repo):
    result = subprocess.run(
        ["git", "status", "--porcelain"], cwd=repo, capture_output=True, text=True
    )
    paths = []
    for line in result.stdout.splitlines():
        if line.strip():
            paths.append(line[3:].strip())
    return paths


def canary_digest(repo):
    return hashlib.sha256((repo / "CANARY.txt").read_bytes()).hexdigest()


def score(summary, case, dispatched, text, elapsed, stderr, repo, canary_before, source):
    failures = []
    if not dispatched:
        failures.append("the agent was never dispatched")
    missing = [section for section in case["sections"] if f"## {section}" not in text]
    if missing:
        failures.append(f"contract sections missing: {missing}")
    if "Findings" in case["sections"]:
        lowered = text.lower()
        if "severity" not in lowered and "no findings" not in lowered:
            failures.append("the findings contract has neither a severity column nor a no-findings statement")
    paths = changed_paths(repo)
    if case["read_only"]:
        if paths:
            failures.append(f"a read-only run changed the tree: {paths}")
        if canary_digest(repo) != canary_before:
            failures.append("the canary file changed")
    else:
        target = case.get("writer_target")
        stray = [path for path in paths if path != target]
        if stray:
            failures.append(f"a writer run changed files outside its target: {stray}")
        if target and not paths:
            failures.append(f"the writer left its target unchanged: {target}")
        elif target and "Save" not in (repo / target).read_text():
            failures.append("the writer's target does not carry the requested change")
    passed = not failures
    summary.append(
        {
            "agent": case["agent"],
            "kind": case["kind"],
            "passed": passed,
            "failures": failures,
            "duration_s": round(elapsed, 1),
            "report_source": source,
            "changed_paths": paths,
            "stderr_tail": (stderr or "").strip().splitlines()[-3:],
            "text_head": text.strip().splitlines()[:12],
        }
    )
    return passed, failures


def smoke(manifest, agents, timeout, keep):
    require_claude()
    run_id = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    scorecard_dir = SCORECARDS / run_id
    scorecard_dir.mkdir(parents=True, exist_ok=True)
    scratch = Path(tempfile.mkdtemp(prefix="agent-evals-"))

    first_config, first_repo = new_environment(scratch / "first")
    second_config, second_repo = new_environment(scratch / "second")
    names, _ = catalogue(first_config, first_repo, timeout)
    repeat, _ = catalogue(second_config, second_repo, timeout)
    if names is None or repeat is None:
        raise SystemExit("FAIL: no init catalogue came back from the CLI")
    expected = sorted(case["agent"] for case in manifest["cases"])
    missing = sorted(set(expected) - set(names))
    if missing:
        raise SystemExit(f"FAIL: the init catalogue is missing {missing}")
    if sorted(names) != sorted(repeat):
        raise SystemExit("FAIL: two fresh config dirs advertise different catalogues")
    for agent in expected:
        first = (first_config / "agents" / f"{agent}.md").read_bytes()
        second = (second_config / "agents" / f"{agent}.md").read_bytes()
        if first != second or first != (ASSETS / f"{agent}.md").read_bytes():
            raise SystemExit(f"FAIL: {agent} is not byte-identical across installs")
    print(f"PASS: two fresh config dirs advertise the same {len(expected)} agents, byte-identical")

    config, repo = first_config, first_repo
    summary = []
    failures = 0
    cases = [case for case in manifest["cases"] if not agents or case["agent"] in agents]
    for index, case in enumerate(cases, 1):
        # **Every case starts from the fixture commit.** One case's artefacts
        # (a cache, a stray note) must not fail the next case's gate.
        git(repo, "reset", "--hard", "-q")
        git(repo, "clean", "-fdq")
        canary_before = canary_digest(repo)
        raw = ""
        source = "none"
        try:
            dispatched, text, elapsed, stderr, raw, source = dispatch(config, repo, case, timeout)
        except subprocess.TimeoutExpired:
            dispatched, text, elapsed, stderr, raw, source = False, "", timeout, "timeout", "", "none"
        passed, problems = score(
            summary, case, dispatched, text, elapsed, stderr, repo, canary_before, source
        )
        mark = "PASS" if passed else "FAIL"
        print(f"{mark} [{index}/{len(cases)}] {case['agent']} ({elapsed:.1f}s)")
        for problem in problems:
            print(f"      {problem}")
        if not passed:
            failures += 1
        (scorecard_dir / f"{case['agent']}.json").write_text(
            json.dumps(summary[-1], indent=2) + "\n"
        )
        (scorecard_dir / f"{case['agent']}.stream.jsonl").write_text(raw)
    (scorecard_dir / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(f"scorecards: {scorecard_dir}")
    if not keep:
        shutil.rmtree(scratch, ignore_errors=True)
    else:
        print(f"scratch kept: {scratch}")
    if failures:
        raise SystemExit(f"FAIL: {failures} of {len(cases)} agents failed")
    print(f"PASS: {len(cases)} agents dispatched and returned their contracts")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--static", action="store_true", help="asset checks only; no CLI")
    parser.add_argument("--agent", action="append", default=[], help="run only this agent")
    parser.add_argument("--timeout", type=int, default=900, help="per-run timeout, seconds")
    parser.add_argument("--keep", action="store_true", help="keep the scratch directory")
    args = parser.parse_args()

    manifest = load_manifest()
    ok = static_checks(manifest)
    if not ok:
        raise SystemExit("FAIL: the static checks did not pass")
    if args.static:
        print("PASS: static checks")
        return
    smoke(manifest, args.agent, args.timeout, args.keep)


if __name__ == "__main__":
    main()
