//! The bundled orchestrator charter, pinned clause by clause.
//!
//! These read the asset through the crate's public constant, so a rewording
//! that drops a rule fails here rather than in whichever orchestrator was
//! spawned from it.

use forge_skills::DEFAULT_ORCHESTRATOR_CHARTER;

/// An epic with no user look closes on its children being delivered,
/// not merged: a child completes when its deliverable is out, so a
/// "merged" here would wait on a merge the board's completion never
/// requires and hold the epic open behind it.
#[test]
fn the_charter_closes_an_epic_on_delivered_children() {
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains("closes as soon as its children are delivered"),
        "the epic close reads the children's completion moment: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        !DEFAULT_ORCHESTRATOR_CHARTER.contains("closes as soon as its children are merged"),
        "the epic close must not wait on the merge the child's completion never requires",
    );
}

/// The standard thread mission is the sentence every fresh install's
/// orchestrator copies into a thread's charter, so the gate rule rides there:
/// the thread runs the project's own targeted checks while iterating
/// and CI is the full gate for the pull request; a project with no CI
/// runs its full local gate once before hand-over instead, and the
/// merge step names which gate green means. The old instruction - a
/// full check/test command before handover - and the deleted lock's
/// own word, "machine-wide", are pinned out so neither comes back.
#[test]
fn the_charter_sends_a_thread_to_targeted_checks_and_ci() {
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "never the project's full local gate where the project has CI (CI is the full \
             gate), and run that full local gate once before hand-over where the project has \
             no CI"
        ),
        "the thread mission names targeted checks, CI as the gate and the no-CI \
         exception: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER
            .contains("Merge only on CI green at the reviewed SHA plus the anchor's clean look"),
        "the merge step names which gate green means: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        !DEFAULT_ORCHESTRATOR_CHARTER.contains("full check/test command"),
        "the full local gate instruction must not come back",
    );
    assert!(
        !DEFAULT_ORCHESTRATOR_CHARTER.contains("machine-wide"),
        "'machine-wide' names the deleted lock, not the rule",
    );
}

/// The order is universal: the thread commits locally and does not
/// push while the review loop runs, and the push comes after
/// convergence. The push authority is per-project: an auto-push
/// override pushes the reviewed SHA exactly, and a project without
/// one stays local and waits for the user's word. The reviewed-SHA
/// invariant holds in both classes, and the old mission - an
/// unreviewed PR opened as the thread's hand-over - must not come
/// back.
#[test]
fn the_charter_reviews_before_the_push() {
    for (clause, why) in [
        (
            "commit locally with every commit GPG-signed and do NOT push",
            "the thread's hand-over is a local head, not a pushed branch",
        ),
        ("Nothing is pushed while the loop runs", "the universal order is stated"),
        (
            "Dispatch the family's selected axes in parallel, then pass their reports to \
             forge-review-judge",
            "the charter's dispatch defers to the selection tables",
        ),
        (
            "an open cut - one not yet merged, closed or returned to plan",
            "the open-cut class is defined where the margin line uses it",
        ),
        (
            "Where the project carries a push-and-merge override - an explicit override the \
             user recorded in the project's CLAUDE.md or its project memory that lets the \
             orchestrator push and merge without a per-action ask",
            "the push-and-merge class is named and defined",
        ),
        (
            "Where it carries none, the sequence is the local-first anchor: hand-over -> \
             the anchor's bounded read on the LOCAL SHA (the diff and the ledger; no CI \
             claim yet)",
            "the no-override class is the local-first anchor",
        ),
        (
            "for a feature cut that answer is the one its `verify: user` look takes - the \
             look is the gate and, in a project with no override, the word that clears the \
             push, not a second merge authorisation; for a fix, the word is the push's word",
            "the user round is the feature's look and the fix's push word",
        ),
        (
            "For a cut not yet pushed in a project with no override, the push itself waits \
             on the user's word, and a refusal closes the cut",
            "the no-push rule is scoped to a cut not yet pushed",
        ),
        (
            "For a PR already in hand the PR exists and the reviewed SHA is its head: with \
             an override the forge-anchor leaf pushes the reviewed head - including fix \
             commits - to the PR's head branch (`git -C <repo> push \
             origin <sha>:refs/heads/<headRefName>`), updates its body, never opens one, \
             and reads CI at that SHA; without one the user's word gates the merge, not a \
             push; a refusal closes the cut",
            "the PR and its head hold either way, the forge-anchor leaf pushing under an \
             override",
        ),
        (
            "(the thread lives until that purpose is finished, or the cut closes; a cut that \
             closes - refused or abandoned - releases its thread even while one of its PRs is \
             still open; for a cut not yet pushed in a project with no override, the push \
             itself waits on the user's word, and a refusal closes the cut; for a PR already \
             in hand under no override, the user's word gates the merge; a refusal closes the \
             cut)",
            "the despawn home carries the endpoint, its no-override classes and the refusals",
        ),
        (
            "report the local head SHA with its branch and repo (the default branch is the \
             thread's `worktree-<label>`, confirmed in the report)",
            "the thread reports the branch and repo with the SHA",
        ),
        (
            "push exactly the reviewed SHA (`git -C <repo> push origin \
             <sha>:refs/heads/<branch>`)",
            "the override carries the reviewed SHA",
        ),
        (
            "open its PR with a body recording that SHA (`gh -R` names the repo, or the cwd \
             where the checkout is)",
            "the PR opens from the body record, its repo and cwd named",
        ),
        (
            "The push carries exactly the reviewed SHA, so the approval stays anchored to \
             the commit it read",
            "the approval's anchor is the reviewed SHA",
        ),
        (
            "anything that changes after the push makes that head unreviewed, and the loop \
             re-runs before merge",
            "a change after the push re-runs the loop",
        ),
        (
            "The thread lives until the purpose it was spawned for is finished, or the cut \
             closes. For a cut, that purpose includes every PR it produced - the project PR \
             in its own repository that carries the reviewed head, and any PR in another \
             repository it opened or submitted (an upstream or third-party PR) - merged or \
             closed. For a cut not yet pushed in a project with no override, the push itself \
             waits on the user's word, and a refusal closes the cut; for a PR already in hand \
             under no override, the user's word gates the merge; a refusal closes the cut",
            "the purpose endpoint and its refusal: the purpose finished or the cut's close",
        ),
        (
            "report only a failure to converge at the cap or a failed check",
            "the override class reports only a failure or a failed check",
        ),
        ("never a merge-by-merge narration", "the override class narrates no merges"),
    ] {
        assert!(
            DEFAULT_ORCHESTRATOR_CHARTER.contains(clause),
            "the orchestrator charter does not state the review-before-push order ({why}): {clause}",
        );
    }
    assert!(
        !DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "open a PR with its body from a file rather than inline so it isn't mangled, \
             ping the orchestrator"
        ),
        "the old push-first mission must not come back",
    );
    assert!(
        !DEFAULT_ORCHESTRATOR_CHARTER.contains("(forge does)"),
        "the charter never asserts a project's override as present",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER
            .contains("you anchor each reviewed head once before the user presses the merge"),
        "the review's subject is the anchor at the reviewed head",
    );
    assert!(
        !DEFAULT_ORCHESTRATOR_CHARTER.contains("every reviewed head or PR"),
        "the circular subject must not come back",
    );
    assert!(
        !DEFAULT_ORCHESTRATOR_CHARTER
            .contains("a public repo with outside maintainers is the clear case"),
        "public is an example, never the criterion",
    );
}

/// A plan, spec or design the orchestrator writes for the USER's own review
/// reaches them as a document, not as a path in chat. Pinned on the
/// plan step, which is the moment the file is written - an orchestrator reads
/// "write the spec/plan as a file" there and nothing else in the
/// charter tells it how the USER is meant to receive it.
#[test]
fn orchestrator_charter_hands_the_users_review_a_document() {
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "when a plan or spec YOU write is for the USER's own review, deliver it \
             through `documents__hand_off` with `reviewable: true` and `reason`: what the \
             person should do with it"
        ),
        "the plan step hands the USER's review a document, with the required reason: \
         {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains("a path in chat is not a hand-off"),
        "the correction is pinned: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER
            .contains("the review comes back to the session that handed it off"),
        "the review returns to the hander, never the orchestrator by default: \
         {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
}

/// The bundled charter ships to every install, so it must not name
/// tooling or projects that only exist in one author's environment:
/// a fresh install has no user-scope skills, no plugins and no
/// justfile, and `team` is not a `forge.toml` key. Most entries got
/// here by being copied from an on-disk
/// charter; the two path entries are pre-emptive, since prose about
/// where a charter lives is the obvious place to write one. The
/// worked-example thread is the one deliberate exception: the charter
/// names its project once, there and nowhere else.
///
/// Every absence assertion below is a `!contains`, so all of them hold
/// against an empty string - the first check is what makes the rest
/// mean anything if the `include_str!` ever resolves somewhere else.
#[test]
fn bundled_orchestrator_charter_assumes_no_local_environment() {
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains("agents__spawn"),
        "the compiled-in charter is the real one, not an empty or wrong file",
    );
    for (token, why) in [
        ("pr-review-loop", "user-scope skill, absent on a fresh install"),
        ("superpowers", "plugin, absent on a fresh install"),
        ("commit-commands", "plugin, absent on a fresh install"),
        ("`just ", "project justfile, not every project has one"),
        ("team = ", "not a forge.toml key"),
        ("static_workers", "no longer a forge.toml key either"),
        ("~/.claude", "the charter must not pin a path in the user's home"),
        ("forge-team", "the charter must not name the deleted role filesystem"),
    ] {
        assert!(
            !DEFAULT_ORCHESTRATOR_CHARTER.contains(token),
            "bundled orchestrator charter names '{token}' ({why})"
        );
    }
    // Ved's 2026-12-20 direction requires the worked example to name this
    // project once, and it is the charter's only mention of it.
    assert_eq!(
        DEFAULT_ORCHESTRATOR_CHARTER.matches("hub-modules").count(),
        1,
        "bundled orchestrator charter names hub-modules only in the worked example",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER
            .contains("The worked example is the hub-modules thread rclone-sftp-options:"),
        "the single project mention is bound to the worked-example sentence",
    );
}

/// The family selection is gone - every thread gets the whole host-native
/// catalogue - so the charter must not mention the retired `mcp_families`
/// argument: any sentence about it either tells an orchestrator to select a
/// family that no longer exists or implies one can be withheld.
#[test]
fn the_charter_does_not_mention_mcp_families() {
    assert!(
        !DEFAULT_ORCHESTRATOR_CHARTER.contains("mcp_families"),
        "the charter still talks about the retired family selection",
    );
}

