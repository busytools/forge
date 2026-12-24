//! The forge-authored skill assets, one constant per asset, and the
//! catalogue that names them.
//!
//! The body each constant carries is the source of truth hard rule 28 names:
//! [`shipped_skills`] installs it, and the installed copy is compared byte
//! for byte. The three pre-existing bodies (handoff, wizard and review-loop)
//! are constants here too, beside the assets the portfolio registers.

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

/// The project document format, location, skeletons and anchor contract.
pub(crate) const FORGE_DOCUMENT: &str = include_str!("skills/forge-document/SKILL.md");

/// The self-contained HTML document template `forge-document` starts from.
pub(crate) const FORGE_DOCUMENT_TEMPLATE: &str =
    include_str!("skills/forge-document/references/document-template.html");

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

/// Survey an existing suite against the test bar and clean it in behaviour-safe batches.
pub(crate) const FORGE_TEST_CLEANUP: &str = include_str!("skills/forge-test-cleanup/SKILL.md");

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

/// Three-tier codebase audit: history, targeted scans, full review.
pub(crate) const FORGE_TIERED_AUDIT: &str = include_str!("skills/forge-tiered-audit/SKILL.md");

/// Multi-domain review in one pass for a non-forge-shaped project.
pub(crate) const FORGE_UNIFIED_REVIEW: &str = include_str!("skills/forge-unified-review/SKILL.md");

/// Project-wide survey, goals interview, dispatched reviews and one report-only
/// recommendations document.
pub(crate) const FORGE_DEEP_DIVE: &str = include_str!("skills/forge-deep-dive/SKILL.md");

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

/// Error construction, wrapping and propagation patterns.
pub(crate) const FORGE_ERROR_PATTERNS: &str = include_str!("skills/forge-error-patterns/SKILL.md");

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

/// Chart choice, palette, accessibility and export.
pub(crate) const FORGE_DATAVIZ: &str = include_str!("skills/forge-dataviz/SKILL.md");

const FORGE_DATAVIZ_REFERENCES_ANTI_PATTERNS_MD: &str =
    include_str!("skills/forge-dataviz/references/anti-patterns.md");

const FORGE_DATAVIZ_REFERENCES_CHOOSING_A_FORM_MD: &str =
    include_str!("skills/forge-dataviz/references/choosing-a-form.md");

const FORGE_DATAVIZ_REFERENCES_COLOR_FORMULA_MD: &str =
    include_str!("skills/forge-dataviz/references/color-formula.md");

const FORGE_DATAVIZ_REFERENCES_COMPONENTS_MD: &str =
    include_str!("skills/forge-dataviz/references/components.md");

const FORGE_DATAVIZ_REFERENCES_FORGE_THEME_MD: &str =
    include_str!("skills/forge-dataviz/references/forge-theme.md");

const FORGE_DATAVIZ_REFERENCES_INTERACTION_MD: &str =
    include_str!("skills/forge-dataviz/references/interaction.md");

const FORGE_DATAVIZ_REFERENCES_MARKS_AND_ANATOMY_MD: &str =
    include_str!("skills/forge-dataviz/references/marks-and-anatomy.md");

const FORGE_DATAVIZ_SCRIPTS_VALIDATE_PALETTE_JS: &str =
    include_str!("skills/forge-dataviz/scripts/validate_palette.js");

const FORGE_DATAVIZ_SCRIPTS_VALIDATE_PALETTE_PY: &str =
    include_str!("skills/forge-dataviz/scripts/validate_palette.py");

/// Campaign setup and survivor analysis at the reviewed SHA.
pub(crate) const FORGE_MUTATION_TESTING: &str =
    include_str!("skills/forge-mutation-testing/SKILL.md");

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

/// Author a harness hook safely; behaviour belongs in shipped text.
pub(crate) const FORGE_HOOK_AUTHORING: &str = include_str!("skills/forge-hook-authoring/SKILL.md");

/// Choose a hook's scope by audience, versioning and persistence.
pub(crate) const FORGE_HOOK_SCOPE_GUIDE: &str =
    include_str!("skills/forge-hook-scope-guide/SKILL.md");

/// Score an existing hook against the security and reliability rubric.
pub(crate) const FORGE_HOOKS_EVAL: &str = include_str!("skills/forge-hooks-eval/SKILL.md");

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

const FORGE_ANIMATE_RECIPES_MD: &str = include_str!("skills/forge-animate/RECIPES.md");

/// forge-animate/SKILL.md
pub(crate) const FORGE_ANIMATE: &str = include_str!("skills/forge-animate/SKILL.md");

const FORGE_ANIMATE_EXPO_RECIPES_MD: &str = include_str!("skills/forge-animate-expo/RECIPES.md");

/// forge-animate-expo/SKILL.md
pub(crate) const FORGE_ANIMATE_EXPO: &str = include_str!("skills/forge-animate-expo/SKILL.md");

const FORGE_CHOREOGRAPH_RECIPES_MD: &str = include_str!("skills/forge-choreograph/RECIPES.md");

/// forge-choreograph/SKILL.md
pub(crate) const FORGE_CHOREOGRAPH: &str = include_str!("skills/forge-choreograph/SKILL.md");

/// forge-gestures/SKILL.md
pub(crate) const FORGE_GESTURES: &str = include_str!("skills/forge-gestures/SKILL.md");

/// forge-interrupt-ui/SKILL.md
pub(crate) const FORGE_INTERRUPT_UI: &str = include_str!("skills/forge-interrupt-ui/SKILL.md");

/// forge-animation-performance/SKILL.md
pub(crate) const FORGE_ANIMATION_PERFORMANCE: &str =
    include_str!("skills/forge-animation-performance/SKILL.md");

/// forge-apple-design/SKILL.md
pub(crate) const FORGE_APPLE_DESIGN: &str = include_str!("skills/forge-apple-design/SKILL.md");

/// forge-design-eng/SKILL.md
pub(crate) const FORGE_DESIGN_ENG: &str = include_str!("skills/forge-design-eng/SKILL.md");

const FORGE_DESIGN_ENG_TECHNIQUES_MD: &str = include_str!("skills/forge-design-eng/techniques.md");

/// forge-mobile-native/SKILL.md
pub(crate) const FORGE_MOBILE_NATIVE: &str = include_str!("skills/forge-mobile-native/SKILL.md");

const FORGE_BREAK_UI_CATALOG_MD: &str = include_str!("skills/forge-break-ui/CATALOG.md");

/// forge-break-ui/SKILL.md
pub(crate) const FORGE_BREAK_UI: &str = include_str!("skills/forge-break-ui/SKILL.md");

const FORGE_FIX_LAYOUT_SHIFT_CATALOG_MD: &str =
    include_str!("skills/forge-fix-layout-shift/CATALOG.md");

/// forge-fix-layout-shift/SKILL.md
pub(crate) const FORGE_FIX_LAYOUT_SHIFT: &str =
    include_str!("skills/forge-fix-layout-shift/SKILL.md");

const FORGE_IMPROVE_ANIMATIONS_AUDIT_MD: &str =
    include_str!("skills/forge-improve-animations/AUDIT.md");

const FORGE_IMPROVE_ANIMATIONS_PLAN_TEMPLATE_MD: &str =
    include_str!("skills/forge-improve-animations/PLAN-TEMPLATE.md");

/// forge-improve-animations/SKILL.md
pub(crate) const FORGE_IMPROVE_ANIMATIONS: &str =
    include_str!("skills/forge-improve-animations/SKILL.md");

/// forge-review-animations/SKILL.md
pub(crate) const FORGE_REVIEW_ANIMATIONS: &str =
    include_str!("skills/forge-review-animations/SKILL.md");

const FORGE_REVIEW_ANIMATIONS_STANDARDS_MD: &str =
    include_str!("skills/forge-review-animations/STANDARDS.md");

/// forge-remove-animations/SKILL.md
pub(crate) const FORGE_REMOVE_ANIMATIONS: &str =
    include_str!("skills/forge-remove-animations/SKILL.md");

/// forge-find-animation-opportunities/SKILL.md
pub(crate) const FORGE_FIND_ANIMATION_OPPORTUNITIES: &str =
    include_str!("skills/forge-find-animation-opportunities/SKILL.md");

/// forge-learn-taste/SKILL.md
pub(crate) const FORGE_LEARN_TASTE: &str = include_str!("skills/forge-learn-taste/SKILL.md");

/// forge-ui-research/SKILL.md
pub(crate) const FORGE_UI_RESEARCH: &str = include_str!("skills/forge-ui-research/SKILL.md");

