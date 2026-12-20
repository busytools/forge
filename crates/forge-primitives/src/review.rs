//! Durable local-review wire types.
//!
//! A review thread is a comment anchored to a diff line in the `/diff`
//! overlay, persisted per `(project, branch)` so it survives overlay
//! close and forge restarts. Pure data shapes; the redb persistence
//! lives in `forge-workspace::store::review` and the re-anchoring in
//! `forge_env::git_diff`.

use serde::{Deserialize, Serialize};

use crate::session_slot::SessionSlot;

/// Lifecycle state of a review thread. A thread reply flips `Open` ->
/// `Addressed`; only the user ever `Resolved`s; `Outdated` marks a
/// thread whose anchored line drifted out from under it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReviewStatus {
    Open,
    Addressed,
    Resolved,
    Outdated,
}

/// Which side of the diff the anchored line sits on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ReviewSide {
    Old,
    New,
}

/// Who wrote a review comment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReviewAuthor {
    User,
    Agent { label: String },
}

/// One comment in a thread; `at` is an rfc3339 timestamp. `review_id` is
/// the [`ReviewSet`] that sealed this turn (`None` = not yet filed);
/// `#[serde(default)]` loads turns stored before membership moved onto
/// them. Only user turns are ever filed - an agent reply answers a round
/// rather than forming one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewComment {
    pub author: ReviewAuthor,
    pub text: String,
    pub at: String,
    #[serde(default)]
    pub review_id: Option<String>,
}

/// A document thread's anchor to a rendered element: the author's key plus
/// a W3C-style text quote that re-attaches the comment when the key is
/// gone. Captured and placed client-side; the server only stores and
/// forwards it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HtmlAnchor {
    /// Author-supplied key (`data-anchor`, else `id`), when the element carries one.
    pub key: Option<String>,
    /// Whitespace-normalized text of the anchored element.
    pub quote: String,
    /// Up to ~32 chars of text before the quote in the document's normalized target stream.
    pub prefix: String,
    /// Up to ~32 chars of text after the quote.
    pub suffix: String,
    /// 1-based occurrence among targets with the same quote.
    pub occurrence: u32,
    /// Nearest heading or ancestor anchor plus " · " plus lowercase tag, e.g. "Pricing · p".
    pub label: String,
    /// Display/debug path only, never an identity key.
    pub path: String,
}

/// Durable, drift-robust location of a review thread, re-resolved to a
/// positional index against a fresh diff scan on every overlay open;
/// `content_hash` + `context` let the resolver re-anchor a moved line
/// or flag it `Outdated`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ReviewAnchor {
    pub path: String,
    pub side: ReviewSide,
    pub line: u32,
    /// The anchored line's hash, as a full u64.
    ///
    /// It crosses as decimal digits rather than a JSON number, which is
    /// the convention protobuf's JSON mapping gives its 64-bit fields: the
    /// web client reads a thread's hash and re-sends it on every reply,
    /// and JS numbers are doubles - exact only to 2^53 - so a number form
    /// would come back rounded and silently anchor the thread elsewhere.
    /// The deserializer still accepts a number, which is what blobs
    /// written before this change hold.
    #[serde(deserialize_with = "u64_from_number_or_string")]
    pub content_hash: u64,
    pub context: Vec<String>,
    pub base_ref: String,
    /// Present on a thread anchored to a rendered HTML or SVG element;
    /// absent on code, tree and Markdown document anchors.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub html: Option<HtmlAnchor>,
}

/// Hand-written for one field's sake: `content_hash` goes out as digits,
/// and `serde`'s `serialize_with` would hand the helper a `&u64` - a
/// signature the pedantic lints refuse, and this project carries no
/// suppression for it. The deserializer stays derived above.
impl Serialize for ReviewAnchor {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        #[derive(Serialize)]
        struct Wire<'a> {
            path: &'a str,
            side: ReviewSide,
            line: u32,
            content_hash: String,
            context: &'a [String],
            base_ref: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            html: Option<&'a HtmlAnchor>,
        }
        Wire {
            path: &self.path,
            side: self.side,
            line: self.line,
            content_hash: self.content_hash.to_string(),
            context: &self.context,
            base_ref: &self.base_ref,
            html: self.html.as_ref(),
        }
        .serialize(serializer)
    }
}