/// **The project handoff is the orchestrator's**, and a thread's note is never
/// the project's: the project's memory directory holds the orchestrator's rolling
/// handoff, so a thread writing `handoff.md` there overwrites it. Both
/// addresses are pinned so a reword fails here rather than in whichever
/// seat writes the orchestrator's file.
#[test]
fn the_charter_says_the_project_handoff_is_the_orchestrators() {
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "`handoff.md` in the project's memory directory is the project's rolling \
             state, and you write it and keep it current"
        ),
        "the file, its owner and the keeping-current duty are pinned",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "a thread's handoff note is its own file, `threads/<label>.md` in that same \
             project memory directory, never the project's"
        ),
        "the thread's own address is anchored so the two cannot read alike",
    );
}

/// The charter's systemone cues ship to every orchestrator on every install, and
/// the names in them are tools that can be renamed - pinned so a rename
/// fails here instead of handing an orchestrator a call it cannot make.
#[test]
fn the_charter_carries_its_systemone_cues() {
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER
            .contains("if your tools include `systemone__ask_noul`, make one claim-check"),
        "the merge-gate claim cue and its guard are pinned",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "if your tools include `systemone__ask_choice`, weigh them with one choice over the live set"
        ),
        "the routing cue and its guard are pinned",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "if your tools include `systemone__ask_choice`, `ask_score` or `ask_noul`, put \
             a decision this session could make to the model rather than the user - the \
             user's attention is the exception, not the default"
        ),
        "the escalation cue, its guard and the attention rule are pinned",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER
            .contains("Never park a dispatch decision on your own judgment.")
            && DEFAULT_ORCHESTRATOR_CHARTER.contains("decide whether the options genuinely differ")
            && DEFAULT_ORCHESTRATOR_CHARTER.contains(
                "put the enumerated options and the context that bears on them to \
                 `systemone__ask_choice` when your tools include it"
            )
            && DEFAULT_ORCHESTRATOR_CHARTER.contains("without the tool, decide it yourself")
            && DEFAULT_ORCHESTRATOR_CHARTER
                .contains("Either way, report the decision where the work is reported"),
        "the dispatch cue, its genuine-difference scope, its guard, its fallback and its \
         report duty are pinned",
    );
}

/// A merge conflict is a cost, not a barrier (#2509). The charter used
/// to forbid parallel branches that edit the same files, and an orchestrator
/// held a fix behind another cut for it. Only genuine shared-state
/// ordering still serializes, and the old same-files ban is pinned
/// absent so a reversion fails here rather than in a silent queue.
#[test]
fn the_charter_parallelises_independent_work() {
    for (clause, why) in [
        (
            "Default is NOT strictly one-at-a-time: run ad-hoc threads CONCURRENTLY on \
             independent work",
            "the parallel-by-default headline",
        ),
        ("A merge conflict is not, by itself, a reason to hold a piece", "the conflict rule"),
        ("resolve the conflict and re-run the gates", "its remedy"),
        ("Only genuine shared-state ordering serializes:", "the narrow serialization test"),
        (
            "at most ONE in-flight migration branch at a time",
            "the migration sequence stays serialized",
        ),
        ("One main, one version line", "the merge queue and release line stay serialized"),
        (
            "Review is not serialization but it is a real cap",
            "review throughput is a cap, not a serialization claim",
        ),
    ] {
        assert!(
            DEFAULT_ORCHESTRATOR_CHARTER.contains(clause),
            "the orchestrator charter does not carry the parallel rule ({why}): {clause}",
        );
    }
    assert!(
        !DEFAULT_ORCHESTRATOR_CHARTER.to_lowercase().contains("same files"),
        "the same-files hold is what #2509 removed; it must not come back in any casing",
    );
}

/// The one-shot rule ships to every orchestrator, and its handle is the same
/// sentence the conduct block and the orchestrator-facing tool text carry -
/// pinned so a paraphrase drifting between surfaces fails here. The
/// planning half rides with it: the ban starts at the plan, and a cut
/// that cannot land whole goes to the user before it is cut down.
#[test]
fn the_charter_carries_the_one_shot_rule() {
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "A work cut - one feature, one issue, one fix - lands whole: one branch, one \
             review, one look, one merge. Never slice it into pieces that land one after \
             another, and never show or merge an intermediate step on the way."
        ),
        "the handle and the ban, through the ban's period, are pinned together",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "The look is the one that cut is owed: a feature waits for the user's own look \
             before its merge; a fix merges after the review loop, on the user's press."
        ),
        "the look's scope is pinned",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains("never sequence a cut as \"land A, then B, then C\""),
        "the planning ban is pinned",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "if it genuinely cannot land whole, decide that with the user BEFORE anything is \
             cut down"
        ),
        "the user-decision half is pinned",
    );
}

/// The stage-skill and fan-out rule reaches the orchestrator at the
/// three moments it composes a cut: the plan step names the cut's
/// stage skill and decides the slices, the dispatch step names the
/// thread's stage shape (all three mappings, not `forge-thread`
/// alone), and the fan-out line states the threshold, the three
/// exceptions, the backgrounded dispatch rule and the dispatch list.
/// The old "a judgment needing the chain's context" exception is
/// pinned absent: it read as licence for any inline build.
#[test]
fn the_orchestrator_charter_requires_the_stage_skill_and_the_dispatch_list() {
    for (clause, why) in [
        (
            "For a cut that builds, the brief names the cut's stage skill and the expected \
             file-disjoint build slices, or the named reason it cannot split, so the \
             fan-out is decided before the branch is cut.",
            "the plan step decides the stage skill and the slices before the branch",
        ),
        (
            "Say so in the charter as an instruction: name the thread's stage skill - \
             `forge-thread` for a cut's whole chain, `forge-build` for a build-only \
             thread, `forge-review` for a review-only thread (the long-lived reviewer) - \
             and, for a thread that builds, the expected file-disjoint build slices or the \
             reason the build cannot be split; require every thread's report to carry its \
             dispatch list - one line per subagent with its `subagent_type` and what it \
             did, and the reason for any slice that stayed inline",
            "the dispatch step names the thread's stage shape, all three mappings, and the \
             dispatch-list duty every thread owes",
        ),
        (
            "A thread fans a build out through `forge-build`: a build that splits into two \
             or more file-disjoint slices dispatches one implementer-family subagent per \
             slice; a single-slice build - one file, or several that cannot be split into \
             file-disjoint slices - hands the edit to one implementer-family subagent, and \
             the thread stays the context holder; a build is edited inline only when one of \
             three exceptions is named: a tool a slice's subagent lacks (that slice stays \
             inline; the other slices still fan out), a shared file that must stay \
             serialized (only its slice stays inline; the other slices still fan out), or a \
             direct conversation in one of the four direct cases (that part stays inline; \
             the rest still fan out); knowing the code better than the subagent would is \
             not a reason.",
            "the fan-out line carries the threshold, the single-slice hand-off and the \
             three bounded exceptions",
        ),
        (
            "Every subagent dispatch - a thread's or your own - runs backgrounded \
             (`run_in_background: true`), never foreground, even when the next step waits on \
             the result: a foreground dispatch keeps the dispatching session's turn open and \
             queues every message sent to it until the subagent returns, while a backgrounded \
             one leaves that turn free and its completion notification brings the result.",
            "the dispatch parameter, whose dispatches it governs, its no-exception rule, and \
             the turn a foreground one costs against the completion notice a backgrounded one \
             brings",
        ),
        (
            "Every thread's report carries its dispatch list: one line per subagent with \
             its `subagent_type` and what it did, and the reason for any slice that stayed \
             inline.",
            "the dispatch list is a report duty",
        ),
        (
            "except a hand-over wait (a `kind: orchestrator` wait with no question), \
             which is not a question - leave it waiting; report it held; advance every \
             unparked dependency or resource wait - move its blocker or blockers or its \
             resource, or say why it stays; complete the hand-over row at the cut's merge, or \
             cancel it with \
             the close's verdict (a completed row with no children and no epic above it is \
             deleted then)",
            "a hand-over wait is not a question the sweep answers",
        ),
        (
            "or `orchestrator` (a thread's block on your answer, or a hand-over wait with \
             no question held to the cut's merge or close)",
            "the board section's kind list names the hand-over wait's custody",
        ),
        (
            "The four direct cases are non-convergence, a look (a preview the user \
             looks at directly, or the board's `verify: user` look), a fact only the user \
             has, and the brainstorm the thread owns",
            "the four direct cases are defined where the exception names them",
        ),
        (
            "Review-round fixes are the thread's: it dispatches them to implementer-family \
             subagents (or forge-frontend-builder for a visible UI change), one commit per \
             finding",
            "review-round fixes are dispatched, not fixed inline",
        ),
        (
            "Name the type on every dispatch: the implementer family for an edit (or \
             forge-frontend-builder for a visible UI change), Explore for codebase research, \
             forge-source-researcher for external sources, the forge reviewers for review; \
             never general-purpose where a forge agent or Explore fits",
            "the dispatch type rule",
        ),
        (
            "An edit to a repository file, a config, a hook or a user-scope instruction is \
             not your own work - route it to a thread or the owner",
            "the trivial-work allowance stops at the orchestrator's own files",
        ),
        (
            "the forge reviewer families and the specialist, cross-cutting, planning, \
             readiness and delivery agents the always-on guidance names",
            "line 113 names the full reviewer pool, not a partial family list",
        ),
    ] {
        assert!(
            DEFAULT_ORCHESTRATOR_CHARTER.contains(clause),
            "the orchestrator charter does not carry the stage skill and fan-out rule \
             ({why}): {clause}",
        );
    }
    assert!(
        !DEFAULT_ORCHESTRATOR_CHARTER.contains("a judgment needing the chain's context"),
        "the wide inline exception is gone: it covered every single-file fix",
    );
    assert!(
        !DEFAULT_ORCHESTRATOR_CHARTER.contains("chain's whole context"),
        "the retired context exception must not come back in any wording",
    );
    assert!(
        !DEFAULT_ORCHESTRATOR_CHARTER.contains("stays inline only as a single slice"),
        "the retired single-slice inline allowance must not come back",
    );
}

/// A change to what a person sees, and any capability a cut adds, removes
/// or restores, is settled with the user in the plan. The review checks
/// the implementation against the spec, so a spec that changed the
/// product passes every lens; the plan step is the only gate that runs
/// before the branch is cut. Pinned because the step read as "write the
/// plan the thread implements", which let a visibility change travel as
/// an implementation detail of a bug fix.
#[test]
fn the_charter_settles_a_product_change_in_the_plan() {
    for (clause, why) in [
        (
            "A change to what a person SEES - what appears, which rows, counts, visibility, \
             copy - and any capability the cut adds, removes or restores is decided in the \
             brief with the user, before the branch is cut",
            "the tested surfaces, the capability half and the plan-time decision are one \
             sentence",
        ),
        (
            "A bug fix is no exemption:",
            "the colon is pinned so an exception appended after it fails here",
        ),
        (
            "a spec that changed the product passes it unseen",
            "the review's structural blind spot is the reason, stated",
        ),
        (
            "the plan step is the only gate that runs before the branch is cut",
            "the gate is the step that runs before the cut, not a claim the review cannot \
             catch it",
        ),
    ] {
        assert!(
            DEFAULT_ORCHESTRATOR_CHARTER.contains(clause),
            "the orchestrator charter does not settle a product change in the plan ({why}): {clause}",
        );
    }
}

