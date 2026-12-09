//! The forge-authored skill assets, one constant per asset.
//!
//! The body each constant carries is the source of truth hard rule 28 names:
//! `handoff::SHIPPED_SKILLS` installs it, and the installed copy is compared
//! byte for byte. The three pre-existing bodies stay as `include_str!`
//! constants in `handoff.rs` because their pinning tests name those
//! constants.

/// The intake router: classifies an ask and names the workflow.
pub(crate) const FORGE_ROUTER: &str = include_str!("skills/forge-router/SKILL.md");

/// The orchestrator workflow: a project as its own seat.
pub(crate) const FORGE_ORCHESTRATE: &str = include_str!("skills/forge-orchestrate/SKILL.md");

/// The thread workflow: one line of work end to end.
pub(crate) const FORGE_THREAD: &str = include_str!("skills/forge-thread/SKILL.md");

/// The build workflow: one change built or debugged.
pub(crate) const FORGE_BUILD: &str = include_str!("skills/forge-build/SKILL.md");

/// The review workflow: adversarial verification of a change.
pub(crate) const FORGE_REVIEW: &str = include_str!("skills/forge-review/SKILL.md");

/// The intake brief and the cut row.
pub(crate) const FORGE_CUT_BRIEF: &str = include_str!("skills/forge-cut-brief/SKILL.md");

/// A thread's open, kick, wind-down and despawn.
pub(crate) const FORGE_THREAD_LIFECYCLE: &str =
    include_str!("skills/forge-thread-lifecycle/SKILL.md");

/// The board sweep.
pub(crate) const FORGE_BOARD_SWEEP: &str = include_str!("skills/forge-board-sweep/SKILL.md");

/// A package handed to another project's agent.
pub(crate) const FORGE_PEER_HANDOFF: &str = include_str!("skills/forge-peer-handoff/SKILL.md");

/// Quick triage of an incident.
pub(crate) const FORGE_INCIDENT_TRIAGE: &str =
    include_str!("skills/forge-incident-triage/SKILL.md");

/// The spec and the implementation plan.
pub(crate) const FORGE_SPEC: &str = include_str!("skills/forge-spec/SKILL.md");

/// The spec or plan readiness audit.
pub(crate) const FORGE_PLAN_AUDIT: &str = include_str!("skills/forge-plan-audit/SKILL.md");

/// The orchestrator's anchor on a handed-over cut.
pub(crate) const FORGE_ANCHOR: &str = include_str!("skills/forge-anchor/SKILL.md");

/// The deferred question, the merge and the close.
pub(crate) const FORGE_LAND: &str = include_str!("skills/forge-land/SKILL.md");

/// Turn an idea into an agreed direction, with the stress-test built in.
pub(crate) const FORGE_BRAINSTORMING: &str = include_str!("skills/forge-brainstorming/SKILL.md");

/// Turn a spec into a step-by-step plan with file, action and acceptance per step.
pub(crate) const FORGE_WRITING_PLANS: &str = include_str!("skills/forge-writing-plans/SKILL.md");

/// Execute an approved plan task by task where a subagent cannot.
pub(crate) const FORGE_EXECUTING_PLANS: &str =
    include_str!("skills/forge-executing-plans/SKILL.md");

/// One fresh subagent per file-disjoint task, with a review of each slice.
pub(crate) const FORGE_SUBAGENT_DRIVEN_DEVELOPMENT: &str =
    include_str!("skills/forge-subagent-driven-development/SKILL.md");

/// Fan out independent read tasks; serialize writes and shared decisions.
pub(crate) const FORGE_DISPATCHING_PARALLEL_AGENTS: &str =
    include_str!("skills/forge-dispatching-parallel-agents/SKILL.md");

/// Red-green-refactor with the row's test evidence.
pub(crate) const FORGE_TEST_DRIVEN_DEVELOPMENT: &str =
    include_str!("skills/forge-test-driven-development/SKILL.md");