const FORGE_PROTOTYPE_PICKER_MD: &str = include_str!("skills/forge-prototype/PICKER.md");

/// forge-prototype/SKILL.md
pub(crate) const FORGE_PROTOTYPE: &str = include_str!("skills/forge-prototype/SKILL.md");

/// forge-pick-ui-library/SKILL.md
pub(crate) const FORGE_PICK_UI_LIBRARY: &str =
    include_str!("skills/forge-pick-ui-library/SKILL.md");

/// forge-write-swift/SKILL.md
pub(crate) const FORGE_WRITE_SWIFT: &str = include_str!("skills/forge-write-swift/SKILL.md");

/// forge-loop/SKILL.md
pub(crate) const FORGE_LOOP: &str = include_str!("skills/forge-loop/SKILL.md");

/// forge-init/SKILL.md
pub(crate) const FORGE_INIT: &str = include_str!("skills/forge-init/SKILL.md");

/// forge-docx/SKILL.md
pub(crate) const FORGE_DOCX: &str = include_str!("skills/forge-docx/SKILL.md");

const FORGE_DOCX_SCRIPTS_INIT_PY: &str = include_str!("skills/forge-docx/scripts/__init__.py");

const FORGE_DOCX_SCRIPTS_ACCEPT_CHANGES_PY: &str =
    include_str!("skills/forge-docx/scripts/accept_changes.py");

const FORGE_DOCX_SCRIPTS_COMMENT_PY: &str = include_str!("skills/forge-docx/scripts/comment.py");

const FORGE_DOCX_SCRIPTS_MERGE_RUNS_PY: &str =
    include_str!("skills/forge-docx/scripts/merge_runs.py");

const FORGE_DOCX_SCRIPTS_TEMPLATES_COMMENTS_XML: &str =
    include_str!("skills/forge-docx/scripts/templates/comments.xml");

const FORGE_DOCX_SCRIPTS_TEMPLATES_COMMENTSEXTENDED_XML: &str =
    include_str!("skills/forge-docx/scripts/templates/commentsExtended.xml");

const FORGE_DOCX_SCRIPTS_TEMPLATES_COMMENTSEXTENSIBLE_XML: &str =
    include_str!("skills/forge-docx/scripts/templates/commentsExtensible.xml");

const FORGE_DOCX_SCRIPTS_TEMPLATES_COMMENTSIDS_XML: &str =
    include_str!("skills/forge-docx/scripts/templates/commentsIds.xml");

const FORGE_DOCX_SCRIPTS_TEMPLATES_PEOPLE_XML: &str =
    include_str!("skills/forge-docx/scripts/templates/people.xml");

const FORGE_PDF_FORMS_MD: &str = include_str!("skills/forge-pdf/FORMS.md");

const FORGE_PDF_REFERENCE_JS_MD: &str = include_str!("skills/forge-pdf/REFERENCE-JS.md");

const FORGE_PDF_REFERENCE_MD: &str = include_str!("skills/forge-pdf/REFERENCE.md");

/// forge-pdf/SKILL.md
pub(crate) const FORGE_PDF: &str = include_str!("skills/forge-pdf/SKILL.md");

const FORGE_PDF_SCRIPTS_CHECK_BOUNDING_BOXES_PY: &str =
    include_str!("skills/forge-pdf/scripts/check_bounding_boxes.py");

const FORGE_PDF_SCRIPTS_CHECK_FILLABLE_FIELDS_PY: &str =
    include_str!("skills/forge-pdf/scripts/check_fillable_fields.py");

const FORGE_PDF_SCRIPTS_CONVERT_PDF_TO_IMAGES_PY: &str =
    include_str!("skills/forge-pdf/scripts/convert_pdf_to_images.py");

const FORGE_PDF_SCRIPTS_CREATE_VALIDATION_IMAGE_PY: &str =
    include_str!("skills/forge-pdf/scripts/create_validation_image.py");

const FORGE_PDF_SCRIPTS_EXTRACT_FORM_FIELD_INFO_PY: &str =
    include_str!("skills/forge-pdf/scripts/extract_form_field_info.py");

const FORGE_PDF_SCRIPTS_EXTRACT_FORM_STRUCTURE_PY: &str =
    include_str!("skills/forge-pdf/scripts/extract_form_structure.py");

const FORGE_PDF_SCRIPTS_FILL_FILLABLE_FIELDS_PY: &str =
    include_str!("skills/forge-pdf/scripts/fill_fillable_fields.py");

const FORGE_PDF_SCRIPTS_FILL_PDF_FORM_WITH_ANNOTATIONS_PY: &str =
    include_str!("skills/forge-pdf/scripts/fill_pdf_form_with_annotations.py");

/// forge-pptx/SKILL.md
pub(crate) const FORGE_PPTX: &str = include_str!("skills/forge-pptx/SKILL.md");

const FORGE_PPTX_SCRIPTS_INIT_PY: &str = include_str!("skills/forge-pptx/scripts/__init__.py");

const FORGE_PPTX_SCRIPTS_ADD_SLIDE_PY: &str =
    include_str!("skills/forge-pptx/scripts/add_slide.py");

const FORGE_PPTX_SCRIPTS_APPLY_THEME_JS: &str =
    include_str!("skills/forge-pptx/scripts/apply_theme.js");

const FORGE_PPTX_SCRIPTS_CLEAN_PY: &str = include_str!("skills/forge-pptx/scripts/clean.py");

const FORGE_PPTX_SCRIPTS_SLIDE_TEXT_PY: &str =
    include_str!("skills/forge-pptx/scripts/slide_text.py");

const FORGE_PPTX_SCRIPTS_THUMBNAIL_PY: &str =
    include_str!("skills/forge-pptx/scripts/thumbnail.py");

/// forge-xlsx/SKILL.md
pub(crate) const FORGE_XLSX: &str = include_str!("skills/forge-xlsx/SKILL.md");

const FORGE_XLSX_SCRIPTS_RECALC_PY: &str = include_str!("skills/forge-xlsx/scripts/recalc.py");

// The shared Office script and schema tree, embedded once and installed
// under `scripts/office/` in forge-docx, forge-pptx and forge-xlsx.
const OFFICE_HELPERS_INIT_PY: &str = include_str!("assets/office/helpers/__init__.py");
const OFFICE_HELPERS_PPTX_CHART_PY: &str = include_str!("assets/office/helpers/pptx_chart.py");
const OFFICE_HELPERS_PPTX_SLIDE_PY: &str = include_str!("assets/office/helpers/pptx_slide.py");
const OFFICE_HELPERS_PPTX_THEME_PY: &str = include_str!("assets/office/helpers/pptx_theme.py");
const OFFICE_SCHEMAS_ISO_IEC29500_4_2016_DML_CHART_XSD: &str =
    include_str!("assets/office/schemas/ISO-IEC29500-4_2016/dml-chart.xsd");
const OFFICE_SCHEMAS_ISO_IEC29500_4_2016_DML_CHARTDRAWING_XSD: &str =
    include_str!("assets/office/schemas/ISO-IEC29500-4_2016/dml-chartDrawing.xsd");
const OFFICE_SCHEMAS_ISO_IEC29500_4_2016_DML_DIAGRAM_XSD: &str =
    include_str!("assets/office/schemas/ISO-IEC29500-4_2016/dml-diagram.xsd");
const OFFICE_SCHEMAS_ISO_IEC29500_4_2016_DML_LOCKEDCANVAS_XSD: &str =
    include_str!("assets/office/schemas/ISO-IEC29500-4_2016/dml-lockedCanvas.xsd");
const OFFICE_SCHEMAS_ISO_IEC29500_4_2016_DML_MAIN_XSD: &str =
    include_str!("assets/office/schemas/ISO-IEC29500-4_2016/dml-main.xsd");
const OFFICE_SCHEMAS_ISO_IEC29500_4_2016_DML_PICTURE_XSD: &str =
    include_str!("assets/office/schemas/ISO-IEC29500-4_2016/dml-picture.xsd");
const OFFICE_SCHEMAS_ISO_IEC29500_4_2016_DML_SPREADSHEETDRAWING_XSD: &str =
    include_str!("assets/office/schemas/ISO-IEC29500-4_2016/dml-spreadsheetDrawing.xsd");
const OFFICE_SCHEMAS_ISO_IEC29500_4_2016_DML_WORDPROCESSINGDRAWING_XSD: &str =
    include_str!("assets/office/schemas/ISO-IEC29500-4_2016/dml-wordprocessingDrawing.xsd");