/// Mid-turn delivery had no written duty of its own in this charter, so the
/// bullet that adds one is pinned sentence by sentence.
#[test]
fn the_charter_answers_a_mid_turn_message() {
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "- **A message from the user that arrives mid-turn is still owed an answer.**"
        ),
        "the bullet's own lead-in, so folding it into another bullet fails here",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER
            .contains("Answer it in that same turn, before you start the next piece of work"),
        "the duty falls due in the same turn, before the next piece of work",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER
            .contains("a question left unanswered is a dropped message, not a deferred one"),
        "the failure is named, so the line cannot be read as permission to defer",
    );
}

/// The charter's board lines carry the landing rule (#2377): a landed
/// row with no epic above it is deleted in the same pass, a landed
/// child of an open epic is left terminal so the epic can read `to
/// close`, and the delete is never that child's - the orchestrator is the
/// pile's author, so a charter line still saying "complete the row
/// when it is merged" would reproduce the 36-completed-rows board the
/// tool text was fixed to prevent.
#[test]
fn the_charter_points_at_the_tools_for_the_landing_rule() {
    // **One shipped statement, not two.** The delete-on-landing rule and
    // its epic carve-out live in the `tasks__update` and `tasks__delete`
    // descriptions, where a caller meets them at the moment it acts; a
    // test beside those pins the clauses. The charter carries the pointer
    // and the orchestrator's own obligation, and restating the mechanics here is
    // the drift this test forbids.
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER
            .contains("**The `tasks__*` tool descriptions are the board's rules.**"),
        "the charter names the tool descriptions as the board's rules",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER
            .contains("state the completion's evidence before the row lands"),
        "the charter keeps the orchestrator's obligation to end a row with its evidence",
    );
    assert!(
        !DEFAULT_ORCHESTRATOR_CHARTER.contains("is deleted in the same pass"),
        "the charter restates the delete-on-landing rule the tools own",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER
            .contains("completing the ROOT row closes it and archives the tree"),
        "the close-epics bullet keeps the archive that closes an epic",
    );
}

/// Every client text box takes dictation, and an orchestrator planning client
/// work names the mechanism with the box - pinned so a charter rewrite
/// keeps the rule beside the mockup step it applies from.
#[test]
fn the_charter_carries_the_dictation_rule() {
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "the plan names dictation for every text box it adds - `DictateControl` beside \
             the box"
        ),
        "the dictation rule and its control are pinned",
    );
}

/// A defect the review or the look of a cut surfaces belongs to that
/// cut, not to the board: the orchestrator sends it to the authoring thread,
/// which fixes it on the cut's branch, and only work outside the cut
/// gets a row. Pinned because the charter's filing rule reads as
/// "file everything" without the carve-out, and the fix ownership is
/// the cut's whole point. The resume-gate line is pinned beside it: a
/// PR still in hand on a resume goes through the loop before merge.
#[test]
fn the_charter_sends_a_cuts_findings_to_its_fix_owner() {
    for clause in [
        "File what is outside the cut; send what is inside it to its fix owner",
        "A defect in the cut's own scope that surfaces in the review or the look of a cut \
         under review is not filed: send it to its fix owner",
        "which fixes it on that cut's branch",
        "naming the file and line, the defect, the failure scenario and the fix direction",
        "A pre-existing or out-of-scope defect is filed as an issue instead, linked in the \
         PR body and on the row",
        "let the same branch carry it",
        "sending every anchor finding to its fix owner - the thread that built the cut",
        "including every fix you send it",
        "A finding the orchestrator cannot point at returns the cut to its plan",
        "A finding the thread cannot reproduce is contested with the finding's anchor \
         quoted",
        "the judge rules it; only an unrulable dispute reaches the orchestrator",
        "including the fixes an anchor finds: those go to the cut's fix owner - the thread \
         that built the cut",
        "A PR in hand at session start or on a resume goes through the loop before merge, \
         entering at the ledger's round and head",
        "found anywhere else becomes a row the moment it surfaces",
    ] {
        assert!(
            DEFAULT_ORCHESTRATOR_CHARTER.contains(clause),
            "the orchestrator charter does not send a cut's findings to its author: {clause}",
        );
    }
    for retired in ["with the thread frozen", "fix it in line"] {
        assert!(
            !DEFAULT_ORCHESTRATOR_CHARTER.contains(retired),
            "the retired orchestrator-fixes-in-line model must not come back: {retired}",
        );
    }
    assert!(
        !DEFAULT_ORCHESTRATOR_CHARTER.contains("File everything you find"),
        "the unconditional filing headline must not come back",
    );
}

/// A user-decision wait or a `verify: user` gate is the orchestrator's to
/// mint, with the thread's four direct cases as the carve-out: those are
/// asked directly in the thread's own chat, not minted. A user wait on a
/// thread's row is minted by the orchestrator; the holder is the row's
/// owner, which records the answer to an ask whenever the user gives it
/// and asks directly once a waiting period passes unanswered with a default
/// that initiates the direct ask, or an acknowledgement the drive names as
/// forgotten.
#[test]
fn the_charter_keeps_the_user_decision_mint_with_the_orchestrator() {
    for clause in [
        "Only you mint a `verify: user` gate or a `kind: user` wait",
        "a thread hands every user ask other than its four direct cases to you instead, and \
         asks those four directly in its own chat with `AskUserQuestion`, not minted as board asks - for a look, showing the proof in the chat as screenshots or measured evidence (not a hand-off) first",
        "You mint a user wait on any owned row, a thread's own row included. The holder is \
         the session that owns the row: the orchestrator when it owns the row, otherwise the \
         row's thread. A look's attestation stays yours. For an ask, the holder records \
         any answer whenever the user gives it; once the waiting period passes unanswered \
         with a default that initiates the direct ask (`escalate` or `reask`) - or when the \
         drive names the acknowledgement as forgotten - the holder puts the question to the \
         user directly; an `expire` default ends the row canceled",
        "A look stays yours to attest: the seat holding a look shows the proof in the \
         chat as screenshots or measured evidence - never a `documents__hand_off` \
         reviewable card or a `browser_hand_off` - and puts it to the user directly \
         with `AskUserQuestion` (approve or send back). A thread holding a look does so \
         itself in its own chat, then messages the outcome to you; you record the \
         user's approve with `tasks__approve` (a send-back updates the row as before); \
         the orchestrator holding a look shows the proof and asks the user directly \
         itself. Never re-ask a question a thread is putting or has put to the user.",
        "and once a user ask's waiting period passes unanswered (its `due` has run, parked or \
         not, snoozed or not) with a default that initiates the direct ask (`escalate` or \
         `reask`), or the drive names its acknowledgement as forgotten, its holding seat asks \
         the user directly and records the answer on the row, while an `expire` default ends \
         the row canceled",
        "A row whose holding thread is gone - failed or despawned; a sleeping thread is nudged \
         at its next start and is not gone - or an ask on an unowned row - a row with no \
         owner, never a row that was never minted, which `tasks__wait` refuses until taken - \
         is taken by you with `tasks__update` `owner: \"orchestrator\"` before you ask and \
         record it",
        "Acknowledge and snooze are the user's own acts on the board",
    ] {
        assert!(
            DEFAULT_ORCHESTRATOR_CHARTER.contains(clause),
            "the orchestrator charter does not keep the user-decision mint with the orchestrator: {clause}",
        );
    }
}

/// The review rounds belong to the thread, so the charter keeps only
/// the anchor's own read: the reviewed SHA is read once, with the
/// ledger closed. The shared-object read and the detached mutation
/// pass live in the review skill, which pins them itself.
#[test]
fn the_charter_scopes_reviewers_away_from_the_live_worktree() {
    for clause in ["The anchor is one read at the reviewed SHA", "with the ledger closed"] {
        assert!(
            DEFAULT_ORCHESTRATOR_CHARTER.contains(clause),
            "the charter keeps the anchor's own read: {clause}",
        );
    }
    assert!(
        !DEFAULT_ORCHESTRATOR_CHARTER.contains("Reviewers read the pushed branch"),
        "the old pushed-branch read must not come back beside the local head",
    );
}

/// A finding is a claim about the reviewed head. The orchestrator
/// anchors it by pointing at the code, and the thread contests one it
/// cannot reproduce; the judge rules the dispute, and only an
/// unrulable one reaches the orchestrator.
#[test]
fn the_charter_verifies_a_finding_against_the_branch() {
    for clause in [
        "A finding the orchestrator cannot point at returns the cut to its plan",
        "A finding the thread cannot reproduce is contested with the finding's anchor \
         quoted",
        "the judge rules it; only an unrulable dispute reaches the orchestrator",
    ] {
        assert!(
            DEFAULT_ORCHESTRATOR_CHARTER.contains(clause),
            "the charter does not verify a finding before sending it: {clause}",
        );
    }
}

/// A queued message can die with the thread's session, so the
/// review step re-sends its list after a restart and the health
/// check proves the new session actually holds it - never by the
/// earlier `sent`, which reported only the queue's receipt.
#[test]
fn the_charter_resends_after_a_thread_restart() {
    for clause in [
        "A message still queued to a thread when its session restarted can be gone",
        "re-send it and confirm it landed by a distinctive phrase in the thread's transcript \
         or by its answer",
        "never by the earlier `sent`",
    ] {
        assert!(
            DEFAULT_ORCHESTRATOR_CHARTER.contains(clause),
            "the orchestrator charter does not resend after a thread restart: {clause}",
        );
    }
}

/// A commit subject, a PR body and an agent's report are claims;
/// the pushed commit is the object. Pinned at the merge gate so a
/// report true only of a working tree cannot read as done.
#[test]
fn the_charter_checks_the_object_not_the_report() {
    for clause in [
        "A commit subject, a PR body and an agent's report are claims",
        "before reporting a change as done off one, `git show <sha>:<path>` the thing and \
         quote it back",
        "the pushed commit is the object",
        "a report can be true of the working tree and false of the commit",
    ] {
        assert!(
            DEFAULT_ORCHESTRATOR_CHARTER.contains(clause),
            "the orchestrator charter does not check the object before reporting done: {clause}",
        );
    }
}

/// The merge queue is pulled from GitHub, not held only on the push
/// ping: an approved-and-green PR otherwise sits silently when a
/// ping is lost.
#[test]
fn the_charter_pulls_the_merge_queue_from_github() {
    for clause in [
        "a thread's local-head ping is a prompt, not the source of truth, and neither is a \
         \"PR #N ready\" one",
        "on every health check and resume",
        "pull `gh pr list --state open` and `gh pr checks <N>` and reconcile them against \
         the loops you ran",
        "an approved-and-green PR otherwise sits silently when a ping is lost",
        "(on each wake)",
        "plus `gh pr list --state open` and `gh pr checks <N>` for the merge queue - pull \
         both rather than waiting on a ping",
    ] {
        assert!(
            DEFAULT_ORCHESTRATOR_CHARTER.contains(clause),
            "the orchestrator charter does not pull the merge queue from GitHub: {clause}",
        );
    }
}