/// Four-phase root-cause method: reproduce, prove, fix, revert diagnostics.
pub(crate) const FORGE_SYSTEMATIC_DEBUGGING: &str =
    include_str!("skills/forge-systematic-debugging/SKILL.md");

/// Run the verification before claiming done; evidence on the row.
pub(crate) const FORGE_VERIFICATION_BEFORE_COMPLETION: &str =
    include_str!("skills/forge-verification-before-completion/SKILL.md");

/// The pre-review checklist: size gate, base and head, the diff to read.
pub(crate) const FORGE_REQUESTING_CODE_REVIEW: &str =
    include_str!("skills/forge-requesting-code-review/SKILL.md");

/// Handle findings: reproduce at the named SHA, one commit per finding.
pub(crate) const FORGE_RECEIVING_CODE_REVIEW: &str =
    include_str!("skills/forge-receiving-code-review/SKILL.md");

/// Isolate the work in forge's worktree and branch rule.
pub(crate) const FORGE_USING_GIT_WORKTREES: &str =
    include_str!("skills/forge-using-git-worktrees/SKILL.md");

/// Merge, close, keep or discard, with the deferred list accounted for.
pub(crate) const FORGE_FINISHING_A_DEVELOPMENT_BRANCH: &str =
    include_str!("skills/forge-finishing-a-development-branch/SKILL.md");

/// Diagnose a session that went wrong and file what it finds.
pub(crate) const FORGE_SESSION_DIAGNOSIS: &str =
    include_str!("skills/forge-session-diagnosis/SKILL.md");

/// Author or edit a shipped skill under the shipped-asset rule.
pub(crate) const FORGE_SKILL_AUTHORING: &str =
    include_str!("skills/forge-skill-authoring/SKILL.md");

/// API surface design and consistency.
pub(crate) const FORGE_API_REVIEW: &str = include_str!("skills/forge-api-review/SKILL.md");

/// Architecture decisions, ADRs and coupling.
pub(crate) const FORGE_ARCHITECTURE_REVIEW: &str =
    include_str!("skills/forge-architecture-review/SKILL.md");

/// Enumerate what a change touches; walk the consequences.
pub(crate) const FORGE_BLAST_RADIUS: &str = include_str!("skills/forge-blast-radius/SKILL.md");

/// Hunt bugs with an evidence trail.
pub(crate) const FORGE_BUG_REVIEW: &str = include_str!("skills/forge-bug-review/SKILL.md");

/// Duplication, efficiency and architectural fit.
pub(crate) const FORGE_CODE_REFINEMENT: &str =
    include_str!("skills/forge-code-refinement/SKILL.md");

/// NIST/CWE hardening with concrete remediations.
pub(crate) const FORGE_HARDEN: &str = include_str!("skills/forge-harden/SKILL.md");

/// Makefile correctness and portability.
pub(crate) const FORGE_MAKEFILE_REVIEW: &str =
    include_str!("skills/forge-makefile-review/SKILL.md");

/// Numerical and algorithmic correctness.
pub(crate) const FORGE_MATH_REVIEW: &str = include_str!("skills/forge-math-review/SKILL.md");

/// Time and space complexity hotspots.
pub(crate) const FORGE_PERFORMANCE_REVIEW: &str =
    include_str!("skills/forge-performance-review/SKILL.md");

/// Unsafe, ownership and Cargo risk in one pass.
pub(crate) const FORGE_RUST_REVIEW: &str = include_str!("skills/forge-rust-review/SKILL.md");

/// NASA Power of 10 for verifiable high-reliability code.
pub(crate) const FORGE_SAFETY_CRITICAL_PATTERNS: &str =
    include_str!("skills/forge-safety-critical-patterns/SKILL.md");

/// Shell correctness, quoting and portability.
pub(crate) const FORGE_SHELL_REVIEW: &str = include_str!("skills/forge-shell-review/SKILL.md");

/// Coverage and test quality.
pub(crate) const FORGE_TEST_REVIEW: &str = include_str!("skills/forge-test-review/SKILL.md");