const OFFICE_SCHEMAS_ISO_IEC29500_4_2016_PML_XSD: &str =
    include_str!("assets/office/schemas/ISO-IEC29500-4_2016/pml.xsd");
const OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SHARED_ADDITIONALCHARACTERISTICS_XSD: &str =
    include_str!("assets/office/schemas/ISO-IEC29500-4_2016/shared-additionalCharacteristics.xsd");
const OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SHARED_BIBLIOGRAPHY_XSD: &str =
    include_str!("assets/office/schemas/ISO-IEC29500-4_2016/shared-bibliography.xsd");
const OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SHARED_COMMONSIMPLETYPES_XSD: &str =
    include_str!("assets/office/schemas/ISO-IEC29500-4_2016/shared-commonSimpleTypes.xsd");
const OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SHARED_CUSTOMXMLDATAPROPERTIES_XSD: &str =
    include_str!("assets/office/schemas/ISO-IEC29500-4_2016/shared-customXmlDataProperties.xsd");
const OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SHARED_CUSTOMXMLSCHEMAPROPERTIES_XSD: &str =
    include_str!("assets/office/schemas/ISO-IEC29500-4_2016/shared-customXmlSchemaProperties.xsd");
const OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SHARED_DOCUMENTPROPERTIESCUSTOM_XSD: &str =
    include_str!("assets/office/schemas/ISO-IEC29500-4_2016/shared-documentPropertiesCustom.xsd");
const OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SHARED_DOCUMENTPROPERTIESEXTENDED_XSD: &str =
    include_str!("assets/office/schemas/ISO-IEC29500-4_2016/shared-documentPropertiesExtended.xsd");
const OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SHARED_DOCUMENTPROPERTIESVARIANTTYPES_XSD: &str = include_str!(
    "assets/office/schemas/ISO-IEC29500-4_2016/shared-documentPropertiesVariantTypes.xsd"
);
const OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SHARED_MATH_XSD: &str =
    include_str!("assets/office/schemas/ISO-IEC29500-4_2016/shared-math.xsd");
const OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SHARED_RELATIONSHIPREFERENCE_XSD: &str =
    include_str!("assets/office/schemas/ISO-IEC29500-4_2016/shared-relationshipReference.xsd");
const OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SML_XSD: &str =
    include_str!("assets/office/schemas/ISO-IEC29500-4_2016/sml.xsd");
const OFFICE_SCHEMAS_ISO_IEC29500_4_2016_VML_MAIN_XSD: &str =
    include_str!("assets/office/schemas/ISO-IEC29500-4_2016/vml-main.xsd");
const OFFICE_SCHEMAS_ISO_IEC29500_4_2016_VML_OFFICEDRAWING_XSD: &str =
    include_str!("assets/office/schemas/ISO-IEC29500-4_2016/vml-officeDrawing.xsd");
const OFFICE_SCHEMAS_ISO_IEC29500_4_2016_VML_PRESENTATIONDRAWING_XSD: &str =
    include_str!("assets/office/schemas/ISO-IEC29500-4_2016/vml-presentationDrawing.xsd");
const OFFICE_SCHEMAS_ISO_IEC29500_4_2016_VML_SPREADSHEETDRAWING_XSD: &str =
    include_str!("assets/office/schemas/ISO-IEC29500-4_2016/vml-spreadsheetDrawing.xsd");
const OFFICE_SCHEMAS_ISO_IEC29500_4_2016_VML_WORDPROCESSINGDRAWING_XSD: &str =
    include_str!("assets/office/schemas/ISO-IEC29500-4_2016/vml-wordprocessingDrawing.xsd");
const OFFICE_SCHEMAS_ISO_IEC29500_4_2016_WML_XSD: &str =
    include_str!("assets/office/schemas/ISO-IEC29500-4_2016/wml.xsd");
const OFFICE_SCHEMAS_ISO_IEC29500_4_2016_XML_XSD: &str =
    include_str!("assets/office/schemas/ISO-IEC29500-4_2016/xml.xsd");
const OFFICE_SCHEMAS_ECMA_FOUTH_EDITION_OPC_CONTENTTYPES_XSD: &str =
    include_str!("assets/office/schemas/ecma/fouth-edition/opc-contentTypes.xsd");
const OFFICE_SCHEMAS_ECMA_FOUTH_EDITION_OPC_COREPROPERTIES_XSD: &str =
    include_str!("assets/office/schemas/ecma/fouth-edition/opc-coreProperties.xsd");
const OFFICE_SCHEMAS_ECMA_FOUTH_EDITION_OPC_DIGSIG_XSD: &str =
    include_str!("assets/office/schemas/ecma/fouth-edition/opc-digSig.xsd");
const OFFICE_SCHEMAS_ECMA_FOUTH_EDITION_OPC_RELATIONSHIPS_XSD: &str =
    include_str!("assets/office/schemas/ecma/fouth-edition/opc-relationships.xsd");
const OFFICE_SCHEMAS_MCE_MC_XSD: &str = include_str!("assets/office/schemas/mce/mc.xsd");
const OFFICE_SCHEMAS_MICROSOFT_WML_2010_XSD: &str =
    include_str!("assets/office/schemas/microsoft/wml-2010.xsd");
const OFFICE_SCHEMAS_MICROSOFT_WML_2012_XSD: &str =
    include_str!("assets/office/schemas/microsoft/wml-2012.xsd");
const OFFICE_SCHEMAS_MICROSOFT_WML_2018_XSD: &str =
    include_str!("assets/office/schemas/microsoft/wml-2018.xsd");
const OFFICE_SCHEMAS_MICROSOFT_WML_CEX_2018_XSD: &str =
    include_str!("assets/office/schemas/microsoft/wml-cex-2018.xsd");
const OFFICE_SCHEMAS_MICROSOFT_WML_CID_2016_XSD: &str =
    include_str!("assets/office/schemas/microsoft/wml-cid-2016.xsd");
const OFFICE_SCHEMAS_MICROSOFT_WML_SDTDATAHASH_2020_XSD: &str =
    include_str!("assets/office/schemas/microsoft/wml-sdtdatahash-2020.xsd");
const OFFICE_SCHEMAS_MICROSOFT_WML_SYMEX_2015_XSD: &str =
    include_str!("assets/office/schemas/microsoft/wml-symex-2015.xsd");
const OFFICE_SOFFICE_PY: &str = include_str!("assets/office/soffice.py");
const OFFICE_VALIDATE_PY: &str = include_str!("assets/office/validate.py");
const OFFICE_VALIDATORS_INIT_PY: &str = include_str!("assets/office/validators/__init__.py");
const OFFICE_VALIDATORS_BASE_PY: &str = include_str!("assets/office/validators/base.py");
const OFFICE_VALIDATORS_DOCX_PY: &str = include_str!("assets/office/validators/docx.py");
const OFFICE_VALIDATORS_PPTX_PY: &str = include_str!("assets/office/validators/pptx.py");
const OFFICE_VALIDATORS_REDLINING_PY: &str = include_str!("assets/office/validators/redlining.py");

/// The handoff skill forge ships and installs into the config dir.
pub const HANDOFF_SKILL: &str = include_str!("handoff/SKILL.md");

/// The wizard skill's procedure, and the bash library its stages ride.
const WIZARD_SKILL: &str = include_str!("wizard/SKILL.md");
const WIZARD_TEMPLATE: &str = include_str!("wizard/template.sh");

/// The review loop's procedure.
const REVIEW_LOOP_SKILL: &str = include_str!("review_loop/SKILL.md");

/// One skill forge ships: its name, every file that lands in
/// `<config_dir>/skills/<name>/`, and the files a previous version
/// installed that the current asset no longer carries.
///
/// Every path in [`files`](Self::files) and [`retired`](Self::retired) is a
/// slash-separated relative path under the skill directory with no empty,
/// `.`, `..` or leading-dot component.
pub struct ShippedSkill {
    pub name: &'static str,
    /// The shipped files: each path is a slash-separated relative path from
    /// the skill directory, naming a file the installer writes under
    /// `<config_dir>/skills/<name>/` (parent directories are created as
    /// needed), with no empty, `.`, `..` or leading-dot component; its paired
    /// bytes are written there. The office assets install under
    /// `scripts/office/`.
    pub files: &'static [(&'static str, &'static str)],
    /// **Only these names, and a temp file the installer itself left
    /// behind, are ever swept.** Each name is a slash-separated relative path
    /// under the skill directory with no empty, `.`, `..` or leading-dot
    /// component. The skills directory is the person's own as well as
    /// forge's: anything else they put beside ours is theirs and is left
    /// alone.
    pub retired: &'static [&'static str],
}