/// The GitHub API limit is 5,000 requests an hour per user and every
/// session and subagent shares it, so a 403 can hit while git still works.
/// The health check carries the stop, the reset timestamp and the wake.
#[test]
fn orchestrator_charter_carries_the_github_rate_limit_rule() {
    let paragraph = DEFAULT_ORCHESTRATOR_CHARTER
        .split_once("Periodic health check (on each wake):")
        .and_then(|(_, after)| after.split_once("\n\n"))
        .map(|(paragraph, _)| paragraph)
        .expect("the periodic health check paragraph is present");
    for clause in [
        "The GitHub API limit is 5,000 requests an hour per user, and every session and \
         subagent on the machine shares it",
        "On a 403 stop calling `gh`",
        "trust the reset timestamp `gh api rate_limit --jq '.resources.core.reset'` reports",
        "schedule a report-only `cron__create` one-shot (`run_once_at`) for at or just after \
         that reset time",
    ] {
        assert!(
            paragraph.contains(clause),
            "the orchestrator charter's periodic health check does not carry the GitHub \
             rate-limit rule: {clause}",
        );
    }
}

/// The always-kick rule carries the one kept-branch exception: after a
/// despawn that kept the branch, spawn without a kick so the reset can run.
#[test]
fn orchestrator_charter_carries_the_kept_branch_kick_exception() {
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "After a despawn that kept `worktree-<label>`, spawn without a `kick`, run the \
             kept-branch reset and check in `agents__spawn` before the new session commits, then \
             send the kick naming the old tip"
        ),
        "the orchestrator charter drops the kept-branch kick exception",
    );
}

/// A turn that ends on stated intent schedules nothing, so making a
/// thread the trigger for a timed or external condition leaves both
/// sides idle. The report-only one-shot and the ban on one that
/// performs the action itself are pinned with it, because either
/// alone reads as a licence to schedule the work twice.
#[test]
fn the_charter_forbids_making_a_thread_a_trigger() {
    for clause in [
        "Never make a thread the trigger for a timed or external condition",
        "A turn that ends on stated intent schedules nothing",
        "forge can wake a thread through a cron or a subscription it set, but not on intent",
        "leaves both sides idle",
        "schedule a report-only `cron__create` one-shot (`run_once_at`)",
        "Never schedule a one-shot that performs the action itself",
        "it races the real trigger and can double a review round or a spend",
    ] {
        assert!(
            DEFAULT_ORCHESTRATOR_CHARTER.contains(clause),
            "the orchestrator charter does not forbid a thread as trigger: {clause}",
        );
    }
    assert!(
        !DEFAULT_ORCHESTRATOR_CHARTER.contains("A thread has no autonomous wake"),
        "the false absolute must not come back beside the correct wording",
    );
}

/// The charter is shipped text every orchestrator reads, so a blocked CLI tool
/// named here would send it to a surface its own launch denies. The
/// preamble is the other orchestrator-facing text and carries the same test in
/// its own file.
#[test]
fn the_orchestrator_charter_names_no_blocked_cli_tool() {
    for tool in [
        "CronCreate",
        "CronDelete",
        "CronList",
        "TaskCreate",
        "TaskGet",
        "TaskList",
        "TaskUpdate",
        "SendMessage",
        "ListAgents",
        "Workflow",
        "RemoteTrigger",
    ] {
        assert!(
            !DEFAULT_ORCHESTRATOR_CHARTER.contains(tool),
            "the orchestrator charter must not name the blocked CLI tool {tool}",
        );
    }
}

/// The token test above checks absence only; these pin the decided
/// purpose-based despawn wording against silent softening in either
/// direction: a thread stays live until every PR its cut produced merges
/// or closes, and a stage thread closes at absorption only when it produced
/// no PR still open.
#[test]
fn orchestrator_charter_carries_the_despawn_trigger() {
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains("despawn at the chain node"),
        "the chain-node despawn rule stays: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains("NOT when the last downstream PR closes"),
        "the despawn point is the chain node, not the last PR: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains("only when the next stage needs the context back"),
        "chain despawn closes at absorption; re-spawn waits for the next stage: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER
            .contains("only once the purpose you spawned it for is finished"),
        "the despawn waits for the purpose it was spawned for to be finished: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "The worked example is the hub-modules thread rclone-sftp-options: a thread \
             working in one project that also opened a PR in another repository - its project \
             PR #470 merged and its rows were completed while its upstream rclone PR #10683 \
             stayed open, and the thread should have stayed live until that PR merged or \
             closed."
        ),
        "the full worked-example sentence names the project, its merged PR and its open upstream \
         PR: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "A live thread with an unfinished purpose is not a despawn candidate whether or not it holds a row"
        ),
        "an unfinished-purpose thread is never a despawn candidate, row or no row: \
         {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    for (clause, why) in [
        (
            "A stage thread's purpose is the stage: it is finished at absorption when the \
             thread produced no PR still open",
            "the stage thread's purpose and its absorption endpoint",
        ),
        (
            "get despawned only once the purpose they were spawned for is finished",
            "task-scoped threads are despawned only once their purpose is finished",
        ),
        (
            "a thread with an unfinished purpose (for example, a PR from its cut still open, \
             or a long-running thread) is expected to stay live",
            "an unfinished-purpose thread stays live in the board section",
        ),
        (
            "if its purpose is finished, despawn it; unless the cut closes, while its purpose \
             is unfinished, never read that mark as a despawn signal",
            "the unaccounted mark is not a despawn signal while purpose is unfinished",
        ),
        (
            "while a thread that itself opened or submitted a PR stays live until every PR it \
             produced is merged or closed, unless the cut closes - refused or abandoned, which \
             releases its thread even while a PR is open.",
            "the stage thread's live period carries the cut-close carve-out",
        ),
        (
            "On success, despawn the ad-hoc thread via the handshake above only once the \
             purpose it was spawned for is finished",
            "the merge gate repeats the purpose endpoint",
        ),
        (
            "the thread itself holds a row it owns on a `tasks__wait` `kind: resource` wait \
             naming that open PR in `detail`, or stays live without a row",
            "the thread itself holds the row, or stays live without one",
        ),
        (
            "A resource wait on a PR in another repository is a hold, not a stall",
            "a resource wait on another repository's PR is a hold, not a stall",
        ),
        (
            "whenever a thread's hand-over did not name its existing PRs, ask it for that \
             list before you despawn it",
            "the hand-over's PR list is asked for before despawn",
        ),
        (
            "For a long-running thread - a loop, watcher, steward or long-lived reviewer - \
             the purpose ends only when the user ends it or says it is no longer wanted.",
            "the long-running list names the long-lived reviewer and its end",
        ),
        (
            "and that is not a long-running thread has finished its purpose at hand-over when \
             it has no cut with an open PR",
            "a non-PR, non-long-running thread finishes at hand-over with no open PR",
        ),
        (
            "a cut that closes - refused or abandoned - releases its thread even while one of \
             its PRs is still open",
            "a cut's close releases its thread even while a PR is still open",
        ),
    ] {
        assert!(
            DEFAULT_ORCHESTRATOR_CHARTER.contains(clause),
            "the orchestrator charter drops the purpose rule ({why}): {clause}",
        );
    }
    for retired in ["despawned or fed", "get despawned once they have delivered"] {
        assert!(
            !DEFAULT_ORCHESTRATOR_CHARTER.contains(retired),
            "the old despawn wording must not come back: {retired}",
        );
    }
    for (clause, why) in [
        (
            "not when its row completes or its project PR merges while another PR from the \
             same cut is still open",
            "the despawn waits for every PR the cut produced, not its first merge",
        ),
        (
            "For a cut, its purpose includes every PR it produced - the project PR (the hub \
             PR, the PR in this project's own repository) and any PR in another repository it \
             opened or submitted (an upstream or third-party PR) - merged or closed",
            "the despawn step names the project and another-repository PRs",
        ),
        (
            "The thread's hand-over names every PR its cut produced that already exists and which are still open;",
            "the hand-over's PR list is named at the despawn step",
        ),
        (
            "when the orchestrator opens the project PR after hand-over, it names that PR on the row and to the thread",
            "the orchestrator names the project PR it opens after hand-over",
        ),
        (
            "Closing a cut closes no PR: any open PR it produced stays open.",
            "closing a cut closes no PR",
        ),
        (
            "a thread waiting on an open PR holds a row it owns on a `tasks__wait` `kind: \
             resource` wait naming that PR in `detail` (which accounts for it) or stays live \
             without a row",
            "the invariant names the hold shapes for a thread waiting on an open PR",
        ),
        (
            "**The invariant that makes it worth reading: a live thread has a purpose still \
             unfinished, and a thread whose purpose is finished is despawned.** A live thread \
             with an unfinished purpose is not a despawn candidate whether or not it holds a \
             row, unless the cut closes",
            "the invariant's headline and its cut-close carve-out",
        ),
        (
            "unless the cut closes - refused or abandoned, which releases its thread even \
             while a PR is open",
            "the cut-close carve-out names the refusals and the release",
        ),
    ] {
        assert!(
            DEFAULT_ORCHESTRATOR_CHARTER.contains(clause),
            "the orchestrator charter drops the purpose rule ({why}): {clause}",
        );
    }
}

/// The wind-down used to tell orchestrators to have the thread reset its
/// worktree to main and drop its branch; measured 2026-10-17, a
/// thread seat's permission engine refuses that reset, and the
/// despawn reaped the branch and closed clean without it. Pinned so
/// the refusable step does not come back, and the honest half - the
/// tree clean, the reap the despawn's - does not drift away either.
#[test]
fn orchestrator_charter_wind_down_leaves_the_reap_to_the_despawn() {
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains("leave its worktree clean"),
        "the honest cleanup instruction is pinned: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "a push carries only a reviewed SHA, so an unreviewed branch stays local - never \
             push an unreviewed commit to get past the check"
        ),
        "the wind-down never pushes an unreviewed commit: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains("the despawn reaps the worktree branch"),
        "the reap is the despawn's, not the thread's: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains("once its commits are reachable elsewhere"),
        "the reap's reachability bar is pinned: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains("names any it must keep"),
        "a kept branch is named, not silently left: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        !DEFAULT_ORCHESTRATOR_CHARTER.contains("reset to main"),
        "the refusable reset stays out of the wind-down: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "the despawn's dirty check counts unpushed commits, so a cut that ends before \
             its push is abandoned, not cleaned"
        ),
        "the wind-down's clean matches what the dirty check counts: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        !DEFAULT_ORCHESTRATOR_CHARTER.contains("commit and push what is in flight"),
        "the old unconditional wind-down push must not come back",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "A cut that ends before its push is closed by your deliberate abandon with the \
             force teardown: the worktree is reaped, the branch's unique commits are kept \
             and named in the tool's warning, and nothing reaches origin"
        ),
        "the local-only cut closes by deliberate abandon, its commits kept: \
         {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
}