/// Accept a u64 as a JSON number or as its decimal string; anything else is
/// refused rather than rounded.
fn u64_from_number_or_string<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum Either {
        Number(u64),
        Digits(String),
    }
    match Either::deserialize(deserializer)? {
        Either::Number(value) => Ok(value),
        Either::Digits(digits) => digits
            .parse()
            .map_err(|_| serde::de::Error::custom(format!("`{digits}` is not a u64 in decimal"))),
    }
}

/// A persisted review thread: an anchor plus its comment chain and
/// lifecycle state; `created_at` / `updated_at` are rfc3339. `commit` is
/// the sha the thread was authored under (`None` = whole-diff scope);
/// `#[serde(default)]` loads pre-scope threads as whole-diff. Review
/// membership lives per-turn on [`ReviewComment::review_id`], so one
/// thread can span several rounds of a conversation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewThread {
    pub id: String,
    pub anchor: ReviewAnchor,
    pub comments: Vec<ReviewComment>,
    pub status: ReviewStatus,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub commit: Option<String>,
}

impl ReviewThread {
    /// Whether any user turn is filed into `review_id`, i.e. whether this
    /// thread is one of that review's comments.
    pub fn is_in_review(&self, review_id: &str) -> bool {
        self.comments.iter().any(|c| c.review_id.as_deref() == Some(review_id))
    }

    /// The review this thread first appeared in, driving the card's stable
    /// `R#` tag. `None` while nothing is filed yet.
    pub fn origin_review(&self) -> Option<&str> {
        self.comments.iter().find_map(|c| c.review_id.as_deref())
    }

    /// The most recent review the thread has a turn in - the round a
    /// re-nudge is about.
    pub fn latest_review(&self) -> Option<&str> {
        self.comments.iter().rev().find_map(|c| c.review_id.as_deref())
    }

    /// Whether a thread's answer on this review is still waiting on the
    /// reviewer. `Open` is excluded even when an agent turn is last: that
    /// state is only reached by a reopen, which is the reviewer handing
    /// the work back.
    pub fn awaits_reviewer(&self) -> bool {
        matches!(self.status, ReviewStatus::Addressed | ReviewStatus::Outdated)
            && matches!(self.comments.last(), Some(c) if matches!(c.author, ReviewAuthor::Agent { .. }))
    }

    /// Whether the user has written a turn no review has sealed yet. This
    /// is what makes a thread submittable, whether it is a fresh comment
    /// or a reply on a thread already filed into an earlier review.
    pub fn has_unfiled_user_turn(&self) -> bool {
        self.comments
            .iter()
            .any(|c| matches!(c.author, ReviewAuthor::User) && c.review_id.is_none())
    }
}

/// A submitted review: the sealed grouping of the comments filed under
/// one pass, plus an optional overview. Persisted per `(project, branch)`.
/// `number` is the human-facing 1-based sequence (`R1`, `R2`, ...) minted
/// as the branch's review count + 1; `id` is the stable key turns carry in
/// [`ReviewComment::review_id`]. `created_at` is rfc3339.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewSet {
    pub id: String,
    pub number: u32,
    pub summary: Option<String>,
    pub created_at: String,
}

/// A doc-scoped thread's scope: `base_ref` is this prefix plus the
/// document's resolved absolute path, so the scope key a thread set is
/// stored under IS the document.
pub const DOC_SCOPE_PREFIX: &str = "doc:";

/// The scope ref a document's threads are stored under.
pub fn doc_scope_ref(path: &str) -> String {
    format!("{DOC_SCOPE_PREFIX}{path}")
}