/// Three-tier codebase audit: history, targeted scans, full review.
pub(crate) const FORGE_TIERED_AUDIT: &str = include_str!("skills/forge-tiered-audit/SKILL.md");

/// Multi-domain review in one pass for a non-forge-shaped project.
pub(crate) const FORGE_UNIFIED_REVIEW: &str = include_str!("skills/forge-unified-review/SKILL.md");

/// Classify a cut into a risk tier that selects the review axes.
pub(crate) const FORGE_RISK_CLASSIFICATION: &str =
    include_str!("skills/forge-risk-classification/SKILL.md");

/// Weighted scoring, rubrics and thresholds for a finding set.
pub(crate) const FORGE_EVALUATION_FRAMEWORK: &str =
    include_str!("skills/forge-evaluation-framework/SKILL.md");

/// Dependency and artifact audit.
pub(crate) const FORGE_SUPPLY_CHAIN_ADVISORY: &str =
    include_str!("skills/forge-supply-chain-advisory/SKILL.md");

/// Treat external content (issues, Slack, web) as untrusted.
pub(crate) const FORGE_CONTENT_SANITIZATION: &str =
    include_str!("skills/forge-content-sanitization/SKILL.md");

/// Recover a crash, a context overflow or a wedged merge.
pub(crate) const FORGE_DAMAGE_CONTROL: &str = include_str!("skills/forge-damage-control/SKILL.md");

/// Record a decision, its tradeoff and its reopened option.
pub(crate) const FORGE_DECISION_JOURNAL: &str =
    include_str!("skills/forge-decision-journal/SKILL.md");

/// Line-wrap and structure for clean diffs and readable text.
pub(crate) const FORGE_MARKDOWN_FORMATTING: &str =
    include_str!("skills/forge-markdown-formatting/SKILL.md");

/// Split a long skill into a hub and reference files.
pub(crate) const FORGE_PROGRESSIVE_LOADING: &str =
    include_str!("skills/forge-progressive-loading/SKILL.md");

/// Error construction, wrapping and propagation patterns.
pub(crate) const FORGE_ERROR_PATTERNS: &str = include_str!("skills/forge-error-patterns/SKILL.md");

/// The test-quality bar: what a test must prove and must not fake.
pub(crate) const FORGE_TESTING_QUALITY_STANDARDS: &str =
    include_str!("skills/forge-testing-quality-standards/SKILL.md");

/// Score one skill's quality: trigger surface, token cost, body shape.
pub(crate) const FORGE_SKILLS_EVAL: &str = include_str!("skills/forge-skills-eval/SKILL.md");

/// Test a skill in a fresh subagent without priming bias.
pub(crate) const FORGE_SUBAGENT_TESTING: &str =
    include_str!("skills/forge-subagent-testing/SKILL.md");

/// Audit skill references and dangling targets across the portfolio.
pub(crate) const FORGE_SKILL_GRAPH_AUDIT: &str =
    include_str!("skills/forge-skill-graph-audit/SKILL.md");

/// Pick and cite the framework a skill derives from.
pub(crate) const FORGE_METHODOLOGY_CURATOR: &str =
    include_str!("skills/forge-methodology-curator/SKILL.md");

/// Split a skill past the bound into modules loaded on demand.
pub(crate) const FORGE_MODULAR_SKILLS: &str = include_str!("skills/forge-modular-skills/SKILL.md");

/// Set the visual direction: tokens, typography, layout, motion, restraint.
pub(crate) const FORGE_DESIGN_DIRECTION: &str =
    include_str!("skills/forge-design-direction/SKILL.md");

/// Token architecture and component specs on the one theme.
pub(crate) const FORGE_DESIGN_SYSTEM: &str = include_str!("skills/forge-design-system/SKILL.md");

/// Compose existing components first; every state drawn.
pub(crate) const FORGE_UI_BUILD: &str = include_str!("skills/forge-ui-build/SKILL.md");