/// A worktree is a live cut's tree, not a cache: removing one by hand to
/// reclaim disk loses its branch and forces a full rebuild. Pinned with
/// the reclaim's owner and the in-tree clean that survives a live thread.
#[test]
fn orchestrator_charter_never_prunes_a_worktree_by_hand() {
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER
            .contains("Never prune a thread's worktree by hand to reclaim disk"),
        "the rule's handle is pinned: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER
            .contains("a tree removed mid-cut loses its branch and forces a full rebuild"),
        "the reason a hand prune costs work is pinned: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "under disk pressure, have live threads clean their build targets inside their \
             own trees, and push only a reviewed SHA"
        ),
        "the reclaim that survives a live thread is pinned with what it cleans: \
         {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
}

/// The 2026-12-05 memory sweep promoted four learned rules into the
/// charter: a spawned thread is explained in the same turn, a direct
/// ask's session cost and the proceed-on-recommendation route, and the
/// two despawn hazards (a reaped cwd, gitignored deliverables). Pinned
/// here as fourteen clauses so a reword drops none of them silently.
#[test]
fn orchestrator_charter_carries_the_promoted_sweep_rules() {
    for (clause, why) in [
        (
            "**Say what you are spawning in the same turn** - its label, its one-line job \
             and what it will hand back",
            "a spawned thread is explained in the same turn",
        ),
        (
            "when the drive's nudge sends you to dispatch a ready row, say what is being \
             dispatched before it runs",
            "the drive's nudge is announced before it runs",
        ),
        (
            "**A direct ask parks the whole session**: crons, peer messages and thread \
             reports wait behind it",
            "a blocking ask's session cost is stated",
        ),
        (
            "While the waiting period runs, when a recommendation exists and other work can \
             proceed, put the ask on the board with its waiting period, proceed on the \
             recommendation, and report both",
            "the proceed-on-recommendation route is stated",
        ),
        (
            "**The despawn reaps more than git sees.**",
            "the gitignored-artifact hazard has its handle",
        ),
        (
            "read its `.gitignore` and copy the artifact directories out to a durable path",
            "the artifact copy before a despawn",
        ),
        (
            "counts uncommitted and untracked changes and unpushed commits, but not \
             gitignored files",
            "the dirty check's real count",
        ),
        (
            "or at the local HEAD when the repo resolves no origin default",
            "the no-origin fallback is named",
        ),
        (
            "so the branch name proves nothing about its lineage: before the thread runs a \
             pass, compare HEAD against the head the cut's board row records (its ledger \
             head), or the thread's last reported head, or `origin/worktree-<label>` when \
             it was pushed",
            "the respawn's real check names the artifact HEAD is compared against",
        ),
        ("Keep your own cwd outside every thread's tree", "the preventive cwd rule has its handle"),
        (
            "Run orchestrator sessions from the main checkout and read another tree by \
             absolute path",
            "the main-checkout rule is pinned",
        ),
        (
            "check the first Bash call's exit; on that error, switch to `terminal__run` with \
             an absolute cwd, ask the user to restart the orchestrator session",
            "the reaped-cwd recovery is pinned",
        ),
        (
            "do not dispatch subagents that need Bash until the fresh session is up",
            "the dispatch hold after a reaped cwd",
        ),
        (
            "so put a question to the user directly on your own schedule only when the \
             answer changes what this turn does and nothing else can run",
            "the blocking condition is pinned",
        ),
    ] {
        assert!(
            DEFAULT_ORCHESTRATOR_CHARTER.contains(clause),
            "the orchestrator charter drops '{clause}' ({why})",
        );
    }
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "Once a user wait's waiting period has passed (its `due` has run, parked or not, \
             snoozed or not) and the ask is still unanswered, its default runs - `escalate` \
             and `reask` make the direct ask owed, and `expire` ends the row canceled - and \
             when the drive names an acknowledgement as forgotten the direct ask is owed the \
             same way",
        ),
        "the waiting-period exception to the direct-ask session cost is pinned",
    );
    assert!(
        !DEFAULT_ORCHESTRATOR_CHARTER
            .contains("and nothing else can run. When a recommendation exists"),
        "the direct-ask rule no longer reads as unconditional-only: the exception now sits \
         between it and the proceed-on-recommendation route",
    );
    assert!(
        !DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "raise one only when the answer changes what this turn does and nothing else can \
             run"
        ),
        "the old schedule-only direct-ask rule must not come back",
    );
}

/// **The user presses the merge.** The orchestrator prepares it; only
/// a push-and-merge override the user granted lets it merge alone, and
/// a thread never merges.
#[test]
fn the_orchestrator_charter_keeps_the_user_press_rule() {
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "The user presses the merge by default; only a push-and-merge override the \
             user granted lets the orchestrator merge alone"
        ),
        "the user's press is the merge gate: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains("A thread never merges"),
        "a thread never merges: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
}

/// **The router and the workflows are named at the step that runs
/// them**, so a fresh install's orchestrator can find its chain.
#[test]
fn the_orchestrator_charter_names_the_router_and_workflows() {
    for workflow in
        ["forge-router", "forge-orchestrate", "forge-thread", "forge-build", "forge-review"]
    {
        assert!(
            DEFAULT_ORCHESTRATOR_CHARTER.contains(workflow),
            "the charter names {workflow}: {DEFAULT_ORCHESTRATOR_CHARTER}",
        );
    }
}

/// The charter names the skills that work the cut: the anchor and merge
/// lines name `forge-anchor` and `forge-land`.
#[test]
fn the_orchestrator_charter_names_the_board_sweep_anchor_and_land_skills() {
    for skill in ["forge-anchor", "forge-land"] {
        assert!(
            DEFAULT_ORCHESTRATOR_CHARTER.contains(skill),
            "the charter names {skill}: {DEFAULT_ORCHESTRATOR_CHARTER}",
        );
    }
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains("Anchor the reviewed head with `forge-anchor`"),
        "the anchor step names forge-anchor",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains("Merge with `forge-land`"),
        "the merge step names forge-land",
    );
}

/// The attention rule is the orchestrator's posture toward the user, and
/// both halves read as the opposite of themselves when softened: the
/// shapes become "ask when unsure", and the spec half becomes a check-in.
/// Pinned so a later edit cannot unship either silently.
#[test]
fn orchestrator_charter_carries_the_attention_rule() {
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "Nothing waits on the user except a hold the user \
             explicitly asked for"
        ),
        "the rule's opening is pinned",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER
            .contains("a review they should give when they return (the board's user wait)"),
        "the at-convenience review is pinned beside the hold",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "the decision model, peer opinions and your own review already spent - something \
             still genuinely ambiguous"
        ),
        "shape (c)'s channels and its bar are pinned together",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains("A spec that exists is followed without check-ins"),
        "the spec half is pinned",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains("never parked on the user"),
        "the new-work half is pinned",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "A long-lived thread is a standing commitment of the user's attention rather \
             than a step of work, so raise it with the user rather than deciding it yourself"
        ),
        "the long-lived-thread clause is pinned whole, its call included",
    );
}

/// A thread's work stays with it and it asks its own questions in its own
/// chat; the orchestrator's lane is intake, dispatch, answers to its threads
/// and the merge or finalization gate, and one that re-asks or relays a
/// thread's question splits one answer across two conversations (measured
/// 2026-12-10). The lanes and the pre-ask check are pinned so a reword
/// cannot unship either.
#[test]
fn orchestrator_charter_keeps_a_threads_own_question_in_its_own_chat() {
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "your lane is intake, dispatch, answering your threads, read-only triage, and the \
             merge or finalization gate; a thread's work - its cut's design asks, its reviews, \
             its approval asks, a look included, its outward writes - stays with the thread, \
             and it asks its own questions in its own chat, so never re-ask or relay one in \
             yours"
        ),
        "the lanes and the thread's own chat are pinned: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "Your chat is where a project-level decision that changes what the whole team \
             does next is put to the user, and a thread's own question reaches it only \
             when that thread has no channel at all"
        ),
        "the orchestrator's own scope is pinned beside it: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "Before you put a question to the user, check whether a live thread already has \
             it: if so, leave it there"
        ),
        "the pre-ask check is pinned: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
}

/// The charter is the only shipped text telling an orchestrator how to maintain
/// the task list, and the only task surface forge ships is `tasks__*`
/// over forge's own store. Guidance written against the CLI's tools
/// names fields no tool offers, and sends every orchestrator to a tool its
/// session is denied.
#[test]
fn orchestrator_charter_maintains_the_task_list_through_forge_s_own_tools() {
    // The whole family the board is worked through: the orchestrator cuts and
    // dispatches, threads claim and wait, and the list is read.
    for tool in [
        "tasks__create",
        "tasks__update",
        "tasks__delete",
        "tasks__claim",
        "tasks__wait",
        "tasks__list",
    ] {
        assert!(
            DEFAULT_ORCHESTRATOR_CHARTER.contains(tool),
            "the charter maintains the list through {tool}: {DEFAULT_ORCHESTRATOR_CHARTER}",
        );
    }
    // Case-insensitively: the CLI spells its removal status lowercase
    // `deleted`, and an orchestrator reading it as a state here would go looking
    // for it in `tasks__update`. The landed-row rule legitimately uses
    // the verb - "is deleted in the same pass", `tasks__delete` named
    // in the same clause - so the ban is the status spelling: the
    // backticked form, the word named as a status, or stated as a value
    // ("status: deleted", "set to deleted").
    for spelling in
        ["`deleted`", "deleted status", "status deleted", "status: deleted", "to deleted"]
    {
        assert!(
            !DEFAULT_ORCHESTRATOR_CHARTER.to_lowercase().contains(spelling),
            "the charter names `deleted` as a status ({spelling}): {DEFAULT_ORCHESTRATOR_CHARTER}",
        );
    }
}

/// #2831: the charter is where dispatch is decided, and pending is the
/// board's Backlog. A ready row is a candidate, not a queued start, and
/// the row is kept out of the sweep by ownership - the door the old text
/// left out, and what made "backlog these rows" read as dispatched.
#[test]
fn orchestrator_charter_carries_the_backlog_rule() {
    for clause in [
        "a ready row is a dispatch candidate, not work already queued to start",
        "Dispatch is your act: keep the row owned (the drive speaks about unowned work) \
         to set it aside",
    ] {
        assert!(
            DEFAULT_ORCHESTRATOR_CHARTER.contains(clause),
            "the charter owes the backlog rule ({clause}): {DEFAULT_ORCHESTRATOR_CHARTER}",
        );
    }
}

/// #1494: the parallelism rule reads the project's own `max_threads`
/// rather than a figure in the prose, and a slot held below the cap
/// is held by a guardrail the orchestrator names.
#[test]
fn orchestrator_charter_derives_parallelism_from_the_project_cap() {
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains("`max_threads`"),
        "the fill-the-cap rule names the project's own key: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains("agents__capacity"),
        "the rule points at the tool that reports the cap: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER
            .contains("Hold a slot back only when a guardrail above blocks the next piece, and say plainly which one"),
        "a slot held below the cap is held by a named guardrail: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        !DEFAULT_ORCHESTRATOR_CHARTER.contains("2-3"),
        "no fixed thread figure in the prose - the cap is the config's: \
         {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
}