/// Whether a scope ref spells a document rather than a branch. **The one
/// predicate**: the readers that place threads against a diff and the
/// branch sweep all ask this, so a doc scope is skipped in exactly one
/// place. It takes the ref string, not the anchor, because the sweep has
/// only the stored scope in hand.
pub fn is_doc_scope(base_ref: &str) -> bool {
    base_ref.starts_with(DOC_SCOPE_PREFIX)
}

/// A tree scope's scope prefix: a seat's own tree as the scope key, so the
/// files page's comments follow the SEAT (a thread's worktree, the orchestrator's
/// checkout) rather than any branch the tree happens to be on.
pub const TREE_SCOPE_PREFIX: &str = "tree:";

/// The scope ref a seat's tree's threads are stored under. Built from the
/// slot's accessors, never from `display()`: that string is for reading,
/// not for parsing or keying.
pub fn tree_scope_ref(slot: &SessionSlot) -> String {
    format!("{TREE_SCOPE_PREFIX}{}/{}/{}", slot.org(), slot.project(), slot.label())
}

/// Whether a scope ref spells a seat's tree rather than a branch. **The one
/// predicate**, like its doc-scope sibling: the branch sweep and any reader
/// that must skip tree scopes all ask this.
pub fn is_tree_scope(base_ref: &str) -> bool {
    base_ref.starts_with(TREE_SCOPE_PREFIX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_slot::SessionSlot;

    /// The tree scope: a ref that spells a SEAT's tree, not a branch. The
    /// branch named `trees/rewrite` is the control - it starts with the same
    /// letters and is still not a tree scope - and so is the bare prefix
    /// without its colon.
    #[test]
    fn a_tree_scope_ref_is_recognised_and_carries_its_seat() {
        let orchestrator = SessionSlot::orchestrator("Busytools", "forge");
        assert_eq!(tree_scope_ref(&orchestrator), "tree:Busytools/forge/orchestrator");
        assert!(is_tree_scope(&tree_scope_ref(&orchestrator)));

        let thread = SessionSlot::thread("Busytools", "forge", "tree-review-survey");
        assert_eq!(tree_scope_ref(&thread), "tree:Busytools/forge/tree-review-survey");

        assert!(!is_tree_scope("trees/rewrite"), "a branch is not a tree scope");
        assert!(!is_tree_scope("tree"), "the bare prefix is not one");
        assert!(!is_tree_scope("doc:/proj/docs/plan.md"), "nor is a document");
        assert!(!is_tree_scope(""), "nor is nothing a scope");
    }

    /// The doc scope: a ref that spells a document, not a branch. The
    /// branch named `docs/fix` is the control - it starts with the same
    /// letters and is still not a doc scope.
    #[test]
    fn a_doc_scope_ref_is_recognised() {
        assert_eq!(doc_scope_ref("/proj/docs/plan.md"), "doc:/proj/docs/plan.md");
        assert!(is_doc_scope("doc:/proj/docs/plan.md"));

        assert!(!is_doc_scope("docs/fix"), "a branch is not a doc scope");
        assert!(!is_doc_scope("main"));
        assert!(!is_doc_scope(""), "nor is nothing a scope");
    }

    /// The anchor's hash crosses as decimal digits, and a JSON number is
    /// still accepted - which is what blobs written before the digits form
    /// hold - while anything else is refused rather than rounded: a hash
    /// silently wrong anchors a thread to someone else's line.
    #[test]
    fn an_anchor_hash_crosses_as_decimal_digits() {
        let mut thread = sample_thread();
        thread.anchor.content_hash = u64::MAX;
        let encoded = serde_json::to_value(&thread).expect("encodes");
        assert_eq!(
            encoded["anchor"]["content_hash"],
            serde_json::json!("18446744073709551615"),
            "serialization is the digits, which JS can carry exactly",
        );
        let round_tripped: ReviewThread =
            serde_json::from_value(encoded.clone()).expect("digits decode");
        assert_eq!(round_tripped.anchor.content_hash, u64::MAX);

        let mut legacy = encoded.clone();
        legacy["anchor"]["content_hash"] = serde_json::json!(u64::MAX);
        let decoded: ReviewThread =
            serde_json::from_value(legacy).expect("a stored number still decodes");
        assert_eq!(
            decoded.anchor.content_hash,
            u64::MAX,
            "so blobs written before the digits form need no migration",
        );

        let mut bad = encoded;
        bad["anchor"]["content_hash"] = serde_json::json!("twelve");
        assert!(
            serde_json::from_value::<ReviewThread>(bad).is_err(),
            "a non-decimal string is refused rather than rounded",
        );
    }

    /// The HTML anchor rides beside the line anchor through the custom
    /// serializer's private wire struct; dropping it there would silently
    /// lose the anchor a document thread re-attaches by.
    #[test]
    fn review_anchor_html_survives_the_custom_serializer() {
        let html = HtmlAnchor {
            key: Some("pricing-model".into()),
            quote: "The model bills per seat.".into(),
            prefix: String::new(),
            suffix: String::new(),
            occurrence: 1,
            label: "Pricing · p".into(),
            path: "article#pricing > p:nth-of-type(2)".into(),
        };
        let anchor = ReviewAnchor { html: Some(html.clone()), ..sample_thread().anchor.clone() };
        let json = serde_json::to_value(&anchor).expect("encodes");
        assert_eq!(json["html"]["key"], "pricing-model");
        assert_eq!(serde_json::from_value::<ReviewAnchor>(json).expect("decodes").html, Some(html));
    }

    /// A blob stored before the HTML anchor existed has no `html` key and
    /// must decode it as `None`, with its other fields intact.
    #[test]
    fn legacy_anchor_json_without_html_decodes_none() {
        let json = serde_json::json!({
            "path": "/p",
            "side": "New",
            "line": 4,
            "content_hash": "12345",
            "context": ["a line"],
            "base_ref": "doc:/p"
        });
        let anchor: ReviewAnchor = serde_json::from_value(json).expect("decodes");
        assert!(anchor.html.is_none());
        assert_eq!(anchor.content_hash, 12345);
    }

    fn sample_thread() -> ReviewThread {
        ReviewThread {
            id: "thread-1".to_owned(),
            anchor: ReviewAnchor {
                path: "crates/forge-workspace/src/workspace.rs".to_owned(),
                side: ReviewSide::New,
                line: 4781,
                content_hash: 0xdead_beef_cafe_f00d,
                context: vec![
                    "prev line".to_owned(),
                    "anchored".to_owned(),
                    "next line".to_owned(),
                ],
                base_ref: "main".to_owned(),
                html: None,
            },
            comments: vec![
                ReviewComment {
                    author: ReviewAuthor::User,
                    text: "does this fire for the failure-notice path too?".to_owned(),
                    at: "2026-07-19T10:00:00Z".to_owned(),
                    review_id: None,
                },
                ReviewComment {
                    author: ReviewAuthor::Agent { label: "implementer".to_owned() },
                    text: "yes, test added".to_owned(),
                    at: "2026-07-19T10:05:00Z".to_owned(),
                    review_id: None,
                },
            ],
            status: ReviewStatus::Resolved,
            created_at: "2026-07-19T10:00:00Z".to_owned(),
            updated_at: "2026-07-19T10:05:00Z".to_owned(),
            commit: None,
        }
    }

    #[test]
    fn review_thread_round_trips_through_json() {
        let thread = sample_thread();
        let json = serde_json::to_string(&thread).expect("serialize");
        let back: ReviewThread = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(thread, back);
    }

    #[test]
    fn large_content_hash_survives_json_round_trip() {
        // u64 above 2^53 must not lose precision through serde_json.
        let mut thread = sample_thread();
        thread.anchor.content_hash = u64::MAX;
        let json = serde_json::to_string(&thread).expect("serialize");
        let back: ReviewThread = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back.anchor.content_hash, u64::MAX);
    }

    #[test]
    fn commit_scoped_thread_round_trips() {
        let mut thread = sample_thread();
        thread.commit = Some("abc123".to_owned());
        let json = serde_json::to_string(&thread).expect("serialize");
        let back: ReviewThread = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back.commit, Some("abc123".to_owned()));
    }

    #[test]
    fn thread_without_commit_key_defaults_to_none() {
        // A whole-diff thread persisted before the scope field existed has
        // no `commit` key on disk; it must load as `None`, not error.
        let json = r#"{
            "id": "t1",
            "anchor": {
                "path": "a.rs",
                "side": "New",
                "line": 1,
                "content_hash": 0,
                "context": [],
                "base_ref": "main"
            },
            "comments": [],
            "status": "Open",
            "created_at": "2026-07-19T10:00:00Z",
            "updated_at": "2026-07-19T10:00:00Z"
        }"#;
        let back: ReviewThread = serde_json::from_str(json).expect("deserialize legacy thread");
        assert_eq!(back.commit, None);
    }

    #[test]
    fn turn_review_id_defaults_to_none_when_absent() {
        // A turn persisted before membership moved onto turns has no
        // `review_id` key on disk; it must load as unfiled, not error. The
        // thread-level `review_id` such a row also carries is ignored here
        // and lifted by the store on decode.
        let json = r#"{
            "id": "t1",
            "anchor": {
                "path": "a.rs",
                "side": "New",
                "line": 1,
                "content_hash": 0,
                "context": [],
                "base_ref": "main"
            },
            "comments": [
                { "author": "User", "text": "hmm", "at": "2026-07-19T10:00:00Z" }
            ],
            "status": "Open",
            "created_at": "2026-07-19T10:00:00Z",
            "updated_at": "2026-07-19T10:00:00Z",
            "review_id": "review-3"
        }"#;
        let back: ReviewThread = serde_json::from_str(json).expect("deserialize pre-turn thread");
        assert_eq!(back.comments[0].review_id, None);
    }

    #[test]
    fn filed_turn_round_trips_its_review_id() {
        let mut thread = sample_thread();
        thread.comments[0].review_id = Some("review-7".to_owned());
        let json = serde_json::to_string(&thread).expect("serialize");
        let back: ReviewThread = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back.comments[0].review_id, Some("review-7".to_owned()));
    }

    #[test]
    fn membership_spans_every_review_the_turns_were_sealed_into() {
        let mut thread = sample_thread();
        thread.comments[0].review_id = Some("review-1".to_owned());
        thread.comments.push(ReviewComment {
            author: ReviewAuthor::User,
            text: "still not right".to_owned(),
            at: "2026-07-19T11:00:00Z".to_owned(),
            review_id: Some("review-2".to_owned()),
        });
        assert!(thread.is_in_review("review-1"));
        assert!(thread.is_in_review("review-2"));
        assert!(!thread.is_in_review("review-3"));
        assert_eq!(thread.origin_review(), Some("review-1"), "origin is the earliest filed turn");
        assert_eq!(thread.latest_review(), Some("review-2"));
        assert!(!thread.has_unfiled_user_turn(), "every user turn is sealed");
    }

    #[test]
    fn an_unsealed_reply_makes_the_thread_submittable_again() {
        let mut thread = sample_thread();
        thread.comments[0].review_id = Some("review-1".to_owned());
        assert!(!thread.has_unfiled_user_turn());
        thread.comments.push(ReviewComment {
            author: ReviewAuthor::User,
            text: "reopening this".to_owned(),
            at: "2026-07-19T11:00:00Z".to_owned(),
            review_id: None,
        });
        assert!(thread.has_unfiled_user_turn(), "the new turn is unfiled work");
        assert_eq!(thread.origin_review(), Some("review-1"), "origin is unaffected by a new turn");
    }

    #[test]
    fn an_unfiled_agent_reply_is_not_submittable_work() {
        // Only user turns form a review round; an agent reply never carries
        // membership and must not make the thread look submittable.
        let mut thread = sample_thread();
        thread.comments[0].review_id = Some("review-1".to_owned());
        assert!(!thread.has_unfiled_user_turn());
        assert_eq!(thread.comments[1].review_id, None, "the agent turn stays unfiled");
    }

    #[test]
    fn an_agent_reply_on_an_addressed_thread_awaits_the_reviewer() {
        let mut thread = sample_thread();
        thread.status = ReviewStatus::Addressed;
        assert!(thread.awaits_reviewer(), "a thread answered and nobody has acted since");

        // A drifted anchor doesn't make the answer read.
        thread.status = ReviewStatus::Outdated;
        assert!(thread.awaits_reviewer());
    }

    #[test]
    fn a_reviewer_turn_stops_the_thread_awaiting() {
        let mut thread = sample_thread();
        thread.status = ReviewStatus::Addressed;
        thread.comments.push(ReviewComment {
            author: ReviewAuthor::User,
            text: "not quite".to_owned(),
            at: "2026-07-19T11:00:00Z".to_owned(),
            review_id: None,
        });
        assert!(
            !thread.awaits_reviewer(),
            "the reviewer replied - the ball is back with the thread"
        );
    }

    #[test]
    fn resolving_or_reopening_stops_the_thread_awaiting() {
        let mut thread = sample_thread();
        thread.status = ReviewStatus::Resolved;
        assert!(!thread.awaits_reviewer(), "resolve is how a read-and-accepted answer clears");

        // Reopen leaves the agent turn last but hands the work back.
        thread.status = ReviewStatus::Open;
        assert!(!thread.awaits_reviewer(), "a reopened review is the thread's again");
    }

    #[test]
    fn a_thread_nobody_answered_does_not_await_the_reviewer() {
        let mut thread = sample_thread();
        thread.comments.truncate(1);
        thread.status = ReviewStatus::Open;
        assert!(!thread.awaits_reviewer(), "no agent turn, nothing to read");
    }

    #[test]
    fn review_set_round_trips_through_json() {
        let review = ReviewSet {
            id: "review-1".to_owned(),
            number: 3,
            summary: Some("Two nits on error handling.".to_owned()),
            created_at: "2026-07-23T10:00:00Z".to_owned(),
        };
        let json = serde_json::to_string(&review).expect("serialize");
        let back: ReviewSet = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(review, back);
    }

    #[test]
    fn review_set_without_summary_round_trips() {
        let review = ReviewSet {
            id: "review-2".to_owned(),
            number: 1,
            summary: None,
            created_at: "2026-07-23T10:00:00Z".to_owned(),
        };
        let json = serde_json::to_string(&review).expect("serialize");
        let back: ReviewSet = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back.summary, None);
    }

    #[test]
    fn all_status_variants_round_trip() {
        for status in [
            ReviewStatus::Open,
            ReviewStatus::Addressed,
            ReviewStatus::Resolved,
            ReviewStatus::Outdated,
        ] {
            let json = serde_json::to_string(&status).expect("serialize");
            let back: ReviewStatus = serde_json::from_str(&json).expect("deserialize");
            assert_eq!(status, back);
        }
    }

    #[test]
    fn old_side_and_user_author_round_trip() {
        let anchor = ReviewAnchor {
            path: "a.rs".to_owned(),
            side: ReviewSide::Old,
            line: 12,
            content_hash: 7,
            context: Vec::new(),
            base_ref: "HEAD".to_owned(),
            html: None,
        };
        let json = serde_json::to_string(&anchor).expect("serialize");
        let back: ReviewAnchor = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(anchor, back);
        assert_eq!(back.side, ReviewSide::Old);
    }
}