const HANDOFF_FILES: &[(&str, &str)] = &[("SKILL.md", HANDOFF_SKILL)];
const WIZARD_FILES: &[(&str, &str)] =
    &[("SKILL.md", WIZARD_SKILL), ("template.sh", WIZARD_TEMPLATE)];
const REVIEW_LOOP_FILES: &[(&str, &str)] = &[("SKILL.md", REVIEW_LOOP_SKILL)];
const FORGE_DOCUMENT_FILES: &[(&str, &str)] =
    &[("SKILL.md", FORGE_DOCUMENT), ("references/document-template.html", FORGE_DOCUMENT_TEMPLATE)];

const FORGE_ANIMATE_FILES: &[(&str, &str)] =
    &[("RECIPES.md", FORGE_ANIMATE_RECIPES_MD), ("SKILL.md", FORGE_ANIMATE)];
const FORGE_ANIMATE_EXPO_FILES: &[(&str, &str)] =
    &[("RECIPES.md", FORGE_ANIMATE_EXPO_RECIPES_MD), ("SKILL.md", FORGE_ANIMATE_EXPO)];
const FORGE_CHOREOGRAPH_FILES: &[(&str, &str)] =
    &[("RECIPES.md", FORGE_CHOREOGRAPH_RECIPES_MD), ("SKILL.md", FORGE_CHOREOGRAPH)];
const FORGE_GESTURES_FILES: &[(&str, &str)] = &[("SKILL.md", FORGE_GESTURES)];
const FORGE_INTERRUPT_UI_FILES: &[(&str, &str)] = &[("SKILL.md", FORGE_INTERRUPT_UI)];
const FORGE_ANIMATION_PERFORMANCE_FILES: &[(&str, &str)] =
    &[("SKILL.md", FORGE_ANIMATION_PERFORMANCE)];
const FORGE_APPLE_DESIGN_FILES: &[(&str, &str)] = &[("SKILL.md", FORGE_APPLE_DESIGN)];
const FORGE_DESIGN_ENG_FILES: &[(&str, &str)] =
    &[("SKILL.md", FORGE_DESIGN_ENG), ("techniques.md", FORGE_DESIGN_ENG_TECHNIQUES_MD)];
const FORGE_MOBILE_NATIVE_FILES: &[(&str, &str)] = &[("SKILL.md", FORGE_MOBILE_NATIVE)];
const FORGE_BREAK_UI_FILES: &[(&str, &str)] =
    &[("CATALOG.md", FORGE_BREAK_UI_CATALOG_MD), ("SKILL.md", FORGE_BREAK_UI)];
const FORGE_FIX_LAYOUT_SHIFT_FILES: &[(&str, &str)] =
    &[("CATALOG.md", FORGE_FIX_LAYOUT_SHIFT_CATALOG_MD), ("SKILL.md", FORGE_FIX_LAYOUT_SHIFT)];
const FORGE_IMPROVE_ANIMATIONS_FILES: &[(&str, &str)] = &[
    ("AUDIT.md", FORGE_IMPROVE_ANIMATIONS_AUDIT_MD),
    ("PLAN-TEMPLATE.md", FORGE_IMPROVE_ANIMATIONS_PLAN_TEMPLATE_MD),
    ("SKILL.md", FORGE_IMPROVE_ANIMATIONS),
];
const FORGE_REVIEW_ANIMATIONS_FILES: &[(&str, &str)] = &[
    ("SKILL.md", FORGE_REVIEW_ANIMATIONS),
    ("STANDARDS.md", FORGE_REVIEW_ANIMATIONS_STANDARDS_MD),
];
const FORGE_REMOVE_ANIMATIONS_FILES: &[(&str, &str)] = &[("SKILL.md", FORGE_REMOVE_ANIMATIONS)];
const FORGE_FIND_ANIMATION_OPPORTUNITIES_FILES: &[(&str, &str)] =
    &[("SKILL.md", FORGE_FIND_ANIMATION_OPPORTUNITIES)];
const FORGE_LEARN_TASTE_FILES: &[(&str, &str)] = &[("SKILL.md", FORGE_LEARN_TASTE)];
const FORGE_UI_RESEARCH_FILES: &[(&str, &str)] = &[("SKILL.md", FORGE_UI_RESEARCH)];
const FORGE_PROTOTYPE_FILES: &[(&str, &str)] =
    &[("PICKER.md", FORGE_PROTOTYPE_PICKER_MD), ("SKILL.md", FORGE_PROTOTYPE)];
const FORGE_PICK_UI_LIBRARY_FILES: &[(&str, &str)] = &[("SKILL.md", FORGE_PICK_UI_LIBRARY)];
const FORGE_WRITE_SWIFT_FILES: &[(&str, &str)] = &[("SKILL.md", FORGE_WRITE_SWIFT)];

const FORGE_DATAVIZ_FILES: &[(&str, &str)] = &[
    ("SKILL.md", FORGE_DATAVIZ),
    ("references/anti-patterns.md", FORGE_DATAVIZ_REFERENCES_ANTI_PATTERNS_MD),
    ("references/choosing-a-form.md", FORGE_DATAVIZ_REFERENCES_CHOOSING_A_FORM_MD),
    ("references/color-formula.md", FORGE_DATAVIZ_REFERENCES_COLOR_FORMULA_MD),
    ("references/components.md", FORGE_DATAVIZ_REFERENCES_COMPONENTS_MD),
    ("references/forge-theme.md", FORGE_DATAVIZ_REFERENCES_FORGE_THEME_MD),
    ("references/interaction.md", FORGE_DATAVIZ_REFERENCES_INTERACTION_MD),
    ("references/marks-and-anatomy.md", FORGE_DATAVIZ_REFERENCES_MARKS_AND_ANATOMY_MD),
    ("scripts/validate_palette.js", FORGE_DATAVIZ_SCRIPTS_VALIDATE_PALETTE_JS),
    ("scripts/validate_palette.py", FORGE_DATAVIZ_SCRIPTS_VALIDATE_PALETTE_PY),
];