/// The guardrails say what an orchestrator serializes; this rule says what a
/// orchestrator must NOT - a read-only stage queued behind a write idles for
/// the whole write and reads as waiting rather than blocked. The
/// one-question test is pinned with its verdict, since the verdict is
/// what stops a cautious orchestrator from holding a whole chain.
#[test]
fn orchestrator_charter_carries_the_serialize_the_write_rule() {
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains("**Serialize the write, not the read.**"),
        "the rule's handle is pinned: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains("ask which of its next stages touches shared state"),
        "the test before a HOLD is pinned: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "if I start this now, what does it touch? If nothing shared, it starts now, \
             whatever the merge order"
        ),
        "the test question and its verdict are pinned together: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
}

/// The gate is independent review lenses, not the orchestrator's own read of
/// the diff - pinned with the fresh-install guard, so the sentence can
/// never read as a mandate for tooling that is not there.
#[test]
fn orchestrator_charter_carries_the_merge_gate_lens_rule() {
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains("The merge gate is not met by a solo diff-read"),
        "the rule's handle is pinned: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER
            .contains("independent review lenses where they exist are what satisfies it"),
        "the lenses and their condition are pinned: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER
            .contains("Nothing here mandates tooling a fresh install does not have"),
        "the fresh-install guard is pinned: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains("A round is not clean until every"),
        "a partial round is never clean: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "not a clean round, because the one still running is the one that has not spoken"
        ),
        "a clean return does not stand for the round: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains("never merge on the first one back"),
        "the merge waits for the last review, not the first: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
}

/// A false claim of coverage survives author review because the diff
/// cannot contradict a sentence, so one lens reads the prose. Pinned
/// with what it reads, what it fails, and the phrases that hide a claim
/// with nothing behind it.
#[test]
fn orchestrator_charter_carries_the_prose_audit_lens() {
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER
            .contains("Every review round gets one lens that audits the prose, not the code"),
        "the lens, its every-round duty and its subject are pinned: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "reads the PR body, the commit messages and the spec against what the work \
             actually does"
        ),
        "what the lens reads is pinned: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "fails any claim of coverage, a passing gate, a failure mode or a known gap \
             with no evidence behind it"
        ),
        "the claim classes it fails are pinned: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "\"covered by tests\", \"cannot happen\", \"unchanged behaviour\" and \"known \
             limitation\" are the highest-risk phrases"
        ),
        "the highest-risk phrases are pinned: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains("one of them reading the prose, not the code"),
        "the roster names the prose lens at the fan-out: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
}

/// Two workflows fire per push and their ids sit adjacent in no stable
/// order, so a verdict is only checkable when it names its workflow.
/// Pinned at the merge gate and the health check, where an orchestrator reports.
#[test]
fn orchestrator_charter_quotes_the_workflow_beside_a_verdict() {
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains("Quote the workflow name beside every verdict"),
        "the rule's handle is pinned: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER
            .contains("read the job list off the run whose workflow is the one you are claiming"),
        "the job list is read off the claimed workflow: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains("one workflow's green is not another's"),
        "the adjacent-workflow confusion is pinned: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains("quote each run's workflow name with its verdict"),
        "the health check repeats the rule where an orchestrator reconciles: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
}

/// A permission decision belongs to the conversation that raised it, so
/// an orchestrator relaying the user's go-ahead cannot clear a thread's gated
/// action. Pinned at the merge step, where the orchestrator is most likely to
/// pass one on.
#[test]
fn orchestrator_charter_carries_the_relayed_approval_rule() {
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains("a relayed approval is not an approval"),
        "the rule's handle is pinned: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "a thread's gated action needs the user's word in that thread's own \
             conversation, not the orchestrator's relay of it"
        ),
        "the seat that needs the word is pinned: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains("have the user paste it into that thread's chat"),
        "the route reconciling the rule with 'the user talks to you as the project's proxy' \
         is pinned: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
}

/// Two PRs each green on its own base merged in sequence composed red
/// on main (measured 2026-08, again 2026-10-17, from a branch that
/// predated the other's merge), so the merge-gate bullet carries the
/// moved-main rule: origin/main merged in before the final gate, and
/// main's CI read after the merge. Pinned with both halves, because
/// either alone reads as a caveat with no action.
#[test]
fn orchestrator_charter_carries_the_composed_main_rule() {
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER
            .contains("A branch green on its own base can compose red on a moved main"),
        "the composed-red fact is pinned: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "the thread's merge of origin/main into the local branch is itself a head \
             change - commit the merge on the local branch, delta read at the merged \
             head, then push"
        ),
        "the merge, its commit, its delta read and its push order are pinned: \
         {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains("after the PR merges main's CI is the only truth"),
        "the post-merge read is pinned: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
}

/// `gh pr merge --delete-branch` on a branch checked out in a locked
/// thread worktree deletes that worktree's admin dir and half its files
/// while only warning that it could not remove the tree, so the merge
/// gate merges without the flag and leaves the branch to the despawn.
#[test]
fn orchestrator_charter_merges_without_deleting_a_threads_branch() {
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains("merge it (e.g. `gh pr merge #N`)"),
        "the merge example the rule hangs off is pinned: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER
            .contains("Never pass `--delete-branch` while any worktree has the branch checked out"),
        "the flag and the checkout that forbids it are pinned: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "a locked thread worktree can lose its admin dir and half its files, with only \
             a warning that the tree could not be removed"
        ),
        "the damage and its silent warning are pinned: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "merge without the flag, let the thread wind down and despawn (which reaps the \
             worktree and its `worktree-<label>` branch once its commits are reachable \
             elsewhere), and delete the PR branch after"
        ),
        "the safe path names the despawn's branch apart from the PR branch: \
         {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
}

/// Forge mints `worktree-<label>` for a thread by default, but a
/// thread may switch away from it: the merge gate must not read the
/// worktree's branch as the PR's head, because a fix pushed to the
/// wrong branch is silently absent after a squash merge.
#[test]
fn orchestrator_charter_keeps_a_pr_head_apart_from_the_worktree_branch() {
    for (token, why) in [
        (
            "A thread's PR head branch need not be its worktree's `worktree-<label>` branch",
            "the default branch is not necessarily the PR's head",
        ),
        (
            "forge mints that branch by default, but a thread may switch away",
            "the default and the switch that departs from it",
        ),
        (
            "a squash merge takes the thread's last head with the fix silently absent",
            "what the merge then loses",
        ),
        (
            "gh pr view <N> --json headRefName",
            "read the head branch off the PR before pushing to it",
        ),
        (
            "git show <merge-sha>:<path>",
            "verify the merged content, not just that the merge succeeded",
        ),
    ] {
        assert!(
            DEFAULT_ORCHESTRATOR_CHARTER.contains(token),
            "bundled orchestrator charter drops '{token}' ({why})"
        );
    }
}

/// A recreated thread tree can sit a day behind origin/main with a clean
/// `git status`, because status answers "uncommitted changes", not
/// "current". The re-spawn sentence carries the lineage check.
#[test]
fn the_charter_checks_a_respawned_worktrees_lineage() {
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains("pass its charter again - `charter` is required"),
        "the re-spawn sentence the rule hangs off is pinned: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "`agents__list` with `include_charter: true` reports the listed thread's spawn-time \
             copy (not the stored record once `agents__update` has revised it - that text is \
             the update call's `charter` argument in the transcript that ran it; a despawned \
             thread is not listed)"
        ),
        "the re-spawn sentence states which charter copy the list reports: \
         {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "before trusting a resumed or recreated thread worktree, check `git -C \
             <worktree> merge-base --is-ancestor origin/main HEAD` after a fetch"
        ),
        "the lineage check and the fetch it is only true after are pinned: \
         {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER
            .contains("a clean `git status` answers \"uncommitted changes\", not \"current\""),
        "the wrong question a clean status answers is pinned: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains("a recreated tree can sit on a stale lineage"),
        "the condition the check catches is pinned: {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "If the check fails, point the thread at a branch at origin/main (never a rebase \
             of the old lineage) once both lineages are preserved - a backup ref push only \
             (`refs/backup/<label>`), named as preservation, never a branch that \
             could be PR'd - before it runs any passes"
        ),
        "the recovery from a stale tree preserves both lineages without a PR branch: \
         {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "A `resume_session` re-spawn re-attaches a kept `worktree-<label>`; a spawn \
             without `resume_session` resets it to `origin/<current-branch>` when it \
             resolves, else local HEAD (the kept-branch reset and check in `agents__spawn`) \
             - so a kept branch's ref is not proof of its commits either."
        ),
        "the kept-branch fresh-spawn reset is pinned beside the lineage check: \
         {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "cuts it fresh from `origin/<default-branch>` when the branch is gone (or at the \
             local HEAD when the repo resolves no origin default)"
        ),
        "the branch-gone recreate base is pinned beside the lineage check: \
         {DEFAULT_ORCHESTRATOR_CHARTER}",
    );
}