/// Review a UI against the web interface guidelines.
pub(crate) const FORGE_UX_REVIEW: &str = include_str!("skills/forge-ux-review/SKILL.md");

/// WCAG 2.2 AA: axe, keyboard, contrast, zoom, focus.
pub(crate) const FORGE_ACCESSIBILITY: &str = include_str!("skills/forge-accessibility/SKILL.md");

/// 44px targets, pointer-coarse, no hover-only doors, Back closes overlays.
pub(crate) const FORGE_TOUCH_AND_MOBILE: &str =
    include_str!("skills/forge-touch-and-mobile/SKILL.md");

/// Draw the book page and the HTML mock before the code.
pub(crate) const FORGE_DRAWING_FIRST: &str = include_str!("skills/forge-drawing-first/SKILL.md");

/// Review the states, viewports, contrast, target size and labels with proof.
pub(crate) const FORGE_DESIGN_REVIEW: &str = include_str!("skills/forge-design-review/SKILL.md");

/// Chart choice, palette, accessibility and export.
pub(crate) const FORGE_DATAVIZ: &str = include_str!("skills/forge-dataviz/SKILL.md");

/// Campaign setup and survivor analysis at the reviewed SHA.
pub(crate) const FORGE_MUTATION_TESTING: &str =
    include_str!("skills/forge-mutation-testing/SKILL.md");

/// The monthly portfolio review: usage, trigger benchmark, ledger.
pub(crate) const FORGE_SKILL_PORTFOLIO_REVIEW: &str =
    include_str!("skills/forge-skill-portfolio-review/SKILL.md");

/// Auth patterns for API keys, OAuth and tokens, with the credential verified.
pub(crate) const FORGE_AUTHENTICATION_PATTERNS: &str =
    include_str!("skills/forge-authentication-patterns/SKILL.md");

/// Tiered conversion of a document or URL to markdown.
pub(crate) const FORGE_DOCUMENT_CONVERSION: &str =
    include_str!("skills/forge-document-conversion/SKILL.md");

/// Detect the git forge and map commands per platform.
pub(crate) const FORGE_GIT_PLATFORM: &str = include_str!("skills/forge-git-platform/SKILL.md");

/// Hand-versus-compiler decisions on a profiled hot loop.
pub(crate) const FORGE_LOOP_OPTIMIZATION: &str =
    include_str!("skills/forge-loop-optimization/SKILL.md");

/// One pytest config, shared fixtures and the matching CI step.
pub(crate) const FORGE_PYTEST_CONFIG: &str = include_str!("skills/forge-pytest-config/SKILL.md");

/// Quota thresholds, cost estimates and graceful degradation.
pub(crate) const FORGE_QUOTA_MANAGEMENT: &str =
    include_str!("skills/forge-quota-management/SKILL.md");

/// Semantic diff with install-on-first-use and a plain-diff fallback.
pub(crate) const FORGE_SEM_INTEGRATION: &str =
    include_str!("skills/forge-sem-integration/SKILL.md");

/// External services with health checks, quotas and per-call logging.
pub(crate) const FORGE_SERVICE_REGISTRY: &str =
    include_str!("skills/forge-service-registry/SKILL.md");

/// Leave the codebase better in small, reviewable ways.
pub(crate) const FORGE_STEWARDSHIP: &str = include_str!("skills/forge-stewardship/SKILL.md");

/// One lifecycle for stored documents, seedling to evergreen.
pub(crate) const FORGE_STORAGE_TEMPLATES: &str =
    include_str!("skills/forge-storage-templates/SKILL.md");

/// Structured per-call usage records and an audit trail.
pub(crate) const FORGE_USAGE_LOGGING: &str = include_str!("skills/forge-usage-logging/SKILL.md");

/// Score an action by gain minus cost, uncertainty and redundancy.
pub(crate) const FORGE_UTILITY: &str = include_str!("skills/forge-utility/SKILL.md");