const FORGE_DOCX_FILES: &[(&str, &str)] = &[
    ("SKILL.md", FORGE_DOCX),
    ("scripts/__init__.py", FORGE_DOCX_SCRIPTS_INIT_PY),
    ("scripts/accept_changes.py", FORGE_DOCX_SCRIPTS_ACCEPT_CHANGES_PY),
    ("scripts/comment.py", FORGE_DOCX_SCRIPTS_COMMENT_PY),
    ("scripts/merge_runs.py", FORGE_DOCX_SCRIPTS_MERGE_RUNS_PY),
    ("scripts/templates/comments.xml", FORGE_DOCX_SCRIPTS_TEMPLATES_COMMENTS_XML),
    ("scripts/templates/commentsExtended.xml", FORGE_DOCX_SCRIPTS_TEMPLATES_COMMENTSEXTENDED_XML),
    (
        "scripts/templates/commentsExtensible.xml",
        FORGE_DOCX_SCRIPTS_TEMPLATES_COMMENTSEXTENSIBLE_XML,
    ),
    ("scripts/templates/commentsIds.xml", FORGE_DOCX_SCRIPTS_TEMPLATES_COMMENTSIDS_XML),
    ("scripts/templates/people.xml", FORGE_DOCX_SCRIPTS_TEMPLATES_PEOPLE_XML),
    ("scripts/office/helpers/__init__.py", OFFICE_HELPERS_INIT_PY),
    ("scripts/office/helpers/pptx_chart.py", OFFICE_HELPERS_PPTX_CHART_PY),
    ("scripts/office/helpers/pptx_slide.py", OFFICE_HELPERS_PPTX_SLIDE_PY),
    ("scripts/office/helpers/pptx_theme.py", OFFICE_HELPERS_PPTX_THEME_PY),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/dml-chart.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_DML_CHART_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/dml-chartDrawing.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_DML_CHARTDRAWING_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/dml-diagram.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_DML_DIAGRAM_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/dml-lockedCanvas.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_DML_LOCKEDCANVAS_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/dml-main.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_DML_MAIN_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/dml-picture.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_DML_PICTURE_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/dml-spreadsheetDrawing.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_DML_SPREADSHEETDRAWING_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/dml-wordprocessingDrawing.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_DML_WORDPROCESSINGDRAWING_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/pml.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_PML_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/shared-additionalCharacteristics.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SHARED_ADDITIONALCHARACTERISTICS_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/shared-bibliography.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SHARED_BIBLIOGRAPHY_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/shared-commonSimpleTypes.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SHARED_COMMONSIMPLETYPES_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/shared-customXmlDataProperties.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SHARED_CUSTOMXMLDATAPROPERTIES_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/shared-customXmlSchemaProperties.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SHARED_CUSTOMXMLSCHEMAPROPERTIES_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/shared-documentPropertiesCustom.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SHARED_DOCUMENTPROPERTIESCUSTOM_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/shared-documentPropertiesExtended.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SHARED_DOCUMENTPROPERTIESEXTENDED_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/shared-documentPropertiesVariantTypes.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SHARED_DOCUMENTPROPERTIESVARIANTTYPES_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/shared-math.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SHARED_MATH_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/shared-relationshipReference.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SHARED_RELATIONSHIPREFERENCE_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/sml.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SML_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/vml-main.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_VML_MAIN_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/vml-officeDrawing.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_VML_OFFICEDRAWING_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/vml-presentationDrawing.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_VML_PRESENTATIONDRAWING_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/vml-spreadsheetDrawing.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_VML_SPREADSHEETDRAWING_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/vml-wordprocessingDrawing.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_VML_WORDPROCESSINGDRAWING_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/wml.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_WML_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/xml.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_XML_XSD,
    ),
    (
        "scripts/office/schemas/ecma/fouth-edition/opc-contentTypes.xsd",
        OFFICE_SCHEMAS_ECMA_FOUTH_EDITION_OPC_CONTENTTYPES_XSD,
    ),
    (
        "scripts/office/schemas/ecma/fouth-edition/opc-coreProperties.xsd",
        OFFICE_SCHEMAS_ECMA_FOUTH_EDITION_OPC_COREPROPERTIES_XSD,
    ),
    (
        "scripts/office/schemas/ecma/fouth-edition/opc-digSig.xsd",
        OFFICE_SCHEMAS_ECMA_FOUTH_EDITION_OPC_DIGSIG_XSD,
    ),
    (
        "scripts/office/schemas/ecma/fouth-edition/opc-relationships.xsd",
        OFFICE_SCHEMAS_ECMA_FOUTH_EDITION_OPC_RELATIONSHIPS_XSD,
    ),
    ("scripts/office/schemas/mce/mc.xsd", OFFICE_SCHEMAS_MCE_MC_XSD),
    ("scripts/office/schemas/microsoft/wml-2010.xsd", OFFICE_SCHEMAS_MICROSOFT_WML_2010_XSD),
    ("scripts/office/schemas/microsoft/wml-2012.xsd", OFFICE_SCHEMAS_MICROSOFT_WML_2012_XSD),
    ("scripts/office/schemas/microsoft/wml-2018.xsd", OFFICE_SCHEMAS_MICROSOFT_WML_2018_XSD),
    (
        "scripts/office/schemas/microsoft/wml-cex-2018.xsd",
        OFFICE_SCHEMAS_MICROSOFT_WML_CEX_2018_XSD,
    ),
    (
        "scripts/office/schemas/microsoft/wml-cid-2016.xsd",
        OFFICE_SCHEMAS_MICROSOFT_WML_CID_2016_XSD,
    ),
    (
        "scripts/office/schemas/microsoft/wml-sdtdatahash-2020.xsd",
        OFFICE_SCHEMAS_MICROSOFT_WML_SDTDATAHASH_2020_XSD,
    ),
    (
        "scripts/office/schemas/microsoft/wml-symex-2015.xsd",
        OFFICE_SCHEMAS_MICROSOFT_WML_SYMEX_2015_XSD,
    ),
    ("scripts/office/soffice.py", OFFICE_SOFFICE_PY),
    ("scripts/office/validate.py", OFFICE_VALIDATE_PY),
    ("scripts/office/validators/__init__.py", OFFICE_VALIDATORS_INIT_PY),
    ("scripts/office/validators/base.py", OFFICE_VALIDATORS_BASE_PY),
    ("scripts/office/validators/docx.py", OFFICE_VALIDATORS_DOCX_PY),
    ("scripts/office/validators/pptx.py", OFFICE_VALIDATORS_PPTX_PY),
    ("scripts/office/validators/redlining.py", OFFICE_VALIDATORS_REDLINING_PY),
];

const FORGE_PDF_FILES: &[(&str, &str)] = &[
    ("FORMS.md", FORGE_PDF_FORMS_MD),
    ("REFERENCE-JS.md", FORGE_PDF_REFERENCE_JS_MD),
    ("REFERENCE.md", FORGE_PDF_REFERENCE_MD),
    ("SKILL.md", FORGE_PDF),
    ("scripts/check_bounding_boxes.py", FORGE_PDF_SCRIPTS_CHECK_BOUNDING_BOXES_PY),
    ("scripts/check_fillable_fields.py", FORGE_PDF_SCRIPTS_CHECK_FILLABLE_FIELDS_PY),
    ("scripts/convert_pdf_to_images.py", FORGE_PDF_SCRIPTS_CONVERT_PDF_TO_IMAGES_PY),
    ("scripts/create_validation_image.py", FORGE_PDF_SCRIPTS_CREATE_VALIDATION_IMAGE_PY),
    ("scripts/extract_form_field_info.py", FORGE_PDF_SCRIPTS_EXTRACT_FORM_FIELD_INFO_PY),
    ("scripts/extract_form_structure.py", FORGE_PDF_SCRIPTS_EXTRACT_FORM_STRUCTURE_PY),
    ("scripts/fill_fillable_fields.py", FORGE_PDF_SCRIPTS_FILL_FILLABLE_FIELDS_PY),
    (
        "scripts/fill_pdf_form_with_annotations.py",
        FORGE_PDF_SCRIPTS_FILL_PDF_FORM_WITH_ANNOTATIONS_PY,
    ),
];