/// #3395: the two delegation seams the Boundaries under-specified. An
/// orchestrator's own work is intake, dispatch, the board, read-only
/// triage, the anchor and the prepared merge; any live service mutation
/// is implementation and goes to a thread with its evidence, however
/// small, and any substantive research, evaluation or planning is a cut
/// like any other work. The one inline licence, a quick bounded lookup,
/// is bounded so it cannot widen back over a live service mutation or an
/// evaluation, and the orchestrator's own local bookkeeping - board rows,
/// crons, plan and handoff files - stays its own. Every surface that
/// restates the rule carries the same scope and the live-mutation
/// thread's shape, so the old unqualified reading cannot return silently.
#[test]
fn the_charter_delegates_live_mutations_and_substantive_evaluation() {
    for (clause, why) in [
        (
            "you OWN intake, dispatch, the board, read-only triage - a quick bounded lookup - \
             the anchor and the prepared merge",
            "the bounded lane of the orchestrator's own work",
        ),
        (
            "NO live service mutation - a change to a service the project runs: its live \
             config, a write through its API, a database mutation, a deploy beyond your push \
             of the reviewed SHA",
            "the live-service class is defined by what it covers",
        ),
        (
            "The thread does those, including every fix you send it, and a live service \
             mutation goes to it with its evidence - the target, its current state and the \
             intended change - even when it is a single line",
            "a live mutation is delegated with its evidence, however small",
        ),
        (
            "A live-mutation thread is report-shaped: no branch, no review round and no \
             merge; it applies the change, verifies the result, and hands back what changed \
             and its evidence, and you close its row on that report",
            "the live-mutation thread has a stated shape and ending",
        ),
        (
            "A QUICK bounded lookup - one page, one command - may stay inline as read-only \
             triage",
            "the quick bounded lookup is the one inline exception",
        ),
        (
            "any substantive research, evaluation or planning - reading a corpus, sustained \
             hardware measurement, sizing capacity, producing a plan beyond the brief - is a \
             cut for a thread like any other work",
            "substantive research, evaluation or planning is a cut, and the brief is not \
             swept in",
        ),
        (
            "Trivial work - read-only or purely local: your own board rows, crons, plan and \
             handoff files - stays yours, and is never a live service mutation or a \
             substantive evaluation",
            "the trivial licence is defined, owned and bounded",
        ),
    ] {
        assert!(
            DEFAULT_ORCHESTRATOR_CHARTER.contains(clause),
            "the orchestrator charter does not delegate live mutations and substantive \
             evaluation ({why}): {clause}",
        );
    }
    // The CORE PRINCIPLE, the default-loop opener, the anti-pattern and
    // the spawn instruction carry the same scoped rule and the
    // live-mutation thread's shape, so a reword that drops one fails here.
    for (clause, why) in [
        (
            "Less is more: own intake, dispatch, the board, read-only triage - a quick bounded \
             lookup - the anchor and the prepared merge",
            "the core principle carries the same bounded lane",
        ),
        (
            "a live service mutation, however small, is implementation too",
            "the core principle scopes the mutation seam",
        ),
        (
            "leave any substantive research, evaluation or planning to a thread",
            "the core principle names the evaluation seam",
        ),
        (
            "and for ANY live service mutation, however small, or any substantive research, \
             evaluation or planning",
            "the default loop opens a thread for both seams",
        ),
        (
            "a live service mutation or a substantive evaluation counts as the work",
            "the anti-pattern names both delegated classes",
        ),
        (
            "Over-spawning for a 30-second thing the Boundaries keep inline - a quick bounded \
             lookup",
            "the 30-second anti-pattern defers to the one inline licence",
        ),
        (
            "A live-mutation thread's charter instead names the operation, its target, the \
             evidence it hands back and the approval the change needs, in place of the \
             implement-a-plan mission's build and review chain, its local commit and head, \
             and its reviewer subagents - it has no cut and no stage skill",
            "the spawn instruction names the live-mutation thread's charter shape and what \
             it replaces",
        ),
    ] {
        assert!(
            DEFAULT_ORCHESTRATOR_CHARTER.contains(clause),
            "the orchestrator charter states the delegation seams inconsistently ({why}): \
             {clause}",
        );
    }
}

/// The zero-waits standing goal ships beside the board sweep, with the
/// accountability rule it carries: the waiting set is the orchestrator's work
/// queue, an unparked user ask is re-surfaced while its waiting period runs
/// and past it the holding seat asks the user directly, a look carries no
/// recommendation, and a blocked row is never a parking spot.
#[test]
fn the_charter_carries_the_zero_waits_goal() {
    for (clause, why) in [
        (
            "**The standing goal is a board with zero rows waiting on you and zero rows \
             waiting on the user - the board always moves.**",
            "the standing goal in the user's words",
        ),
        (
            "Zero means no wait sits unattended",
            "the goal's meaning: an owed ask or look is expected, not an unattended wait",
        ),
        (
            "a hand-over wait is expected while its cut is open",
            "the expected open wait the zero-rows goal must not read as unattended",
        ),
        (
            "answers every unparked orchestrator answer wait",
            "an orchestrator answer wait is answered",
        ),
        (
            "advances every unparked dependency and resource wait",
            "the waiting set is the work queue",
        ),
        (
            "holds every hand-over wait to its cut's merge or close",
            "a hand-over wait is held, not answered",
        ),
        (
            "re-surfaces every unparked, unsnoozed user ask while its waiting period runs",
            "an unparked user ask is re-surfaced",
        ),
        (
            "An ask on the user carries a one-word recommendation in its `detail` when one \
             exists, a `due` and a non-approve `default`",
            "the user ask's shape",
        ),
        (
            "a look carries the `due` and default and no recommendation",
            "a look carries a deadline but no recommendation",
        ),
        (
            "a parked user ask stays exempt only until its `due` passes, never past it; a \
             parked look stays exempt past its due and never runs a default; an unparked \
             look's due default still runs (`escalate`/`reask` send the orchestrator a \
             message and spend or re-arm the deadline; `expire` cancels the row) but the \
             look never becomes a due-initiated direct ask and keeps its own approve/send-back \
             path; a snoozed look is not named in the drive's nudge and no thread is nudged \
             for it while its snooze holds",
            "the parked exemption ends at its due and the look's defaults and snoozed rule \
             are stated",
        ),
        (
            "A re-surface is `tasks__raise` on the row - never a report line alone - and \
             every open ask stays on its own board row; once the waiting period has passed \
             (its `due` has run, parked or not, snoozed or not) with a default of `escalate` \
             or `reask`, or the drive names an acknowledgement as forgotten, the seat \
             holding the row puts the question to the user directly with `AskUserQuestion` \
             (the row's question and its options); the holding seat records an ask's answer with \
             `tasks__answer` - you on a row you hold; a thread holding the row asks directly, \
             records the answer on the row itself with `tasks__answer`, and messages you the \
             outcome with `agents__send_message`, and you record nothing for an ask on a row \
             a thread holds. A look stays yours to attest: the seat holding a look shows \
             the proof in the chat as screenshots or measured evidence - never a \
             `documents__hand_off` reviewable card or a `browser_hand_off` - and puts it \
             to the user directly with `AskUserQuestion` (approve or send back). A thread \
             holding a look does so itself in its own chat, then messages the outcome to \
             you; you record the user's approve with `tasks__approve` (a send-back updates \
             the row as before); the orchestrator holding a look shows the proof and asks \
             the user directly itself. Never re-ask a question a thread is putting or has \
             put to the user. An approve \
             is recorded with `tasks__approve`, and a send-back: \
             the row's existing detail with the user's words composed onto it, re-sent \
             whole (`tasks__get` first) as the row moves back to in_progress with \
             `tasks__update`, then the owner told to resume with `agents__send_message`",
            "the re-raise duty and the condition direct ask on the standing goal",
        ),
        (
            "or re-raise a user wait (an ask or a look) with `tasks__raise`; give a user ask \
             carrying no `due` one with `tasks__update` (for a parked ask, state `parked: \
             false` with the new `due`/`default` and park it again); and once a user ask's \
             waiting period has passed (its `due` has run, parked or not, snoozed or not) and \
             the ask is still unanswered, its default runs: on `escalate` or `reask`, or when \
             the drive names an acknowledgement as forgotten, the holding seat puts the \
             question to the user directly with \
             `AskUserQuestion` and records the answer on the row, and `expire` ends the row \
             canceled - you on a row \
             you hold, the holding thread on its own row with `tasks__answer` and the outcome \
             messaged to you with `agents__send_message`, while you record nothing for an ask \
             on a row a thread holds. A look stays yours to attest: the seat holding a \
             look shows the proof in the chat as screenshots or measured evidence - never \
             a `documents__hand_off` reviewable card or a `browser_hand_off` - and puts it \
             to the user directly with `AskUserQuestion` (approve or send back). A thread \
             holding a look does so itself in its own chat, then messages the outcome to \
             you; you record the user's approve with `tasks__approve` (a send-back updates \
             the row as before); the orchestrator holding a look shows the proof and asks \
             the user directly itself. Never re-ask a question a thread is putting or has \
             put to the user. A parked look \
             stays exempt \
             past its due and never \
             runs a default; an unparked look's due default still runs (`escalate`/`reask` \
             send the orchestrator a message and spend or re-arm the deadline; `expire` \
             cancels the row) but the look never becomes a due-initiated direct ask and keeps \
             its own approve/send-back path; a snoozed look is not named in the drive's nudge \
             and no thread is nudged for it while its snooze holds; a row whose holding \
             thread is gone - failed or despawned; a sleeping thread is nudged at its next \
             start and is not gone - or an ask on an unowned row - a row with no owner, never \
             a row that was never minted, which `tasks__wait` refuses until taken - is taken \
             by you with `tasks__update` `owner: \"orchestrator\"` before you ask and record \
             it; an approve is `tasks__approve`, a send-back: the row's existing detail \
             with the user's words composed onto it, re-sent whole (`tasks__get` first) as \
             the row moves back to in_progress with `tasks__update`, then the owner told to \
             resume with `agents__send_message`",
            "the sweep's decision door re-raises through the row",
        ),
        ("and the waits re-raised to the user.", "the sweep line reports the waits re-raised"),
        (
            "Every ask on the person other than a thread's four direct cases becomes a board \
             row waiting on the user the moment it arises - a choice, a fact, a disposition, a \
             lesson, or a manual step only they can perform such as running a release or \
             restarting forge; a manual step is a `clarification` whose question states the \
             step (record their answer with `tasks__answer` and complete the row) or a \
             `decision` with its options. A chat line or a handoff note is never where an ask \
             lives; a thread's four direct cases are put directly with `AskUserQuestion` in \
             its own chat, and every other ask lives on its board row.",
            "the mint-all-asks rule, manual steps included, with the thread's direct-case \
             carve-out",
        ),
        (
            "**The waiting period drives the board**: every user ask on any row - yours or a \
             thread's, which you put into waiting with `tasks__wait` - is minted as a board \
             row with its waiting period: its `due` (24h escalate by default), which stays on \
             the wait when parked. An ask that is not immediate is raised as a wait here - a \
             row waiting on the user is blocked on them, not annotated",
            "the waiting-period rule that drives the board",
        ),
        (
            "A hand-over wait shows its cut moving, never merely parked.",
            "a hand-over wait shows movement",
        ),
        (
            "**A thread holds exactly one row it is actively acting on**, its epic or a \
             single row, and moves only when that work can move; a blocked row is never a \
             parking spot.",
            "the accountability rule",
        ),
        (
            "When the user ask is not one of the thread's four direct cases - which it asks \
             directly in its own chat, not minted as board asks - the thread hands it to you, and you \
             mint it on the board row with its waiting period first - the thread's own row \
             included",
            "the thread hands a user ask over and the orchestrator mints every ask other than \
             the direct cases",
        ),
        (
            "A needed-now ask - the answer changes what this turn does and nothing else can \
             run - is minted first: on a row you hold you ask it directly at once and record \
             the answer with `tasks__answer`; on a thread's row you mint it and tell the \
             holding thread to ask it, and that thread asks directly at once, records the \
             answer itself with `tasks__answer`, and messages you the outcome with \
             `agents__send_message`",
            "a needed-now ask is minted first and asked directly by the row's holder",
        ),
        (
            "A row whose holding thread is gone - failed or despawned; a sleeping thread is \
             nudged at its next start and is not gone - or an ask on an unowned row - a row \
             with no owner, never a row that was never minted, which `tasks__wait` refuses \
             until taken - is taken by you with `tasks__update` `owner: \"orchestrator\"` \
             before you ask and record it",
            "the takeover rule defines a gone holder and an unowned row",
        ),
        (
            "every unparked, unsnoozed waiting row is answered, advanced or re-surfaced, and \
             every user ask past its waiting period (parked or not, snoozed or not) whose \
             default is `escalate` or `reask`, or whose acknowledgement the drive names as \
             forgotten, has its holding seat put the question to the user directly and record \
             the answer, never merely annotated; a hand-over wait is held only to its cut's \
             merge or close",
            "the drive's demand in the sweep paragraph",
        ),
        (
            "A thread whose row waits on your answer or on the user messages its orchestrator \
             with `agents__send_message` in the same turn rather than sitting idle - a waiting \
             state is never a resting state.",
            "the blocked thread reaches out rather than sitting",
        ),
    ] {
        assert!(
            DEFAULT_ORCHESTRATOR_CHARTER.contains(clause),
            "the charter does not carry the zero-waits goal ({why}): {clause}",
        );
    }
    assert!(
        !DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "It never speaks for a project whose only claim on you is a wait on the user"
        ),
        "the old exclusion is retired: a user wait is now the drive's to name",
    );
    assert!(
        !DEFAULT_ORCHESTRATOR_CHARTER.contains("a parked wait is left alone"),
        "the retired parked-wait exemption must not come back",
    );
    assert!(
        !DEFAULT_ORCHESTRATOR_CHARTER.contains("deadline default has run (escalate or reask)"),
        "the retired deadline-default trigger must not come back beside the waiting-period rule",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "record an answer you asked on the row - `tasks__answer` for an ask, `tasks__approve` \
             for an approve, a send-back: the row's existing detail with the user's words \
             composed onto it, re-sent whole (`tasks__get` first) as the row moves back to \
             in_progress with `tasks__update`, then the owner told to resume with \
             `agents__send_message`"
        ),
        "the direct-ask paragraph's send-back re-sends the whole detail",
    );
}