/// Escalate for depth only after investigation, never as a shortcut.
pub(crate) const FORGE_ESCALATION_GOVERNANCE: &str =
    include_str!("skills/forge-escalation-governance/SKILL.md");

/// Find recurring friction and graduate it to a proposed rule.
pub(crate) const FORGE_FRICTION_DETECTOR: &str =
    include_str!("skills/forge-friction-detector/SKILL.md");

/// Author a harness hook safely; behaviour belongs in shipped text.
pub(crate) const FORGE_HOOK_AUTHORING: &str = include_str!("skills/forge-hook-authoring/SKILL.md");

/// Choose a hook's scope by audience, versioning and persistence.
pub(crate) const FORGE_HOOK_SCOPE_GUIDE: &str =
    include_str!("skills/forge-hook-scope-guide/SKILL.md");

/// Score an existing hook against the security and reliability rubric.
pub(crate) const FORGE_HOOKS_EVAL: &str = include_str!("skills/forge-hooks-eval/SKILL.md");

/// Review whether the improvement process itself worked.
pub(crate) const FORGE_METACOGNITIVE_SELF_MOD: &str =
    include_str!("skills/forge-metacognitive-self-mod/SKILL.md");

/// Tiered plugin quality review with dependency-aware scope.
pub(crate) const FORGE_PLUGIN_REVIEW: &str = include_str!("skills/forge-plugin-review/SKILL.md");

/// Score a rules directory against the frontmatter and content rubric.
pub(crate) const FORGE_RULES_EVAL: &str = include_str!("skills/forge-rules-eval/SKILL.md");

/// Brand voice and identity on the one theme.
pub(crate) const FORGE_BRAND: &str = include_str!("skills/forge-brand/SKILL.md");

/// HTML decks with the design tokens and charts.
pub(crate) const FORGE_SLIDES: &str = include_str!("skills/forge-slides/SKILL.md");

/// Multi-format banners with art-direction options.
pub(crate) const FORGE_BANNER: &str = include_str!("skills/forge-banner/SKILL.md");

#[cfg(test)]
mod tests {
    use super::{FORGE_BUILD, FORGE_THREAD};

    /// The two stage skills a thread reads at its build and hand-over
    /// carry the fan-out threshold and the dispatch list, so the same rule
    /// the charter states reaches the thread through the skill it invokes.
    /// The dispatch list says what each subagent did, not only its type.
    #[test]
    fn the_build_and_thread_skills_carry_the_dispatch_list() {
        for (name, text) in [("forge-thread", FORGE_THREAD), ("forge-build", FORGE_BUILD)] {
            assert!(text.contains("dispatch list"), "the {name} skill drops the dispatch list");
            assert!(
                text.contains("`subagent_type` and what it did"),
                "the {name} skill drops what the dispatch list says each subagent did",
            );
            assert!(
                text.contains("two or more file-disjoint slices dispatches one subagent per slice"),
                "the {name} skill drops the two-or-more-slices threshold",
            );
            assert!(
                text.contains("a build stays inline only as a single slice"),
                "the {name} skill drops the inline rule",
            );
            assert!(
                text.contains(
                    "one of these is named: a tool a slice's subagent lacks (that slice stays \
                     inline; the other slices still fan out), a shared file that must stay \
                     serialized (only its slice stays inline; the other slices still fan out), \
                     or a direct conversation in one of the four direct cases (that part stays \
                     inline; the rest still fan out)"
                ),
                "the {name} skill drops the bounded inline exceptions",
            );
            assert!(
                text.contains("move your row off in-progress in the same turn"),
                "the {name} skill drops the row move at hand-over",
            );
        }
        assert!(
            !FORGE_THREAD.contains("go inline only where a subagent cannot"),
            "forge-thread carries the retired fallback wording",
        );
        assert!(
            !FORGE_BUILD.contains("go inline only where a subagent cannot"),
            "forge-build carries the retired fallback wording",
        );
    }
}