const FORGE_PPTX_FILES: &[(&str, &str)] = &[
    ("SKILL.md", FORGE_PPTX),
    ("scripts/__init__.py", FORGE_PPTX_SCRIPTS_INIT_PY),
    ("scripts/add_slide.py", FORGE_PPTX_SCRIPTS_ADD_SLIDE_PY),
    ("scripts/apply_theme.js", FORGE_PPTX_SCRIPTS_APPLY_THEME_JS),
    ("scripts/clean.py", FORGE_PPTX_SCRIPTS_CLEAN_PY),
    ("scripts/slide_text.py", FORGE_PPTX_SCRIPTS_SLIDE_TEXT_PY),
    ("scripts/thumbnail.py", FORGE_PPTX_SCRIPTS_THUMBNAIL_PY),
    ("scripts/office/helpers/__init__.py", OFFICE_HELPERS_INIT_PY),
    ("scripts/office/helpers/pptx_chart.py", OFFICE_HELPERS_PPTX_CHART_PY),
    ("scripts/office/helpers/pptx_slide.py", OFFICE_HELPERS_PPTX_SLIDE_PY),
    ("scripts/office/helpers/pptx_theme.py", OFFICE_HELPERS_PPTX_THEME_PY),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/dml-chart.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_DML_CHART_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/dml-chartDrawing.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_DML_CHARTDRAWING_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/dml-diagram.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_DML_DIAGRAM_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/dml-lockedCanvas.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_DML_LOCKEDCANVAS_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/dml-main.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_DML_MAIN_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/dml-picture.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_DML_PICTURE_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/dml-spreadsheetDrawing.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_DML_SPREADSHEETDRAWING_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/dml-wordprocessingDrawing.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_DML_WORDPROCESSINGDRAWING_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/pml.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_PML_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/shared-additionalCharacteristics.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SHARED_ADDITIONALCHARACTERISTICS_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/shared-bibliography.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SHARED_BIBLIOGRAPHY_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/shared-commonSimpleTypes.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SHARED_COMMONSIMPLETYPES_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/shared-customXmlDataProperties.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SHARED_CUSTOMXMLDATAPROPERTIES_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/shared-customXmlSchemaProperties.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SHARED_CUSTOMXMLSCHEMAPROPERTIES_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/shared-documentPropertiesCustom.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SHARED_DOCUMENTPROPERTIESCUSTOM_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/shared-documentPropertiesExtended.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SHARED_DOCUMENTPROPERTIESEXTENDED_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/shared-documentPropertiesVariantTypes.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SHARED_DOCUMENTPROPERTIESVARIANTTYPES_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/shared-math.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SHARED_MATH_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/shared-relationshipReference.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SHARED_RELATIONSHIPREFERENCE_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/sml.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SML_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/vml-main.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_VML_MAIN_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/vml-officeDrawing.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_VML_OFFICEDRAWING_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/vml-presentationDrawing.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_VML_PRESENTATIONDRAWING_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/vml-spreadsheetDrawing.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_VML_SPREADSHEETDRAWING_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/vml-wordprocessingDrawing.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_VML_WORDPROCESSINGDRAWING_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/wml.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_WML_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/xml.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_XML_XSD,
    ),
    (
        "scripts/office/schemas/ecma/fouth-edition/opc-contentTypes.xsd",
        OFFICE_SCHEMAS_ECMA_FOUTH_EDITION_OPC_CONTENTTYPES_XSD,
    ),
    (
        "scripts/office/schemas/ecma/fouth-edition/opc-coreProperties.xsd",
        OFFICE_SCHEMAS_ECMA_FOUTH_EDITION_OPC_COREPROPERTIES_XSD,
    ),
    (
        "scripts/office/schemas/ecma/fouth-edition/opc-digSig.xsd",
        OFFICE_SCHEMAS_ECMA_FOUTH_EDITION_OPC_DIGSIG_XSD,
    ),
    (
        "scripts/office/schemas/ecma/fouth-edition/opc-relationships.xsd",
        OFFICE_SCHEMAS_ECMA_FOUTH_EDITION_OPC_RELATIONSHIPS_XSD,
    ),
    ("scripts/office/schemas/mce/mc.xsd", OFFICE_SCHEMAS_MCE_MC_XSD),
    ("scripts/office/schemas/microsoft/wml-2010.xsd", OFFICE_SCHEMAS_MICROSOFT_WML_2010_XSD),
    ("scripts/office/schemas/microsoft/wml-2012.xsd", OFFICE_SCHEMAS_MICROSOFT_WML_2012_XSD),
    ("scripts/office/schemas/microsoft/wml-2018.xsd", OFFICE_SCHEMAS_MICROSOFT_WML_2018_XSD),
    (
        "scripts/office/schemas/microsoft/wml-cex-2018.xsd",
        OFFICE_SCHEMAS_MICROSOFT_WML_CEX_2018_XSD,
    ),
    (
        "scripts/office/schemas/microsoft/wml-cid-2016.xsd",
        OFFICE_SCHEMAS_MICROSOFT_WML_CID_2016_XSD,
    ),
    (
        "scripts/office/schemas/microsoft/wml-sdtdatahash-2020.xsd",
        OFFICE_SCHEMAS_MICROSOFT_WML_SDTDATAHASH_2020_XSD,
    ),
    (
        "scripts/office/schemas/microsoft/wml-symex-2015.xsd",
        OFFICE_SCHEMAS_MICROSOFT_WML_SYMEX_2015_XSD,
    ),
    ("scripts/office/soffice.py", OFFICE_SOFFICE_PY),
    ("scripts/office/validate.py", OFFICE_VALIDATE_PY),
    ("scripts/office/validators/__init__.py", OFFICE_VALIDATORS_INIT_PY),
    ("scripts/office/validators/base.py", OFFICE_VALIDATORS_BASE_PY),
    ("scripts/office/validators/docx.py", OFFICE_VALIDATORS_DOCX_PY),
    ("scripts/office/validators/pptx.py", OFFICE_VALIDATORS_PPTX_PY),
    ("scripts/office/validators/redlining.py", OFFICE_VALIDATORS_REDLINING_PY),
];

const FORGE_XLSX_FILES: &[(&str, &str)] = &[
    ("SKILL.md", FORGE_XLSX),
    ("scripts/recalc.py", FORGE_XLSX_SCRIPTS_RECALC_PY),
    ("scripts/office/helpers/__init__.py", OFFICE_HELPERS_INIT_PY),
    ("scripts/office/helpers/pptx_chart.py", OFFICE_HELPERS_PPTX_CHART_PY),
    ("scripts/office/helpers/pptx_slide.py", OFFICE_HELPERS_PPTX_SLIDE_PY),
    ("scripts/office/helpers/pptx_theme.py", OFFICE_HELPERS_PPTX_THEME_PY),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/dml-chart.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_DML_CHART_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/dml-chartDrawing.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_DML_CHARTDRAWING_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/dml-diagram.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_DML_DIAGRAM_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/dml-lockedCanvas.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_DML_LOCKEDCANVAS_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/dml-main.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_DML_MAIN_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/dml-picture.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_DML_PICTURE_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/dml-spreadsheetDrawing.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_DML_SPREADSHEETDRAWING_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/dml-wordprocessingDrawing.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_DML_WORDPROCESSINGDRAWING_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/pml.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_PML_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/shared-additionalCharacteristics.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SHARED_ADDITIONALCHARACTERISTICS_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/shared-bibliography.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SHARED_BIBLIOGRAPHY_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/shared-commonSimpleTypes.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SHARED_COMMONSIMPLETYPES_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/shared-customXmlDataProperties.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SHARED_CUSTOMXMLDATAPROPERTIES_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/shared-customXmlSchemaProperties.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SHARED_CUSTOMXMLSCHEMAPROPERTIES_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/shared-documentPropertiesCustom.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SHARED_DOCUMENTPROPERTIESCUSTOM_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/shared-documentPropertiesExtended.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SHARED_DOCUMENTPROPERTIESEXTENDED_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/shared-documentPropertiesVariantTypes.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SHARED_DOCUMENTPROPERTIESVARIANTTYPES_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/shared-math.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SHARED_MATH_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/shared-relationshipReference.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SHARED_RELATIONSHIPREFERENCE_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/sml.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_SML_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/vml-main.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_VML_MAIN_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/vml-officeDrawing.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_VML_OFFICEDRAWING_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/vml-presentationDrawing.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_VML_PRESENTATIONDRAWING_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/vml-spreadsheetDrawing.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_VML_SPREADSHEETDRAWING_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/vml-wordprocessingDrawing.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_VML_WORDPROCESSINGDRAWING_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/wml.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_WML_XSD,
    ),
    (
        "scripts/office/schemas/ISO-IEC29500-4_2016/xml.xsd",
        OFFICE_SCHEMAS_ISO_IEC29500_4_2016_XML_XSD,
    ),
    (
        "scripts/office/schemas/ecma/fouth-edition/opc-contentTypes.xsd",
        OFFICE_SCHEMAS_ECMA_FOUTH_EDITION_OPC_CONTENTTYPES_XSD,
    ),
    (
        "scripts/office/schemas/ecma/fouth-edition/opc-coreProperties.xsd",
        OFFICE_SCHEMAS_ECMA_FOUTH_EDITION_OPC_COREPROPERTIES_XSD,
    ),
    (
        "scripts/office/schemas/ecma/fouth-edition/opc-digSig.xsd",
        OFFICE_SCHEMAS_ECMA_FOUTH_EDITION_OPC_DIGSIG_XSD,
    ),
    (
        "scripts/office/schemas/ecma/fouth-edition/opc-relationships.xsd",
        OFFICE_SCHEMAS_ECMA_FOUTH_EDITION_OPC_RELATIONSHIPS_XSD,
    ),
    ("scripts/office/schemas/mce/mc.xsd", OFFICE_SCHEMAS_MCE_MC_XSD),
    ("scripts/office/schemas/microsoft/wml-2010.xsd", OFFICE_SCHEMAS_MICROSOFT_WML_2010_XSD),
    ("scripts/office/schemas/microsoft/wml-2012.xsd", OFFICE_SCHEMAS_MICROSOFT_WML_2012_XSD),
    ("scripts/office/schemas/microsoft/wml-2018.xsd", OFFICE_SCHEMAS_MICROSOFT_WML_2018_XSD),
    (
        "scripts/office/schemas/microsoft/wml-cex-2018.xsd",
        OFFICE_SCHEMAS_MICROSOFT_WML_CEX_2018_XSD,
    ),
    (
        "scripts/office/schemas/microsoft/wml-cid-2016.xsd",
        OFFICE_SCHEMAS_MICROSOFT_WML_CID_2016_XSD,
    ),
    (
        "scripts/office/schemas/microsoft/wml-sdtdatahash-2020.xsd",
        OFFICE_SCHEMAS_MICROSOFT_WML_SDTDATAHASH_2020_XSD,
    ),
    (
        "scripts/office/schemas/microsoft/wml-symex-2015.xsd",
        OFFICE_SCHEMAS_MICROSOFT_WML_SYMEX_2015_XSD,
    ),
    ("scripts/office/soffice.py", OFFICE_SOFFICE_PY),
    ("scripts/office/validate.py", OFFICE_VALIDATE_PY),
    ("scripts/office/validators/__init__.py", OFFICE_VALIDATORS_INIT_PY),
    ("scripts/office/validators/base.py", OFFICE_VALIDATORS_BASE_PY),
    ("scripts/office/validators/docx.py", OFFICE_VALIDATORS_DOCX_PY),
    ("scripts/office/validators/pptx.py", OFFICE_VALIDATORS_PPTX_PY),
    ("scripts/office/validators/redlining.py", OFFICE_VALIDATORS_REDLINING_PY),
];