/// A cut's whole workflow is named in the charter, stage by stage: the
/// orchestrator's own acts and its never-acts, what the brief carries
/// and what it may not, the approval point in the thread, and the full
/// chain a feature or bugfix runs - with the report, research and
/// live-mutation shapes beside it. A charter that omits a stage is
/// invalid, so every clause is pinned and a reword drops none of them
/// silently.
#[test]
fn the_orchestrator_charter_carries_the_cut_workflow() {
    for (clause, why) in [
        (
            "On a cut's own work, your only acts are intake, the brief, dispatch, answering \
             and unblocking",
            "the orchestrator's own acts on a cut are enumerated",
        ),
        (
            "the anchor at the reviewed head, merge preparation and putting deferred items \
             to the user",
            "the act list's tail is pinned, not only its head",
        ),
        (
            "the thread owns the design and the code, and you never code, never decide the \
             design, never test",
            "the design and code belong to the thread, and the never-acts are stated",
        ),
        (
            "your board, schedule, incident and close duties are unchanged",
            "the acts list cannot be read as the orchestrator's whole job",
        ),
        (
            "NO running tests, and NO live service mutation",
            "the boundary matches the never-test rule at full strength",
        ),
        ("links the plan and its audit on the row", "the plan step links the plan and its audit"),
        (
            "where the plan is handed off as a reviewable document, the user's approval of \
             that document is the plan's approval",
            "a document hand-off's approval is the plan's approval",
        ),
        (
            "the ask in one paragraph, the acceptance criteria, the scope boundary, the \
             non-goals and the project's constraints",
            "the brief's contents are pinned",
        ),
        (
            "the brief carries no design decisions and no code, because the orchestrator does \
             not decide the design",
            "the brief's exclusions and their reason are pinned",
        ),
        (
            "`forge-writing-plans` -> `forge-plan-audit` -> the user approves the thread's \
             implementation plan IN THE THREAD",
            "the approval point is the thread's implementation plan, audited first",
        ),
        (
            "the thread readiness-audits the plan with `forge-plan-audit`",
            "the plan audit names its owner and its skill",
        ),
        (
            "`forge-brainstorming` (grill the user: concrete options, recommendations, edge \
             cases, UX)",
            "the brainstorm stage and what it grills are named",
        ),
        (
            "`forge-spec` (numbered acceptance criteria, the check that proves each, non-goals)",
            "the spec stage and its contents are named",
        ),
        (
            "`forge-build` (TDD where a test earns its place, file-disjoint subagents, targeted \
             checks, GPG commits)",
            "the build stage and its rules are named",
        ),
        ("`forge-review` (fresh adversarial lenses + judge)", "the review stage is named"),
        (
            "A bugfix runs the same chain: the reproduction is the brainstorm input and the \
             failing test is the spec's first criterion",
            "the bugfix's place in the chain is stated",
        ),
        (
            "A report or research cut names its researcher or sweep up front - \
             `forge-source-researcher` for source research, a sweep skill such as \
             `forge-board-sweep` for a sweep",
            "the report and research shapes name their worker",
        ),
        (
            "The charter names `forge-thread` as the cut's stage skill and repeats the chain \
             it runs",
            "the single stage skill and the whole chain are one instruction",
        ),
        (
            "A cut's spawn charter that omits a stage its track runs is invalid; the \
             thread's hand-over names the skills it ran, one line per stage, and names any \
             stage it skipped, and a skipped stage is a finding, not a shortcut",
            "an omitted stage is a finding with a named report surface, and live mutation is \
             scoped out by \"a cut's\"",
        ),
        (
            "the charter carries that record as the brainstorm input and still requires the \
             spec, the plan and the user's approval before any code",
            "an orchestrator-chat decision still requires the full chain",
        ),
        (
            "A reviewable spec, plan, report or design a THREAD writes lives under the project \
             documents directory",
            "the document's home is the project documents directory, not a worktree",
        ),
        (
            "the project documents directory the system prompt names: the THREAD writes it at \
             its absolute path under that directory as `<kind>/YYYY-MM-DD-<slug>.html`",
            "the system prompt's directory and the absolute write path are named",
        ),
        (
            "hands it off itself with `documents__hand_off` `reviewable: true` using the path \
             relative to that directory (the hand-off resolves cwd first, then the project \
             documents directory) and `reason`: what the person should do with it",
            "the thread places and hands off its own document by relative path, with the \
             required reason",
        ),
        (
            "a document under a configured `document_roots` entry is equally accepted",
            "a configured root stays an accepted home",
        ),
        (
            "where a project wants an extra root, add it to the project's `document_roots` \
             through the settings tools",
            "an extra root is added by the thread's own settings route",
        ),
        (
            "you present a thread's document only when the thread genuinely cannot reach the \
             documents directory",
            "the orchestrator is the fallback, not the default hander",
        ),
        (
            "'the file is in my worktree' is not that case",
            "a worktree file is not a reason to route the hand-off through the orchestrator",
        ),
    ] {
        assert!(
            DEFAULT_ORCHESTRATOR_CHARTER.contains(clause),
            "the orchestrator charter does not carry the cut workflow ({why}): {clause}",
        );
    }
}

/// **A dependency wait names a blocker set.** The shipped charter states
/// the plural shape the `tasks__wait` schema requires: one or more other
/// tasks, their ids in `on`.
#[test]
fn the_charter_states_the_blocker_set() {
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER
            .contains("`dependency` (one or more other tasks - name their ids in `on`)"),
        "the orchestrator charter states the blocker-set shape",
    );
}

/// The merge-gate bullet of the charter: a `- **` split leaves the bullet
/// starting `Merge gate**:`, so a clause pinned here cannot drift to another
/// bullet.
fn merge_gate_bullet() -> Option<&'static str> {
    DEFAULT_ORCHESTRATOR_CHARTER.split("\n- **").find(|bullet| bullet.starts_with("Merge gate**:"))
}

/// The 2027-01-02 memory sweep promoted two CI-triage rules into the
/// merge-gate bullet: a GitHub-hosted macOS job cancelled for runner
/// capacity never ran and is rerun with `--failed` once the run ends, and
/// a PR branch that conflicts with its base gets no workflow run at all.
/// The rule's clauses are pinned as verbatim fragments, not every sentence:
/// a dropped or reworded clause fails while the unpinned prose is free to
/// change.
#[test]
fn orchestrator_charter_tells_capacity_cancels_and_conflicts_from_code_failures() {
    let bullet = merge_gate_bullet().expect("the charter carries a Merge gate bullet");
    for (fragment, why) in [
        ("Before treating a red check as code", "a red check is read before it is treated as code"),
        (
            "`gh api --paginate --slurp repos/{owner}/{repo}/actions/runs/<run-id>/jobs`",
            "the paginated read that carries runner_name",
        ),
        (
            "the `started_at`/`completed_at` timings and the job's `check_run_url`",
            "the timing fields and the check-run id source",
        ),
        ("a check-run's annotation carries its message", "the read that carries the annotation"),
        (
            "`gh api repos/{owner}/{repo}/check-runs/<check-run-id>/annotations`",
            "the check-run annotations endpoint",
        ),
        (
            "a GitHub-hosted macOS job that sat about 15m02s in queue with an empty `runner_name`",
            "the capacity-cancel signature",
        ),
        (
            "The job was not acquired by Runner of type hosted even after multiple attempts",
            "the runner-acquisition annotation",
        ),
        ("`gh run rerun <run-id> --failed`", "the rerun command, failed jobs only"),
        (
            "the run-level rerun covers the cancelled jobs and keeps the succeeded ones",
            "the run-level rerun is used because it covers cancelled jobs and keeps successes",
        ),
        (
            "a single-job rerun while the run is in progress is refused",
            "the mid-run rerun constraint",
        ),
        (
            "rather than sending the thread back to fix code",
            "the capacity cancel is not a code failure",
        ),
        (
            "A PR branch that conflicts with its base gets no workflow run at all",
            "a conflicted branch gets no run",
        ),
        ("`gh pr checks` answers \"no checks reported\"", "the misleading no-checks answer"),
        ("`gh pr view <n> --json mergeable,mergeStateStatus`", "the conflict-state read"),
        ("CONFLICTING / DIRTY", "the conflict values"),
        (
            "or, after `git fetch origin`, `git merge-tree --write-tree <head> origin/main`",
            "the remote-tracking ref is fetched before the conflict probe",
        ),
        (
            "runs `git fetch origin` and merges `origin/main` into the branch",
            "the merge path fetches origin before merging it",
        ),
        ("`git merge-tree --write-tree <head> origin/main`", "the local conflict probe"),
        ("a GPG-signed commit", "the merge commit is signed"),
        ("send it to the thread", "the fix owner thread is the merger"),
        (
            "its push follows the project's push policy",
            "the new head's push follows the push policy",
        ),
        (
            "the forge-anchor leaf pushes exactly the reviewed SHA",
            "the anchor leaf owns the push of the reviewed SHA",
        ),
        ("needs CI", "the new head needs CI"),
        (
            "the user's look again and a fresh bounded read",
            "the new head gets the user's look again and a fresh bounded read",
        ),
        ("a re-merge when main moves again", "main moving again re-queues the merge"),
    ] {
        assert!(
            bullet.contains(fragment),
            "the orchestrator charter merge-gate bullet drops the rule fragment ({why}): {fragment}",
        );
    }
}
