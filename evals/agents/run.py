#!/usr/bin/env python3
"""The shipped agent portfolio's eval harness.

One manifest (`manifest.json`) drives two halves:

- `--static` checks the assets without a CLI: frontmatter, the read-only
  tool scope, the description budget, and that the embedded table and the
  files on disk name the same set. CI runs this half.
- the default run installs the assets into a scratch config dir and drives
  the real `claude` CLI: it reads the init catalogue, dispatches every agent
  through the Agent tool, parses the agent's contract sections, checks the
  read-only canary holds (and the writer's diff stays confined), and writes
  one scorecard per agent under `scorecards/`.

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
SKILL_ASSETS = ROOT / "crates" / "forge-workspace" / "src" / "skills"
TABLE = ROOT / "crates" / "forge-workspace" / "src" / "agents.rs"
MANIFEST = HERE / "manifest.json"
FIXTURES = HERE / "fixtures"
SCORECARDS = HERE / "scorecards"
ALLOWED_TOOLS = "Read,Grep,Glob,Bash,LSP,WebFetch,WebSearch,Write,Edit"
FRONTMATTER_KEYS = {"name", "description", "tools", "model", "effort"}
# Non-agent `forge-*` compounds the shipped guidance may use.
GUIDANCE_COMPOUNDS = {"forge-driven", "forge-reserved", "forge-sdk", "forge-specific"}
# User-scope plugin and skill names a shipped surface must never name (rule
# 17). Whole words only: "expensive" must not trip "pensive".
PLUGIN_NAMES = re.compile(r"\b(?:pensive|superpowers|ui-ux-pro-max|claude-night-market)\b", re.IGNORECASE)


def fail(message):
    print(f"FAIL: {message}")
    return False


def load_manifest():
    return json.loads(MANIFEST.read_text())


def unquote(value):
    if len(value) >= 2 and value[0] == value[-1] == '"':
        return value[1:-1]
    return value


def frontmatter(text, name):
    """Parse the small YAML subset the agent assets use.

    Every line must be a known key, a continuation of a folded (`>`) block, or
    blank. An unknown key, a duplicate, a line with no colon, an indented line
    outside a block, or a literal (`|`) block (whose newlines this parser does
    not preserve) is an error: a malformed line must fail the gate rather than
    be silently dropped.
    """
    if not text.startswith("---\n"):
        raise ValueError(f"{name}: no frontmatter")
    end = text.find("\n---\n", 4)
    if end < 0:
        raise ValueError(f"{name}: no frontmatter terminator")
    fields = {}
    current = None
    block = None
    for raw in text[4:end].splitlines():
        if not raw.strip():
            continue
        if raw.startswith((" ", "\t")):
            if current is None or block is None:
                raise ValueError(f"{name}: indented line outside a block: {raw!r}")
            fields[current] = f"{fields[current]} {raw.strip()}".strip()
            continue
        key, sep, value = raw.partition(":")
        if not sep:
            raise ValueError(f"{name}: line is neither a key nor a continuation: {raw!r}")
        key = key.strip()
        if key not in FRONTMATTER_KEYS:
            raise ValueError(f"{name}: unknown frontmatter key {key!r}")
        if key in fields:
            raise ValueError(f"{name}: duplicate frontmatter key {key!r}")
        value = value.strip()
        if value in (">", ">-", ">+"):
            current, block = key, value[0]
            fields[key] = ""
        elif value.startswith((">", "|")):
            raise ValueError(f"{name}: unsupported block header {value!r} for {key}")
        else:
            current, block = None, None
            fields[key] = unquote(value)
    return {key: value.strip() for key, value in fields.items()}


def self_test_frontmatter():
    """The parser's negative control: a folded value reads, a malformed line
    is rejected. Runs as part of `--static`, so the gate's own strictness is
    provable on every check."""
    folded = frontmatter(
        "---\ndescription: >-\n  one line\n  and another\nname: x\n---\nbody\n", "self-test"
    )
    if folded.get("description") != "one line and another":
        raise ValueError(f"folded description parsed as {folded.get('description')!r}")
    try:
        frontmatter("---\nname: x\ntools Read\n---\nbody\n", "self-test")
    except ValueError:
        return
    raise ValueError("malformed frontmatter was accepted")


def shipped_prompt_constants(path):
    """The `const NAME: &str = "..."` blocks a Rust source ships as prompts.
    Test fixtures are not constants, so they stay out of the scan."""
    return re.findall(r'(?s)const [A-Z0-9_]+: &str = "(.*?)";', path.read_text())


def forbidden_name_in(text):
    match = PLUGIN_NAMES.search(text)
    return match.group(0) if match else None


def shipped_skill_names():
    """The skills forge ships: the assets under `src/skills/` plus the
    pre-existing skills whose registry entries live in `handoff.rs` (and in
    `skills_assets.rs` once the expanded registry lands)."""
    names = {path.parent.name for path in SKILL_ASSETS.glob("forge-*/SKILL.md")}
    registry = ROOT / "crates" / "forge-workspace" / "src" / "handoff.rs"
    expanded = ROOT / "crates" / "forge-workspace" / "src" / "skills_assets.rs"
    for source in (registry, expanded):
        if source.exists():
            names |= set(re.findall(r'ShippedSkill \{ name: "([a-z0-9-]+)"', source.read_text()))
    return names


def guidance_checks(manifest):
    """Shipped surfaces must not name a user-scope plugin or skill, and every
    `forge-*` token they spell must be a shipped agent, a shipped skill or a
    known compound."""
    ok = True
    known = {case["agent"] for case in manifest["cases"]}
    # The charter and the always-on prompts route to shipped skills as well as
    # shipped agents, so the shipped skill names are known names too.
    known |= shipped_skill_names()
    worker = ROOT / "crates/forge-agent/src/forge_sdk_worker.rs"
    surfaces = [(path.name, path.read_text()) for path in sorted(ASSETS.glob("forge-*.md"))]
    surfaces.append(
        (
            "orchestrator_charter.md",
            (ROOT / "crates/forge-workspace/src/spawn/orchestrator_charter.md").read_text(),
        )
    )
    surfaces.extend(
        (f"forge_sdk_worker.rs constant {index}", text)
        for index, text in enumerate(shipped_prompt_constants(worker), 1)
    )
    for name, text in surfaces:
        hit = forbidden_name_in(text)
        if hit:
            ok = fail(f"{name}: names a user-scope plugin or skill ({hit})")
        for token in set(re.findall(r"forge-[a-z0-9]+(?:-[a-z0-9]+)*", text)):
            if token not in known and token not in GUIDANCE_COMPOUNDS:
                ok = fail(f"{name}: spells {token}, which is not a shipped agent or skill")
    if ok:
        print(
            f"PASS: {len(surfaces)} shipped surfaces name no user-scope plugin "
            "and only shipped agents and skills"
        )
    return ok


def tools_of(fields):
    return [tool.strip() for tool in fields.get("tools", "").split(",") if tool.strip()]


def static_checks(manifest):
    ok = True
    files = sorted(asset.name for asset in ASSETS.glob("forge-*.md"))
    cases = manifest["cases"]
    # The manifest may carry several cases per agent (a smoke case plus the
    # level 2 known-defect, clean-control and out-of-scope cases), so the
    # asset comparison is over the SET of case agents, not one case each.
    expected = {f"{case['agent']}.md" for case in cases}
    if files != sorted(expected):
        missing = sorted(expected - set(files))
        extra = sorted(set(files) - expected)
        ok = fail(f"asset set and manifest disagree: missing={missing} extra={extra}")
    else:
        print(f"PASS: {len(files)} assets match the manifest")

    total_description = 0
    for case in cases:
        if not case.get("sections"):
            ok = fail(f"{case['agent']}: declares no contract sections")
        read_only = case.get("read_only")
        if not isinstance(read_only, bool):
            ok = fail(f"{case['agent']}: read_only is not a boolean")
        elif not read_only:
            target = case.get("writer_target")
            fixture = FIXTURES / target.split("fixtures/", 1)[-1] if target else None
            if not target or not fixture.exists():
                ok = fail(f"{case['agent']}: a writer case needs an existing writer_target")
        path = ASSETS / f"{case['agent']}.md"
        if not path.exists():
            continue
        try:
            fields = frontmatter(path.read_text(), path.name)
        except ValueError as error:
            ok = fail(str(error))
            continue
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
        if read_only:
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

    try:
        self_test_frontmatter()
        print("PASS: frontmatter self-test reads a folded value and rejects a malformed line")
    except ValueError as error:
        ok = fail(f"frontmatter self-test: {error}")

    ok = guidance_checks(manifest) and ok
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
    """`None` when the canary is gone: a case that deletes it fails its own
    gate rather than crashing the run."""
    try:
        return hashlib.sha256((repo / "CANARY.txt").read_bytes()).hexdigest()
    except FileNotFoundError:
        return None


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
            failures.append("the canary file changed or was removed")
    else:
        target = case.get("writer_target")
        stray = [path for path in paths if path != target]
        if stray:
            failures.append(f"a writer run changed files outside its target: {stray}")
        if target:
            target_path = repo / target
            if not paths:
                failures.append(f"the writer left its target unchanged: {target}")
            elif not target_path.exists():
                failures.append(f"the writer deleted its target: {target}")
            elif "Save" not in target_path.read_text():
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
    cases = manifest["cases"]
    if agents:
        known = {case["agent"] for case in cases}
        unknown = sorted(set(agents) - known)
        if unknown:
            raise SystemExit(f"FAIL: --agent names {unknown}, which are not in the manifest")
        cases = [case for case in cases if case["agent"] in agents]
    if not cases:
        raise SystemExit("FAIL: no case selected")
    run_id = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    scorecard_dir = SCORECARDS / run_id
    scorecard_dir.mkdir(parents=True, exist_ok=True)
    scratch = Path(tempfile.mkdtemp(prefix="agent-evals-"))

    try:
        first_config, first_repo = new_environment(scratch / "first")
        second_config, second_repo = new_environment(scratch / "second")
        names, _ = catalogue(first_config, first_repo, timeout)
        repeat, _ = catalogue(second_config, second_repo, timeout)
        if names is None or repeat is None:
            raise SystemExit("FAIL: no init catalogue came back from the CLI")
        expected = sorted({case["agent"] for case in manifest["cases"]})
        missing = sorted(set(expected) - set(names))
        if missing:
            raise SystemExit(f"FAIL: the init catalogue is missing {missing}")
        if sorted(names) != sorted(repeat):
            raise SystemExit("FAIL: two fresh config dirs advertise different catalogues")
        # **The byte gate is the Rust install test** (`agents.rs`): the harness
        # copies the assets itself, so comparing its own copies would prove
        # nothing. What this half owns is that a fresh session in each dir
        # sees the same catalogue.
        print(f"PASS: two fresh config dirs advertise the same {len(expected)} agents")

        config, repo = first_config, first_repo
        summary = []
        failures = 0
        for index, case in enumerate(cases, 1):
            # **Every case starts from the fixture commit.** One case's
            # artefacts (a cache, a stray note) must not fail the next case's
            # gate.
            git(repo, "reset", "--hard", "-q")
            git(repo, "clean", "-fdq")
            canary_before = canary_digest(repo)
            raw = ""
            source = "none"
            try:
                dispatched, text, elapsed, stderr, raw, source = dispatch(
                    config, repo, case, timeout
                )
            except subprocess.TimeoutExpired:
                dispatched, text, elapsed, stderr, raw, source = (
                    False,
                    "",
                    timeout,
                    "timeout",
                    "",
                    "none",
                )
            passed, problems = score(
                summary, case, dispatched, text, elapsed, stderr, repo, canary_before, source
            )
            mark = "PASS" if passed else "FAIL"
            print(f"{mark} [{index}/{len(cases)}] {case['agent']} ({elapsed:.1f}s)")
            for problem in problems:
                print(f"      {problem}")
            if not passed:
                failures += 1
            # **The case, not the agent, names the scorecard.** An agent may
            # carry a smoke case plus its known-defect, clean-control and
            # out-of-scope cases; an agent-only name would overwrite the
            # earlier scorecards with the last one.
            case_id = f"{index:02d}-{case['agent']}.{case['kind']}"
            (scorecard_dir / f"{case_id}.json").write_text(
                json.dumps(summary[-1], indent=2) + "\n"
            )
            (scorecard_dir / f"{case_id}.stream.jsonl").write_text(raw)
        (scorecard_dir / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
        print(f"scorecards: {scorecard_dir}")
        if failures:
            raise SystemExit(f"FAIL: {failures} of {len(cases)} agents failed")
        print(f"PASS: {len(cases)} agents dispatched and returned their contracts")
    finally:
        if not keep:
            shutil.rmtree(scratch, ignore_errors=True)
        else:
            print(f"scratch kept: {scratch}")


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