/// Every skill forge installs at boot.
///
/// **Handoff stays first.** It is the skill the seat's own handoff prompt
/// invokes; the wizard is a second directory beside it.
const SHIPPED_SKILLS: &[ShippedSkill] = &[
    ShippedSkill { name: "forge-handoff", files: HANDOFF_FILES, retired: &[] },
    ShippedSkill { name: "forge-wizard", files: WIZARD_FILES, retired: &[] },
    ShippedSkill { name: "forge-review-loop", files: REVIEW_LOOP_FILES, retired: &[] },
    ShippedSkill { name: "forge-router", files: &[("SKILL.md", FORGE_ROUTER)], retired: &[] },
    ShippedSkill {
        name: "forge-orchestrate",
        files: &[("SKILL.md", FORGE_ORCHESTRATE)],
        retired: &[],
    },
    ShippedSkill { name: "forge-thread", files: &[("SKILL.md", FORGE_THREAD)], retired: &[] },
    ShippedSkill { name: "forge-build", files: &[("SKILL.md", FORGE_BUILD)], retired: &[] },
    ShippedSkill { name: "forge-review", files: &[("SKILL.md", FORGE_REVIEW)], retired: &[] },
    ShippedSkill { name: "forge-cut-brief", files: &[("SKILL.md", FORGE_CUT_BRIEF)], retired: &[] },
    ShippedSkill {
        name: "forge-thread-lifecycle",
        files: &[("SKILL.md", FORGE_THREAD_LIFECYCLE)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-board-sweep",
        files: &[("SKILL.md", FORGE_BOARD_SWEEP)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-peer-handoff",
        files: &[("SKILL.md", FORGE_PEER_HANDOFF)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-incident-triage",
        files: &[("SKILL.md", FORGE_INCIDENT_TRIAGE)],
        retired: &[],
    },
    ShippedSkill { name: "forge-spec", files: &[("SKILL.md", FORGE_SPEC)], retired: &[] },
    ShippedSkill { name: "forge-document", files: FORGE_DOCUMENT_FILES, retired: &[] },
    ShippedSkill {
        name: "forge-plan-audit",
        files: &[("SKILL.md", FORGE_PLAN_AUDIT)],
        retired: &[],
    },
    ShippedSkill { name: "forge-anchor", files: &[("SKILL.md", FORGE_ANCHOR)], retired: &[] },
    ShippedSkill { name: "forge-land", files: &[("SKILL.md", FORGE_LAND)], retired: &[] },
    ShippedSkill {
        name: "forge-brainstorming",
        files: &[("SKILL.md", FORGE_BRAINSTORMING)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-writing-plans",
        files: &[("SKILL.md", FORGE_WRITING_PLANS)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-executing-plans",
        files: &[("SKILL.md", FORGE_EXECUTING_PLANS)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-subagent-driven-development",
        files: &[("SKILL.md", FORGE_SUBAGENT_DRIVEN_DEVELOPMENT)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-dispatching-parallel-agents",
        files: &[("SKILL.md", FORGE_DISPATCHING_PARALLEL_AGENTS)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-test-driven-development",
        files: &[("SKILL.md", FORGE_TEST_DRIVEN_DEVELOPMENT)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-test-cleanup",
        files: &[("SKILL.md", FORGE_TEST_CLEANUP)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-systematic-debugging",
        files: &[("SKILL.md", FORGE_SYSTEMATIC_DEBUGGING)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-verification-before-completion",
        files: &[("SKILL.md", FORGE_VERIFICATION_BEFORE_COMPLETION)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-requesting-code-review",
        files: &[("SKILL.md", FORGE_REQUESTING_CODE_REVIEW)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-receiving-code-review",
        files: &[("SKILL.md", FORGE_RECEIVING_CODE_REVIEW)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-using-git-worktrees",
        files: &[("SKILL.md", FORGE_USING_GIT_WORKTREES)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-finishing-a-development-branch",
        files: &[("SKILL.md", FORGE_FINISHING_A_DEVELOPMENT_BRANCH)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-session-diagnosis",
        files: &[("SKILL.md", FORGE_SESSION_DIAGNOSIS)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-api-review",
        files: &[("SKILL.md", FORGE_API_REVIEW)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-architecture-review",
        files: &[("SKILL.md", FORGE_ARCHITECTURE_REVIEW)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-blast-radius",
        files: &[("SKILL.md", FORGE_BLAST_RADIUS)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-bug-review",
        files: &[("SKILL.md", FORGE_BUG_REVIEW)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-code-refinement",
        files: &[("SKILL.md", FORGE_CODE_REFINEMENT)],
        retired: &[],
    },
    ShippedSkill { name: "forge-harden", files: &[("SKILL.md", FORGE_HARDEN)], retired: &[] },
    ShippedSkill {
        name: "forge-tiered-audit",
        files: &[("SKILL.md", FORGE_TIERED_AUDIT)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-unified-review",
        files: &[("SKILL.md", FORGE_UNIFIED_REVIEW)],
        retired: &[],
    },
    ShippedSkill { name: "forge-deep-dive", files: &[("SKILL.md", FORGE_DEEP_DIVE)], retired: &[] },
    ShippedSkill {
        name: "forge-risk-classification",
        files: &[("SKILL.md", FORGE_RISK_CLASSIFICATION)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-evaluation-framework",
        files: &[("SKILL.md", FORGE_EVALUATION_FRAMEWORK)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-supply-chain-advisory",
        files: &[("SKILL.md", FORGE_SUPPLY_CHAIN_ADVISORY)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-content-sanitization",
        files: &[("SKILL.md", FORGE_CONTENT_SANITIZATION)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-damage-control",
        files: &[("SKILL.md", FORGE_DAMAGE_CONTROL)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-decision-journal",
        files: &[("SKILL.md", FORGE_DECISION_JOURNAL)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-markdown-formatting",
        files: &[("SKILL.md", FORGE_MARKDOWN_FORMATTING)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-error-patterns",
        files: &[("SKILL.md", FORGE_ERROR_PATTERNS)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-design-direction",
        files: &[("SKILL.md", FORGE_DESIGN_DIRECTION)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-design-system",
        files: &[("SKILL.md", FORGE_DESIGN_SYSTEM)],
        retired: &[],
    },
    ShippedSkill { name: "forge-ui-build", files: &[("SKILL.md", FORGE_UI_BUILD)], retired: &[] },
    ShippedSkill { name: "forge-ux-review", files: &[("SKILL.md", FORGE_UX_REVIEW)], retired: &[] },
    ShippedSkill {
        name: "forge-accessibility",
        files: &[("SKILL.md", FORGE_ACCESSIBILITY)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-touch-and-mobile",
        files: &[("SKILL.md", FORGE_TOUCH_AND_MOBILE)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-drawing-first",
        files: &[("SKILL.md", FORGE_DRAWING_FIRST)],
        retired: &[],
    },
    ShippedSkill { name: "forge-dataviz", files: FORGE_DATAVIZ_FILES, retired: &[] },
    ShippedSkill {
        name: "forge-mutation-testing",
        files: &[("SKILL.md", FORGE_MUTATION_TESTING)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-authentication-patterns",
        files: &[("SKILL.md", FORGE_AUTHENTICATION_PATTERNS)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-document-conversion",
        files: &[("SKILL.md", FORGE_DOCUMENT_CONVERSION)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-git-platform",
        files: &[("SKILL.md", FORGE_GIT_PLATFORM)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-loop-optimization",
        files: &[("SKILL.md", FORGE_LOOP_OPTIMIZATION)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-pytest-config",
        files: &[("SKILL.md", FORGE_PYTEST_CONFIG)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-quota-management",
        files: &[("SKILL.md", FORGE_QUOTA_MANAGEMENT)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-sem-integration",
        files: &[("SKILL.md", FORGE_SEM_INTEGRATION)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-service-registry",
        files: &[("SKILL.md", FORGE_SERVICE_REGISTRY)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-stewardship",
        files: &[("SKILL.md", FORGE_STEWARDSHIP)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-storage-templates",
        files: &[("SKILL.md", FORGE_STORAGE_TEMPLATES)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-usage-logging",
        files: &[("SKILL.md", FORGE_USAGE_LOGGING)],
        retired: &[],
    },
    ShippedSkill { name: "forge-utility", files: &[("SKILL.md", FORGE_UTILITY)], retired: &[] },
    ShippedSkill {
        name: "forge-escalation-governance",
        files: &[("SKILL.md", FORGE_ESCALATION_GOVERNANCE)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-hook-authoring",
        files: &[("SKILL.md", FORGE_HOOK_AUTHORING)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-hook-scope-guide",
        files: &[("SKILL.md", FORGE_HOOK_SCOPE_GUIDE)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-hooks-eval",
        files: &[("SKILL.md", FORGE_HOOKS_EVAL)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-plugin-review",
        files: &[("SKILL.md", FORGE_PLUGIN_REVIEW)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-rules-eval",
        files: &[("SKILL.md", FORGE_RULES_EVAL)],
        retired: &[],
    },
    ShippedSkill { name: "forge-brand", files: &[("SKILL.md", FORGE_BRAND)], retired: &[] },
    ShippedSkill { name: "forge-slides", files: &[("SKILL.md", FORGE_SLIDES)], retired: &[] },
    ShippedSkill { name: "forge-banner", files: &[("SKILL.md", FORGE_BANNER)], retired: &[] },
    ShippedSkill { name: "forge-animate", files: FORGE_ANIMATE_FILES, retired: &[] },
    ShippedSkill { name: "forge-animate-expo", files: FORGE_ANIMATE_EXPO_FILES, retired: &[] },
    ShippedSkill { name: "forge-choreograph", files: FORGE_CHOREOGRAPH_FILES, retired: &[] },
    ShippedSkill { name: "forge-gestures", files: FORGE_GESTURES_FILES, retired: &[] },
    ShippedSkill { name: "forge-interrupt-ui", files: FORGE_INTERRUPT_UI_FILES, retired: &[] },
    ShippedSkill {
        name: "forge-animation-performance",
        files: FORGE_ANIMATION_PERFORMANCE_FILES,
        retired: &[],
    },
    ShippedSkill { name: "forge-apple-design", files: FORGE_APPLE_DESIGN_FILES, retired: &[] },
    ShippedSkill { name: "forge-design-eng", files: FORGE_DESIGN_ENG_FILES, retired: &[] },
    ShippedSkill { name: "forge-mobile-native", files: FORGE_MOBILE_NATIVE_FILES, retired: &[] },
    ShippedSkill { name: "forge-break-ui", files: FORGE_BREAK_UI_FILES, retired: &[] },
    ShippedSkill {
        name: "forge-fix-layout-shift",
        files: FORGE_FIX_LAYOUT_SHIFT_FILES,
        retired: &[],
    },
    ShippedSkill {
        name: "forge-improve-animations",
        files: FORGE_IMPROVE_ANIMATIONS_FILES,
        retired: &[],
    },
    ShippedSkill {
        name: "forge-review-animations",
        files: FORGE_REVIEW_ANIMATIONS_FILES,
        retired: &[],
    },
    ShippedSkill {
        name: "forge-remove-animations",
        files: FORGE_REMOVE_ANIMATIONS_FILES,
        retired: &[],
    },
    ShippedSkill {
        name: "forge-find-animation-opportunities",
        files: FORGE_FIND_ANIMATION_OPPORTUNITIES_FILES,
        retired: &[],
    },
    ShippedSkill { name: "forge-learn-taste", files: FORGE_LEARN_TASTE_FILES, retired: &[] },
    ShippedSkill { name: "forge-ui-research", files: FORGE_UI_RESEARCH_FILES, retired: &[] },
    ShippedSkill { name: "forge-prototype", files: FORGE_PROTOTYPE_FILES, retired: &[] },
    ShippedSkill {
        name: "forge-pick-ui-library",
        files: FORGE_PICK_UI_LIBRARY_FILES,
        retired: &[],
    },
    ShippedSkill { name: "forge-write-swift", files: FORGE_WRITE_SWIFT_FILES, retired: &[] },
    ShippedSkill { name: "forge-loop", files: &[("SKILL.md", FORGE_LOOP)], retired: &[] },
    ShippedSkill { name: "forge-init", files: &[("SKILL.md", FORGE_INIT)], retired: &[] },
    ShippedSkill { name: "forge-docx", files: FORGE_DOCX_FILES, retired: &[] },
    ShippedSkill { name: "forge-pdf", files: FORGE_PDF_FILES, retired: &[] },
    ShippedSkill { name: "forge-pptx", files: FORGE_PPTX_FILES, retired: &[] },
    ShippedSkill { name: "forge-xlsx", files: FORGE_XLSX_FILES, retired: &[] },
];

/// The skills forge installs at boot.
pub fn shipped_skills() -> &'static [ShippedSkill] {
    SHIPPED_SKILLS
}

/// Shipped skills retired by this cut: the installer removes their
/// installed directories at boot. Never a currently shipped name.
pub const RETIRED_SKILLS: &[&str] = &[
    "forge-skill-authoring",
    "forge-methodology-curator",
    "forge-modular-skills",
    "forge-progressive-loading",
    "forge-skills-eval",
    "forge-subagent-testing",
    "forge-skill-graph-audit",
    "forge-friction-detector",
    "forge-metacognitive-self-mod",
    "forge-skill-portfolio-review",
    "forge-test-review",
    "forge-testing-quality-standards",
    "forge-rust-review",
    "forge-shell-review",
    "forge-makefile-review",
    "forge-math-review",
    "forge-performance-review",
    "forge-safety-critical-patterns",
    "forge-design-review",
];

/// The shipped skills whose installed directories the boot sweep retires.
pub fn retired_skills() -> &'static [&'static str] {
    RETIRED_SKILLS
}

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
                text.contains(
                    "two or more file-disjoint slices dispatches one implementer-family \
                     subagent per slice"
                ),
                "the {name} skill drops the two-or-more-slices threshold",
            );
            assert!(
                text.contains(
                    "a single-slice build (one file, or several that cannot be split) hands the \
                     edit to one implementer-family subagent, and the thread stays the context \
                     holder"
                ),
                "the {name} skill drops the single-slice hand-off",
            );
            assert!(
                text.contains(
                    "a build is edited inline only when one of these is named: a tool a slice's \
                     subagent lacks (that slice stays \
                     inline; the other slices still fan out), a shared file that must stay \
                     serialized (only its slice stays inline; the other slices still fan out), \
                     or a direct conversation in one of the four direct cases (that part stays \
                     inline; the rest still fan out)"
                ),
                "the {name} skill drops the bounded inline exceptions",
            );
            for (clause, why) in [
                (
                    "The four direct cases are non-convergence, a look door (a preview the user \
                     looks at directly, not the board's `verify: user` look), a fact only the \
                     user has, and the brainstorm the thread owns",
                    "the four direct cases definition",
                ),
                (
                    "Review-round fixes are the thread's: dispatch them to implementer-family \
                     subagents, one commit per finding",
                    "the review-round fix dispatch",
                ),
                (
                    "Name the type on every dispatch: the implementer family for an edit \
                     (forge-rust-implementer, forge-ts-implementer, forge-python-implementer, \
                     forge-implementer; forge-frontend-builder for a UI component), Explore for \
                     codebase research, forge-source-researcher for external sources, the forge \
                     reviewers for review; never general-purpose where a forge agent or Explore \
                     fits",
                    "the dispatch type rule",
                ),
                (
                    "Your own edits are the spec, plan, ledger, memory and scratch files; a code \
                     or repo-doc edit goes to the implementer family",
                    "the thread-own-edits boundary",
                ),
                (
                    "dispatch forge-frontend-builder for the component change",
                    "the UI builder wiring",
                ),
            ] {
                assert!(text.contains(clause), "the {name} skill drops '{clause}' ({why})");
            }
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
        assert!(
            !FORGE_THREAD.contains("stays inline only as a single slice"),
            "forge-thread carries the retired single-slice inline allowance",
        );
        assert!(
            !FORGE_BUILD.contains("stays inline only as a single slice"),
            "forge-build carries the retired single-slice inline allowance",
        );
    }
}
