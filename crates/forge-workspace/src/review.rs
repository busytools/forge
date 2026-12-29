//! The review-conversation cluster on [`Workspace`]: durable
//! review-thread CRUD over the redb store, review submit / list / get,
//! thread reply + resolve, the per-turn activity drain that notifies the
//! reviewer, and the dead-branch sweep run off the startup path.
//!
//! Everything here stays on `Workspace` as a second `impl` block, so
//! every caller (the `Command` bus arms in [`crate::workspace`],
//! `session_task`'s turn-end drain, the `mcp::review` facade,
//! a view's diff overlay) keeps its path. The `db`, `review_origin`
//! and `review_activity` fields these methods own are `pub(crate)` for
//! the same reason `pool` is: so this sibling module can reach them
//! without a wrapper. Store IO lives in [`crate::store::review`]; the
//! host-native tool surface in [`crate::mcp::review`].

use std::collections::HashMap;
use std::sync::Arc;

use serde::Serialize;

use forge_primitives::review::{
    HtmlAnchor, ReviewAuthor, ReviewSet, ReviewSide, is_doc_scope, is_tree_scope,
};
use forge_primitives::{ReviewStatus, ReviewThread};

use crate::protocol::SessionUpdate;
use crate::target::SessionSlot;
use crate::workspace::Workspace;

/// One row of `review__list`: a submitted review plus its member-comment
/// tally by state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ReviewSummary {
    pub review_id: String,
    pub number: u32,
    pub summary: Option<String>,
    pub created_at: String,
    pub comment_count: usize,
    pub open: usize,
    pub addressed: usize,
    pub resolved: usize,
    pub outdated: usize,
}

/// `review__get`: a review's overview plus the comments filed under it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ReviewDetail {
    pub review_id: String,
    pub number: u32,
    pub summary: Option<String>,
    pub comments: Vec<ReviewCommentView>,
}

/// One comment in `review__get`, carrying the anchored code so the thread
/// can locate the spot regardless of the comment's diff scope (a
/// commit-scoped comment's line may not match the current working tree).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ReviewCommentView {
    pub comment_id: String,
    pub file: String,
    pub line: u32,
    pub side: &'static str,
    pub status: &'static str,
    /// The captured lines around the anchored spot
    /// ([`forge_primitives::review::ReviewAnchor::context`]), so a shifted
    /// line number still locates the code the comment refers to.
    pub context: Vec<String>,
    /// The anchored element's hybrid anchor on an HTML or SVG document
    /// thread, so the reader has the author key, label and display path
    /// beside the quoted element text; `None` on code, tree and Markdown
    /// document threads.
    pub html: Option<HtmlAnchor>,
    pub thread: Vec<ReviewTurnView>,
}

/// One turn in a comment thread: `author` is `"you"` for the reviewer or
/// the agent's label for a thread reply. `review` is the number of the
/// review that sealed the turn, so a thread spanning several rounds shows
/// which turns belong to which; `None` on agent replies and on a turn no
/// review has sealed yet.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ReviewTurnView {
    pub author: String,
    pub text: String,
    pub at: String,
    pub review: Option<u32>,
}

/// What `review__reply` and `review__resolve` answer with: where the
/// comment is anchored and the review round its latest turn belongs to,
/// alongside the state it now holds. `number` is the review's 1-based
/// ordinal, null while the thread is filed in no round.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CommentAnchorView {
    pub comment_id: String,
    pub file: String,
    pub line: u32,
    pub side: &'static str,
    pub status: &'static str,
    pub number: Option<u32>,
    /// The anchored element's hybrid anchor on an HTML or SVG document
    /// thread; `None` on code, tree and Markdown document threads.
    pub html: Option<HtmlAnchor>,
}

/// Build the anchor echo for `thread`, whose state just became `status`.
pub(crate) fn comment_anchor(
    thread: &ReviewThread,
    reviews: &[ReviewSet],
    status: ReviewStatus,
) -> CommentAnchorView {
    CommentAnchorView {
        comment_id: thread.id.clone(),
        file: thread.anchor.path.clone(),
        line: thread.anchor.line,
        side: side_str(thread.anchor.side),
        status: status_str(status),
        number: thread
            .latest_review()
            .and_then(|id| reviews.iter().find(|r| r.id == id).map(|r| r.number)),
        html: thread.anchor.html.clone(),
    }
}

/// One thread review action recorded during a turn, accumulated per
/// caller and drained at the turn's end into a single notice per review.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ReviewActivity {
    pub project: String,
    pub branch: String,
    pub review_id: String,
    /// `true` for a reply, `false` for a resolve.
    pub replied: bool,
}

/// The reviewer-facing one-line summary a thread's review turn produces:
/// `thread addressed review #N - A replied, B resolved, C open. Open /diff.`
/// `open` is the review's current open-comment count after the turn, and
/// `scope` names the review itself, because **each scope's comments open in
/// a door of their own**: the document viewer, the files page, or the diff
/// overlay (the orchestrator's gate, 2026-10-17: a tree scope pointed at `/diff`,
/// which never carries one - the same hole the doc scope's door had closed).
pub(crate) fn notice_message(
    number: u32,
    replied: usize,
    resolved: usize,
    open: usize,
    scope: &str,
) -> String {
    let door = if forge_primitives::review::is_doc_scope(scope) {
        "Open the document."
    } else if forge_primitives::review::is_tree_scope(scope) {
        "Open the files page."
    } else {
        "Open /diff."
    };
    format!(
        "thread addressed review #{number} - {replied} replied, {resolved} resolved, \
         {open} open. {door}"
    )
}

fn side_str(side: ReviewSide) -> &'static str {
    match side {
        ReviewSide::Old => "old",
        ReviewSide::New => "new",
    }
}

fn status_str(status: ReviewStatus) -> &'static str {
    match status {
        ReviewStatus::Open => "open",
        ReviewStatus::Addressed => "addressed",
        ReviewStatus::Resolved => "resolved",
        ReviewStatus::Outdated => "outdated",
    }
}

fn author_str(author: &ReviewAuthor) -> String {
    match author {
        ReviewAuthor::User => "you".to_owned(),
        ReviewAuthor::Agent { label } => label.clone(),
    }
}

/// Build the `review__list` rows for `reviews` given every thread on the
/// branch, newest review first. A review's members are the threads with a
/// turn filed into it, so a thread the reviewer replied on across rounds
/// counts under each of them.
pub(crate) fn summarize(reviews: &[ReviewSet], threads: &[ReviewThread]) -> Vec<ReviewSummary> {
    reviews
        .iter()
        .rev()
        .map(|review| {
            let (mut open, mut addressed, mut resolved, mut outdated) = (0, 0, 0, 0);
            let mut count = 0;
            for t in threads.iter().filter(|t| t.is_in_review(&review.id)) {
                count += 1;
                match t.status {
                    ReviewStatus::Open => open += 1,
                    ReviewStatus::Addressed => addressed += 1,
                    ReviewStatus::Resolved => resolved += 1,
                    ReviewStatus::Outdated => outdated += 1,
                }
            }
            ReviewSummary {
                review_id: review.id.clone(),
                number: review.number,
                summary: review.summary.clone(),
                created_at: review.created_at.clone(),
                comment_count: count,
                open,
                addressed,
                resolved,
                outdated,
            }
        })
        .collect()
}

/// Build the `review__get` detail for `review_id`, or `None` when no such
/// review exists on the branch.
pub(crate) fn detail(
    reviews: &[ReviewSet],
    threads: &[ReviewThread],
    review_id: &str,
) -> Option<ReviewDetail> {
    let review = reviews.iter().find(|r| r.id == review_id)?;
    let comments = threads
        .iter()
        .filter(|t| t.is_in_review(review_id))
        .map(|t| comment_view(t, reviews))
        .collect();
    Some(ReviewDetail {
        review_id: review.id.clone(),
        number: review.number,
        summary: review.summary.clone(),
        comments,
    })
}

/// Map one thread to its `review__get` view. The whole conversation is
/// carried, not just the requested review's turns, so the thread reads a
/// later round with the earlier exchange as context; each turn's `review`
/// says which round it came from.
fn comment_view(thread: &ReviewThread, reviews: &[ReviewSet]) -> ReviewCommentView {
    ReviewCommentView {
        comment_id: thread.id.clone(),
        file: thread.anchor.path.clone(),
        line: thread.anchor.line,
        side: side_str(thread.anchor.side),
        status: status_str(thread.status),
        context: thread.anchor.context.clone(),
        html: thread.anchor.html.clone(),
        thread: thread
            .comments
            .iter()
            .map(|c| ReviewTurnView {
                author: author_str(&c.author),
                text: c.text.clone(),
                at: c.at.clone(),
                review: c
                    .review_id
                    .as_deref()
                    .and_then(|id| reviews.iter().find(|r| r.id == id).map(|r| r.number)),
            })
            .collect(),
    }
}

#[cfg(test)]
mod view_mapper_tests {
    use super::*;
    use forge_primitives::review::{ReviewAnchor, ReviewComment};

    fn review(id: &str, number: u32, summary: Option<&str>) -> ReviewSet {
        ReviewSet {
            id: id.to_owned(),
            number,
            summary: summary.map(str::to_owned),
            created_at: "2026-07-23T10:00:00Z".to_owned(),
        }
    }

    fn thread(id: &str, review_id: Option<&str>, status: ReviewStatus) -> ReviewThread {
        ReviewThread {
            id: id.to_owned(),
            anchor: ReviewAnchor {
                path: "src/x.rs".to_owned(),
                side: ReviewSide::New,
                line: 42,
                content_hash: 7,
                context: vec!["fn f() {".to_owned(), "    todo!()".to_owned()],
                base_ref: "main".to_owned(),
                html: None,
            },
            comments: vec![ReviewComment {
                author: ReviewAuthor::User,
                text: format!("look at {id}"),
                at: "2026-07-23T10:00:00Z".to_owned(),
                review_id: review_id.map(str::to_owned),
            }],
            status,
            created_at: "2026-07-23T10:00:00Z".to_owned(),
            updated_at: "2026-07-23T10:00:00Z".to_owned(),
            commit: None,
        }
    }

    #[test]
    fn summarize_tallies_members_newest_first() {
        let reviews = vec![review("r1", 1, Some("first")), review("r2", 2, None)];
        let threads = vec![
            thread("a", Some("r1"), ReviewStatus::Open),
            thread("b", Some("r1"), ReviewStatus::Addressed),
            thread("c", Some("r1"), ReviewStatus::Resolved),
            thread("d", Some("r2"), ReviewStatus::Outdated),
            thread("e", None, ReviewStatus::Open),
        ];
        let rows = summarize(&reviews, &threads);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].review_id, "r2", "newest review leads");
        assert_eq!(rows[0].comment_count, 1);
        assert_eq!(rows[0].outdated, 1);
        assert_eq!(rows[1].review_id, "r1");
        assert_eq!(rows[1].comment_count, 3, "the unfiled thread does not tally into r1");
        assert_eq!(rows[1].open, 1);
        assert_eq!(rows[1].addressed, 1);
        assert_eq!(rows[1].resolved, 1);
        assert_eq!(rows[1].summary.as_deref(), Some("first"));
    }

    #[test]
    fn detail_maps_comments_with_anchor_context() {
        let reviews = vec![review("r1", 1, Some("overview"))];
        let mut t = thread("a", Some("r1"), ReviewStatus::Addressed);
        t.anchor.side = ReviewSide::Old;
        t.comments.push(ReviewComment {
            author: ReviewAuthor::Agent { label: "implementer".to_owned() },
            text: "done".to_owned(),
            at: "2026-07-23T11:00:00Z".to_owned(),
            review_id: None,
        });
        let got = detail(&reviews, &[t], "r1").expect("review found");
        assert_eq!(got.number, 1);
        assert_eq!(got.summary.as_deref(), Some("overview"));
        assert_eq!(got.comments.len(), 1);
        let c = &got.comments[0];
        assert_eq!(c.comment_id, "a");
        assert_eq!(c.file, "src/x.rs");
        assert_eq!(c.line, 42);
        assert_eq!(c.side, "old");
        assert_eq!(c.status, "addressed");
        assert_eq!(c.context, vec!["fn f() {".to_owned(), "    todo!()".to_owned()]);
        assert_eq!(c.thread.len(), 2, "user comment + agent reply");
        assert_eq!(c.thread[0].author, "you");
        assert_eq!(c.thread[1].author, "implementer");
        assert_eq!(c.thread[1].text, "done");
    }

    /// A thread the reviewer replied on after the agent answered belongs to
    /// both rounds, and each round's view says which turn is new.
    #[test]
    fn detail_shows_a_multi_round_thread_under_every_review() {
        let reviews = vec![review("r1", 1, None), review("r2", 2, Some("round two"))];
        let mut t = thread("a", Some("r1"), ReviewStatus::Open);
        t.comments.push(ReviewComment {
            author: ReviewAuthor::Agent { label: "implementer".to_owned() },
            text: "done".to_owned(),
            at: "2026-07-23T11:00:00Z".to_owned(),
            review_id: None,
        });
        t.comments.push(ReviewComment {
            author: ReviewAuthor::User,
            text: "still not right".to_owned(),
            at: "2026-07-23T12:00:00Z".to_owned(),
            review_id: Some("r2".to_owned()),
        });
        let threads = [t];

        for (id, number) in [("r1", 1), ("r2", 2)] {
            let got = detail(&reviews, &threads, id).expect("review found");
            assert_eq!(got.number, number);
            assert_eq!(got.comments.len(), 1, "the thread is a member of {id}");
            assert_eq!(
                got.comments[0].thread.iter().map(|t| t.review).collect::<Vec<_>>(),
                vec![Some(1), None, Some(2)],
                "the whole conversation is carried, tagged by round",
            );
        }

        let rows = summarize(&reviews, &threads);
        assert_eq!(rows[0].comment_count, 1, "r2 counts it");
        assert_eq!(rows[1].comment_count, 1, "and so does r1");
    }

    #[test]
    fn detail_is_none_for_unknown_review() {
        let reviews = vec![review("r1", 1, None)];
        assert!(detail(&reviews, &[], "nope").is_none());
    }

    fn html_anchor() -> HtmlAnchor {
        HtmlAnchor {
            key: Some("pricing".to_owned()),
            quote: "Pricing starts at $10".to_owned(),
            prefix: "the page".to_owned(),
            suffix: "per month".to_owned(),
            occurrence: 1,
            label: "Pricing · p".to_owned(),
            path: "article#pricing > p:nth-of-type(2)".to_owned(),
        }
    }

    /// A document thread anchored to a rendered HTML or SVG element carries
    /// its hybrid anchor into `review__get`; a code or Markdown thread
    /// stays `None`.
    #[test]
    fn detail_carries_the_html_anchor_when_present_and_none_otherwise() {
        let reviews = vec![review("r1", 1, None)];
        let mut with_html = thread("a", Some("r1"), ReviewStatus::Open);
        with_html.anchor.html = Some(html_anchor());
        let plain = thread("b", Some("r1"), ReviewStatus::Open);

        let got = detail(&reviews, &[with_html, plain], "r1").expect("review found");
        assert_eq!(got.comments.len(), 2);
        assert_eq!(got.comments[0].html, Some(html_anchor()));
        assert_eq!(got.comments[1].html, None);
    }

    /// The reply/resolve anchor echo carries the same html anchor, so the
    /// thread can name the element it landed on.
    #[test]
    fn anchor_echo_carries_the_html_anchor_and_stays_none_without() {
        let reviews = vec![review("r1", 1, None)];
        let mut with_html = thread("a", Some("r1"), ReviewStatus::Addressed);
        with_html.anchor.html = Some(html_anchor());
        let echoed = comment_anchor(&with_html, &reviews, ReviewStatus::Resolved);
        assert_eq!(echoed.html, Some(html_anchor()));

        let plain = thread("b", Some("r1"), ReviewStatus::Addressed);
        assert_eq!(comment_anchor(&plain, &reviews, ReviewStatus::Resolved).html, None);
    }

    #[test]
    fn notice_message_reads_as_a_tally_line() {
        assert_eq!(
            notice_message(3, 2, 1, 4, "feat"),
            "thread addressed review #3 - 2 replied, 1 resolved, 4 open. Open /diff.",
        );
    }

    /// A document's review names the viewer as its door; `/diff` carries no
    /// doc scope, so pointing there would send the reader nowhere.
    #[test]
    fn notice_message_for_a_document_names_the_viewer() {
        let message = notice_message(1, 1, 0, 1, "doc:/proj/plan.md");
        assert!(message.contains("Open the document."), "{message}");
        assert!(!message.contains("/diff"), "{message}");
    }

    /// **A seat's tree has its own door too** (the orchestrator's gate, 2026-10-17):
    /// the files page carries the tree scope, and `/diff` never does.
    #[test]
    fn notice_message_for_a_seat_tree_names_the_files_page() {
        let message = notice_message(1, 1, 0, 1, "tree:Busytools/forge/orchestrator");
        assert!(message.contains("Open the files page."), "{message}");
        assert!(!message.contains("/diff"), "{message}");
    }
}

impl Workspace {
    /// Persisted review threads for `(project, branch)`, empty when the
    /// DB isn't open or the read fails. `project` is the forge.toml
    /// project NAME (worktree-agnostic). Query-style, so this is a direct
    /// method - review-thread persistence is local redb IO, not an
    /// agent-driving action that needs the `Command` bus.
    /// Load the persisted review threads for `(project, branch)`. `Ok`
    /// with an empty vec when the store isn't open or the branch has no
    /// row; `Err` with a display string when an existing row fails to
    /// decode / read, so the overlay can surface the failure instead of
    /// showing a silently-empty review pane.
    pub fn load_review_threads(
        &self,
        project: &str,
        branch: &str,
    ) -> Result<Vec<ReviewThread>, String> {
        let guard = self.db.lock();
        let Some(db) = guard.as_ref() else {
            return Ok(Vec::new());
        };
        crate::store::review::load(db, project, branch).map_err(|error| {
            tracing::warn!(
                target: "forge_workspace::review",
                %error,
                project = %project,
                branch = %branch,
                "loading review threads failed",
            );
            format!("{error:#}")
        })
    }

    /// Insert or replace one review thread by id in `(project, branch)`.
    /// Returns whether the write was confirmed - `false` when the store
    /// isn't open or the write failed, so the caller can leave the
    /// comment in the at-risk (not-yet-durable) bucket.
    pub fn upsert_review_thread(&self, project: &str, branch: &str, thread: ReviewThread) -> bool {
        let landed = {
            let guard = self.db.lock();
            let Some(db) = guard.as_ref() else {
                return false;
            };
            match crate::store::review::upsert(db, project, branch, thread) {
                Ok(()) => true,
                Err(error) => {
                    tracing::warn!(
                        target: "forge_workspace::review",
                        %error,
                        project = %project,
                        branch = %branch,
                        "upserting a review thread failed",
                    );
                    false
                }
            }
        };
        if landed {
            self.announce_reviews_changed(project, branch);
        }
        landed
    }

    /// Tell every subscriber that review rows under `(project, branch)`
    /// moved, so a connection holding the scope's seat re-reads it.
    ///
    /// **Announced after the write, never before**: a patch diffed against a
    /// store that has not taken the write would cross empty and leave the
    /// page reading the rows it already had.
    fn announce_reviews_changed(&self, project: &str, branch: &str) {
        self.update_tx.send(SessionUpdate::ReviewsChanged {
            project: project.to_owned(),
            branch: branch.to_owned(),
        });
    }

    /// Remove one review thread by id from `(project, branch)`. Returns
    /// whether a thread was removed - `false` when the store isn't open,
    /// the write failed, or no thread carried the id.
    pub fn delete_review_thread(&self, project: &str, branch: &str, id: &str) -> bool {
        let removed = {
            let guard = self.db.lock();
            let Some(db) = guard.as_ref() else {
                return false;
            };
            match crate::store::review::remove_thread(db, project, branch, id) {
                Ok(removed) => removed,
                Err(error) => {
                    tracing::warn!(
                        target: "forge_workspace::review",
                        %error,
                        project = %project,
                        branch = %branch,
                        "deleting a review thread failed",
                    );
                    false
                }
            }
        };
        if removed {
            self.announce_reviews_changed(project, branch);
        }
        removed
    }

    /// Set the status of one review thread by id, bumping its `updated_at`.
    pub fn set_review_thread_status(
        &self,
        project: &str,
        branch: &str,
        id: &str,
        status: ReviewStatus,
    ) {
        let landed = match self.db.lock().as_ref() {
            Some(db) => match crate::store::review::set_status(db, project, branch, id, status) {
                Ok(landed) => landed,
                Err(error) => {
                    tracing::warn!(
                        target: "forge_workspace::review",
                        %error,
                        project = %project,
                        branch = %branch,
                        id = %id,
                        "setting a review-thread status failed",
                    );
                    false
                }
            },
            None => false,
        };
        if landed {
            self.announce_reviews_changed(project, branch);
        }
    }

    /// Delete all of `(project, branch)`'s review state - threads and
    /// reviews together, in one transaction. Called on worktree teardown
    /// once the branch itself is gone, and by the boot sweep for a branch
    /// deleted since, so orphaned rows don't linger and a later branch
    /// reusing the name inherits nothing.
    pub fn delete_branch_review_state(&self, project: &str, branch: &str) {
        if let Some(db) = self.db.lock().as_ref()
            && let Err(error) = crate::store::review::delete_branch_state(db, project, branch)
        {
            tracing::warn!(
                target: "forge_workspace::review",
                %error,
                project = %project,
                branch = %branch,
                "deleting review state failed",
            );
        }
    }

    /// Branch refs a repo must hold before a majority-dead sweep of it is
    /// trusted.
    ///
    /// Measured against real clones, counting branch refs rather than
    /// names: a `--depth 1` or `--single-branch` clone holds two, its
    /// local head and the one remote-tracking ref it fetched, whatever
    /// those branches are called. A full clone of a four-branch repo
    /// holds five. Three sits in that gap.
    ///
    /// It has to be refs and not names. The name set over-includes on
    /// purpose, one phantom per slash, so `release/2.0/rc1` adds `2.0/rc1`
    /// and `rc1` beside itself and pushes a two-ref clone to three names -
    /// over the bound, guard silent. One slash is not enough to show it:
    /// `release/2.0` gives two names against two refs, which is why a
    /// test built on it passes whichever quantity the guard reads.
    ///
    /// Three is not a tuning knob, it is the only position where the
    /// guard exists. A solo repo - one `main`, no remote - knows ONE
    /// name, which is BELOW the shallow clone's two. So any value that
    /// spares the solo repo also spares the shallow clone, and lowering
    /// to two sweeps the shallow clone anyway. There is no threshold that
    /// separates them; a solo repo with most of its review branches
    /// merged is refused, and that is the cost of the guard rather than
    /// something to calibrate away.
    const MIN_POPULATED_REFS: usize = 3;

    /// Drop the review threads and reviews of every branch that no longer
    /// exists in the repo they were filed against, and report how many
    /// branches were cleared.
    ///
    /// Every branch is judged by exact membership in one listing per
    /// project - see [`forge_env::worktree::repo_branch_names`] for
    /// why a per-branch ref pattern cannot answer this. A project whose
    /// root does not answer as a work-tree root is skipped whole, as is
    /// one absent from `forge.toml`: there is nothing to check against.
    pub fn sweep_dead_review_branches(&self) -> usize {
        let mut cleared = 0;
        for view in self.list_projects() {
            let Some(repo) = forge_env::worktree::repo_branch_names(&view.path) else {
                continue;
            };
            let stored = {
                let guard = self.db.lock();
                // Workspace-wide, so a closed store ends the sweep rather
                // than skipping one project - every project after this
                // would fork two git processes to reach the same answer.
                let Some(db) = guard.as_ref() else {
                    return cleared;
                };
                match crate::store::review::stored_branches(db, &view.name) {
                    Ok(stored) => stored,
                    Err(error) => {
                        tracing::warn!(
                            target: "forge_workspace::review",
                            %error,
                            project = %view.name,
                            "review-branch sweep skipped: listing stored branches failed",
                        );
                        continue;
                    }
                }
            };
            // Claude puts a thread's worktree on `worktree-<label>`, which
            // does not exist until the worktree is created. Snapshotted
            // here, so it covers threads registered up to this point and
            // not the window from here to the delete. It is not a boot
            // race either: `live_threads` is still empty this early, the
            // only production insert being downstream of this call.
            let spawning: std::collections::HashSet<String> = self
                .list_live_threads(&view.key)
                .into_iter()
                .map(|thread| format!("worktree-{}", thread.label))
                .collect();
            let dead: Vec<&String> = stored
                .iter()
                // A doc scope is stored in the branch column and has no ref
                // by construction, so absence proves nothing about it; a
                // tree scope names a seat for the same reason.
                .filter(|branch| {
                    !is_doc_scope(branch)
                        && !is_tree_scope(branch)
                        && !repo.names.contains(*branch)
                        && !spawning.contains(*branch)
                })
                .collect();
            if dead.is_empty() {
                continue;
            }
            // **The denominator is the BRANCH-shaped entries only.** A doc
            // or tree scope can never be dead, so counting one in `stored`
            // waters down the majority-dead ratio and makes the shallow-
            // clone guard harder to earn than it reads - a repo whose pile
            // is half scopes is refused only at a much higher dead share
            // (the orchestrator's gate, 2026-10-17).
            let branches = stored
                .iter()
                .filter(|branch| !is_doc_scope(branch) && !is_tree_scope(branch))
                .count();
            if dead.len() * 2 > branches && repo.ref_count < Self::MIN_POPULATED_REFS {
                tracing::warn!(
                    target: "forge_workspace::review",
                    project = %view.name,
                    dead = dead.len(),
                    stored = stored.len(),
                    refs_seen = repo.ref_count,
                    "review-branch sweep refused: most of this project's stored branches read as dead against a repo that knows almost no branches, which is what a shallow or single-branch clone looks like; nothing deleted",
                );
                continue;
            }
            for branch in dead {
                let guard = self.db.lock();
                let Some(db) = guard.as_ref() else {
                    return cleared;
                };
                match crate::store::review::delete_branch_state(db, &view.name, branch) {
                    Ok(()) => {
                        tracing::info!(
                            target: "forge_workspace::review",
                            project = %view.name,
                            branch = %branch,
                            "dropped review state for a branch that no longer exists",
                        );
                        cleared += 1;
                    }
                    Err(error) => tracing::warn!(
                        target: "forge_workspace::review",
                        %error,
                        project = %view.name,
                        branch = %branch,
                        "dropping review state failed",
                    ),
                }
            }
        }
        cleared
    }

    /// Run [`Self::sweep_dead_review_branches`] off the startup path. Two
    /// `git` calls per project, both blocking, so it goes on the blocking
    /// pool rather than holding boot up.
    pub fn start_review_branch_sweep(self: &Arc<Self>) {
        let workspace = Arc::clone(self);
        tokio::task::spawn_blocking(move || {
            let cleared = workspace.sweep_dead_review_branches();
            if cleared > 0 {
                tracing::info!(
                    target: "forge_workspace::review",
                    cleared,
                    "review-branch sweep cleared orphaned branches",
                );
            }
        });
    }

    /// Load the submitted reviews for `(project, branch)`, oldest first.
    /// `Ok` with an empty vec when the store isn't open or the branch has
    /// no row; `Err` with a display string when an existing row fails to
    /// decode, so the overlay can surface the failure.
    pub fn load_reviews(
        &self,
        project: &str,
        branch: &str,
    ) -> Result<Vec<forge_primitives::ReviewSet>, String> {
        let guard = self.db.lock();
        let Some(db) = guard.as_ref() else {
            return Ok(Vec::new());
        };
        crate::store::review::load_reviews(db, project, branch).map_err(|error| {
            tracing::warn!(
                target: "forge_workspace::review",
                %error,
                project = %project,
                branch = %branch,
                "loading reviews failed",
            );
            format!("{error:#}")
        })
    }

    /// The branches under `project` that hold submitted reviews. `Ok`
    /// with an empty vec when the store isn't open; `Err` on a read
    /// failure. `review__list` asks this only after its own branch came
    /// back empty, so a review filed against another branch can't read
    /// as "no reviews".
    pub fn review_branches(&self, project: &str) -> Result<Vec<String>, String> {
        let guard = self.db.lock();
        let Some(db) = guard.as_ref() else {
            return Ok(Vec::new());
        };
        crate::store::review::review_branches(db, project).map_err(|error| {
            tracing::warn!(
                target: "forge_workspace::review",
                %error,
                project = %project,
                "listing review branches failed",
            );
            format!("{error:#}")
        })
    }

    /// Seal a new review for `(project, branch)`, filing the listed
    /// still-unfiled threads into it and appending it with the optional
    /// summary. Records `origin` as the notice target for the branch (the
    /// reviewer's session, so a later thread review-turn pings it). Returns
    /// the minted [`forge_primitives::ReviewSet`] (`None` when the store
    /// isn't open or the write failed) so the caller can surface its number.
    pub fn submit_review(
        &self,
        project: &str,
        branch: &str,
        summary: Option<String>,
        thread_ids: &[String],
        origin: SessionSlot,
    ) -> Option<forge_primitives::ReviewSet> {
        // Both paths take `db` first and `review_origin` second, one direction
        // only: this scopes the `db` guard to the store write and drops it
        // BEFORE taking `review_origin`, and `drain_review_activity` builds
        // its notices under brief `db` locks and takes `review_origin` last.
        // The AB-BA the concurrency test guards against needs both sides to
        // nest them the other way round - `review_origin` held across a db
        // lock and vice versa - which is what a regression here would be.
        let review = {
            let guard = self.db.lock();
            let db = guard.as_ref()?;
            match crate::store::review::submit_review(db, project, branch, summary, thread_ids) {
                Ok(review) => review,
                Err(error) => {
                    tracing::warn!(
                        target: "forge_workspace::review",
                        %error,
                        project = %project,
                        branch = %branch,
                        "submitting a review failed",
                    );
                    return None;
                }
            }
        };
        self.review_origin.lock().insert((project.to_owned(), branch.to_owned()), origin);
        self.announce_reviews_changed(project, branch);
        Some(review)
    }

    /// The `review__list` view for `(project, branch)`: submitted reviews
    /// with per-review comment tallies, newest first. `Ok` (possibly empty)
    /// when the store is closed or the branch has no reviews; `Err` when a
    /// stored row fails to decode, so the host-native tool surfaces the failure instead
    /// of a silent empty list.
    pub fn review_list(&self, project: &str, branch: &str) -> Result<Vec<ReviewSummary>, String> {
        let reviews = self.load_reviews(project, branch)?;
        let threads = self.load_review_threads(project, branch)?;
        Ok(summarize(&reviews, &threads))
    }

    /// The `review__get` view for one review on `(project, branch)`: its
    /// overview plus the comments filed under it, each carrying the
    /// anchored code. `Ok(None)` when no such review; `Err` on a decode
    /// failure.
    pub fn review_get(
        &self,
        project: &str,
        branch: &str,
        review_id: &str,
    ) -> Result<Option<ReviewDetail>, String> {
        let reviews = self.load_reviews(project, branch)?;
        let threads = self.load_review_threads(project, branch)?;
        Ok(detail(&reviews, &threads, review_id))
    }

    /// Append a thread reply to `comment_id` on `(project, branch)` and
    /// return the comment's anchor with the status after the append (Open
    /// -> Addressed; Resolved / Outdated unchanged). Records the reply in
    /// `caller`'s turn activity buffer so the reviewer is notified at turn
    /// end. `Err` when the store is closed, the write fails, or no comment
    /// with that id exists in this scope, so a stale or cross-branch id is
    /// rejected rather than silently ignored.
    pub fn review_reply(
        &self,
        caller: &SessionSlot,
        project: &str,
        branch: &str,
        comment_id: &str,
        author_label: &str,
        text: &str,
        at: &str,
    ) -> Result<CommentAnchorView, String> {
        let anchor = {
            let guard = self.db.lock();
            let db = guard.as_ref().ok_or_else(|| "review store is unavailable".to_owned())?;
            // The anchor is read BEFORE the write: a read failure then
            // means nothing has landed and a failure is honest. The same
            // read failing after the append would report a landed reply as
            // failed, and a retry would duplicate it.
            let (thread, reviews) = comment_anchor_parts(db, project, branch, comment_id)?;
            let status = crate::store::review::append_reply(
                db,
                project,
                branch,
                comment_id,
                author_label,
                text,
                at,
            )
            .map_err(|error| {
                tracing::warn!(
                    target: "forge_workspace::review",
                    %error,
                    project = %project,
                    branch = %branch,
                    comment_id = %comment_id,
                    "appending a review reply failed",
                );
                format!("{error:#}")
            })?;
            comment_anchor(&thread, &reviews, status)
        };
        self.announce_reviews_changed(project, branch);
        self.note_review_activity(caller, project, branch, comment_id, true);
        Ok(anchor)
    }

    /// Mark `comment_id` on `(project, branch)` Resolved and return the
    /// comment's anchor with its new status. Records the resolve in
    /// `caller`'s turn activity buffer. `Err` when the store is closed,
    /// the write fails, or no comment with that id exists in this scope.
    pub fn review_resolve(
        &self,
        caller: &SessionSlot,
        project: &str,
        branch: &str,
        comment_id: &str,
    ) -> Result<CommentAnchorView, String> {
        let anchor = {
            let guard = self.db.lock();
            let db = guard.as_ref().ok_or_else(|| "review store is unavailable".to_owned())?;
            // Read before the write, as `review_reply` does: a failure here
            // is reported before anything has landed.
            let (thread, reviews) = comment_anchor_parts(db, project, branch, comment_id)?;
            match crate::store::review::set_status(
                db,
                project,
                branch,
                comment_id,
                ReviewStatus::Resolved,
            ) {
                Ok(true) => {}
                Ok(false) => {
                    return Err(format!("no review comment {comment_id} on ({project}, {branch})"));
                }
                Err(error) => {
                    tracing::warn!(
                        target: "forge_workspace::review",
                        %error,
                        project = %project,
                        branch = %branch,
                        comment_id = %comment_id,
                        "resolving a review comment failed",
                    );
                    return Err(format!("{error:#}"));
                }
            }
            comment_anchor(&thread, &reviews, ReviewStatus::Resolved)
        };
        self.announce_reviews_changed(project, branch);
        self.note_review_activity(caller, project, branch, comment_id, false);
        Ok(anchor)
    }

    /// Append one review action to `caller`'s turn buffer, resolving the
    /// review the action answers - the latest round the comment has a turn
    /// in. An unfiled comment is skipped: there's no review to notify about.
    fn note_review_activity(
        &self,
        caller: &SessionSlot,
        project: &str,
        branch: &str,
        comment_id: &str,
        replied: bool,
    ) {
        let review_id = {
            let guard = self.db.lock();
            let Some(db) = guard.as_ref() else { return };
            match crate::store::review::find_thread_by_id(db, project, branch, comment_id) {
                Ok(Some(thread)) => thread.latest_review().map(str::to_owned),
                Ok(None) => None,
                Err(error) => {
                    tracing::warn!(
                        target: "forge_workspace::review",
                        %error,
                        "resolving a review comment's owning review failed",
                    );
                    None
                }
            }
        };
        let Some(review_id) = review_id else { return };
        self.review_activity.lock().entry(caller.clone()).or_default().push(ReviewActivity {
            project: project.to_owned(),
            branch: branch.to_owned(),
            review_id,
            replied,
        });
    }

    /// Drain `caller`'s accumulated review activity into one
    /// [`SessionUpdate::ReviewActivityNotice`] per touched review, routed to
    /// the review's submit origin. A review with no recorded origin is
    /// dropped (the reviewer still sees the state on `/diff` reopen) rather
    /// than mis-routed to the caller. Called at the caller's turn end so a
    /// multi-comment review turn produces a single batched tally instead of
    /// one line per reply. Empty when the caller took no review actions this
    /// turn.
    pub(crate) fn drain_review_activity(&self, caller: &SessionSlot) -> Vec<SessionUpdate> {
        // `review_activity` is this path's FIRST acquisition, while
        // `note_review_activity` takes `db` first and `review_activity`
        // second. Both release before their next acquisition, so no inversion
        // exists today - and a nesting of that pair the other way round would
        // be AB-BA exactly as the db / `review_origin` pair would, so keep
        // this side free of any db-locking call while the guard is held.
        let touches = { self.review_activity.lock().remove(caller).unwrap_or_default() };
        if touches.is_empty() {
            return Vec::new();
        }
        // Aggregate per review, preserving first-touched order.
        let mut order: Vec<String> = Vec::new();
        let mut by_review: HashMap<String, (String, String, usize, usize)> = HashMap::new();
        for touch in touches {
            let entry = by_review.entry(touch.review_id.clone()).or_insert_with(|| {
                order.push(touch.review_id.clone());
                (touch.project, touch.branch, 0, 0)
            });
            if touch.replied {
                entry.2 += 1;
            } else {
                entry.3 += 1;
            }
        }

        // Resolve each review's number + current open count via the store
        // (each `review_list` call takes `db` briefly and releases it) and
        // build its notice message BEFORE locking `review_origin`. Never
        // hold `review_origin` across a db-locking call - `submit_review`
        // locks db-then-origin, so the opposite order here would risk an
        // AB-BA deadlock.
        let mut messages: Vec<((String, String), usize, String)> = Vec::new();
        for review_id in order {
            let Some((project, branch, replied, resolved)) = by_review.remove(&review_id) else {
                continue;
            };
            let loaded = self.load_reviews(&project, &branch).and_then(|reviews| {
                self.load_review_threads(&project, &branch).map(|threads| (reviews, threads))
            });
            let (reviews, threads) = match loaded {
                Ok(pair) => pair,
                Err(error) => {
                    // Surface the decode / IO failure rather than swallowing
                    // it into a silently-skipped notice.
                    tracing::warn!(
                        target: "forge_workspace::review",
                        %error,
                        project = %project,
                        branch = %branch,
                        "review-activity notice skipped: loading reviews failed",
                    );
                    continue;
                }
            };
            let rows = summarize(&reviews, &threads);
            let Some(summary) = rows.into_iter().find(|s| s.review_id == review_id) else {
                continue;
            };
            // Branch-wide, not per-review: the reviewer's badge counts every
            // answer still owed a look on the branch they are on.
            let waiting = threads.iter().filter(|t| t.awaits_reviewer()).count();
            let message = notice_message(summary.number, replied, resolved, summary.open, &branch);
            messages.push(((project, branch), waiting, message));
        }

        // Map each review to its notice target under a short `review_origin`
        // lock (no db lock held here). When no origin was recorded (e.g. the
        // review was submitted before a restart - the map is in-memory only),
        // DROP the notice rather than falling back to the caller: routing a
        // "thread addressed review #N" line into the thread's own chat is
        // worse than not firing. The reviewer still sees the state on /diff
        // reopen (it persists in the store).
        let origins = self.review_origin.lock();
        messages
            .into_iter()
            .filter_map(|(scope, waiting, message)| {
                if let Some(key) = origins.get(&scope) {
                    Some(SessionUpdate::ReviewActivityNotice {
                        key: key.clone(),
                        branch: scope.1.clone(),
                        waiting,
                        message,
                    })
                } else {
                    tracing::debug!(
                        target: "forge_workspace::review",
                        project = %scope.0,
                        branch = %scope.1,
                        caller = %caller.display(),
                        "review-activity notice dropped: no submit origin recorded",
                    );
                    None
                }
            })
            .collect()
    }
}

/// The thread a reply or resolve names, and the branch's reviews: the
/// parts an anchor echo is built from. Read before the write, so a
/// failure cannot make a landed write look failed - and both calls
/// double as the "no such comment" check, whose error the result would
/// otherwise only surface as a missing thread.
fn comment_anchor_parts(
    db: &crate::store::Db,
    project: &str,
    branch: &str,
    comment_id: &str,
) -> Result<
    (forge_primitives::review::ReviewThread, Vec<forge_primitives::review::ReviewSet>),
    String,
> {
    let missing = || format!("no review comment {comment_id} on ({project}, {branch})");
    let thread = crate::store::review::find_thread_by_id(db, project, branch, comment_id)
        .map_err(|error| format!("{error:#}"))?
        .ok_or_else(missing)?;
    let reviews = crate::store::review::load_reviews(db, project, branch)
        .map_err(|error| format!("{error:#}"))?;
    Ok((thread, reviews))
}

#[cfg(test)]
mod tests {
    use super::*;

    use tempfile::tempdir;

    /// Seed a branch's thread set straight into the store, timestamps and
    /// all - the per-thread write path stamps `updated_at` to now, which
    /// several of these tests read back.
    fn seed(ws: &Workspace, project: &str, branch: &str, threads: &[ReviewThread]) {
        let db = ws.db.lock();
        crate::store::review::save(db.as_ref().expect("test db present"), project, branch, threads)
            .expect("seed threads");
    }

    #[test]
    fn review_thread_crud_round_trips_through_the_workspace() {
        use forge_primitives::review::ReviewStatus;
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.install_db_for_test(
            crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"),
        );

        assert!(ws.load_review_threads("forge", "feat").expect("load").is_empty(), "empty on miss");

        ws.upsert_review_thread("forge", "feat", sweep_thread("a"));
        ws.upsert_review_thread("forge", "feat", sweep_thread("b"));
        assert_eq!(ws.load_review_threads("forge", "feat").expect("load").len(), 2);

        ws.set_review_thread_status("forge", "feat", "a", ReviewStatus::Resolved);
        let loaded = ws.load_review_threads("forge", "feat").expect("load");
        assert_eq!(loaded.iter().find(|t| t.id == "a").expect("a").status, ReviewStatus::Resolved);
        assert_eq!(loaded.iter().find(|t| t.id == "b").expect("b").status, ReviewStatus::Open);

        // A different (project, branch) is scoped separately.
        seed(&ws, "forge", "other", &[sweep_thread("c")]);
        assert_eq!(
            ws.load_review_threads("forge", "feat").expect("load").len(),
            2,
            "other branch is isolated"
        );
        assert_eq!(ws.load_review_threads("forge", "other").expect("load").len(), 1);

        ws.delete_branch_review_state("forge", "feat");
        assert!(
            ws.load_review_threads("forge", "feat").expect("load").is_empty(),
            "teardown clears the branch"
        );
        assert_eq!(
            ws.load_review_threads("forge", "other").expect("load").len(),
            1,
            "delete is scoped"
        );
    }

    /// A workspace review write announces `ReviewsChanged` with the scope it
    /// landed on, so a subscriber re-reads the rows that moved. Every
    /// announcing write is checked, and each refusal or no-op announces
    /// nothing.
    #[test]
    fn a_review_write_announces_reviews_changed_for_its_scope() {
        type ReviewWrite = fn(&Workspace, &SessionSlot, &SessionSlot);

        let drain_changed = |rx: &mut tokio::sync::mpsc::UnboundedReceiver<crate::SeatUpdate>| {
            let mut changed = Vec::new();
            while let Ok(frame) = rx.try_recv() {
                if let SessionUpdate::ReviewsChanged { project, branch } = &*frame.update {
                    changed.push((project.clone(), branch.clone()));
                }
            }
            changed
        };

        let expected = vec![("forge".to_owned(), "feat".to_owned())];

        let landing: [(&str, ReviewWrite); 6] = [
            ("upsert", |ws, _caller, _origin| {
                assert!(
                    ws.upsert_review_thread("forge", "feat", sweep_thread("a")),
                    "the review write lands on the open store",
                );
            }),
            ("delete", |ws, _caller, _origin| {
                seed(ws, "forge", "feat", &[sweep_thread("a")]);
                assert!(
                    ws.delete_review_thread("forge", "feat", "a"),
                    "deleting an existing thread lands on the open store",
                );
            }),
            ("set status", |ws, _caller, _origin| {
                seed(ws, "forge", "feat", &[sweep_thread("a")]);
                ws.set_review_thread_status(
                    "forge",
                    "feat",
                    "a",
                    forge_primitives::review::ReviewStatus::Resolved,
                );
                let loaded = ws.load_review_threads("forge", "feat").expect("load");
                assert_eq!(
                    loaded.iter().find(|t| t.id == "a").expect("a").status,
                    forge_primitives::review::ReviewStatus::Resolved,
                    "setting a thread's status lands on the open store",
                );
            }),
            ("submit", |ws, _caller, origin| {
                seed(ws, "forge", "feat", &[sweep_thread("a")]);
                ws.submit_review("forge", "feat", None, &["a".to_owned()], origin.clone())
                    .expect("submitting a review lands on the open store");
            }),
            ("reply", |ws, caller, _origin| {
                seed(ws, "forge", "feat", &[sweep_thread("a")]);
                ws.review_reply(
                    caller,
                    "forge",
                    "feat",
                    "a",
                    "implementer",
                    "fixed",
                    "2026-07-23T12:00:00Z",
                )
                .expect("replying to a comment lands on the open store");
            }),
            ("resolve", |ws, caller, _origin| {
                seed(ws, "forge", "feat", &[sweep_thread("a")]);
                ws.review_resolve(caller, "forge", "feat", "a")
                    .expect("resolving a comment lands on the open store");
            }),
        ];

        for (name, write) in landing {
            let dir = tempdir().expect("tempdir");
            let (ws, mut rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
            ws.install_db_for_test(
                crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"),
            );
            let caller = SessionSlot::from_str_for_test("review-writer");
            let origin = SessionSlot::from_str_for_test("reviewer");
            write(&ws, &caller, &origin);
            assert_eq!(
                drain_changed(&mut rx),
                expected,
                "{name}: the write announces its own project and branch once",
            );
        }

        let refused: [(&str, ReviewWrite); 6] = [
            ("upsert", |ws, _caller, _origin| {
                assert!(
                    !ws.upsert_review_thread("forge", "feat", sweep_thread("a")),
                    "upsert is refused when the store is unavailable",
                );
            }),
            ("delete", |ws, _caller, _origin| {
                assert!(
                    !ws.delete_review_thread("forge", "feat", "a"),
                    "delete is refused when the store is unavailable",
                );
            }),
            ("set status", |ws, _caller, _origin| {
                ws.set_review_thread_status(
                    "forge",
                    "feat",
                    "a",
                    forge_primitives::review::ReviewStatus::Resolved,
                );
            }),
            ("submit", |ws, _caller, origin| {
                assert!(
                    ws.submit_review("forge", "feat", None, &[], origin.clone()).is_none(),
                    "submit is refused when the store is unavailable",
                );
            }),
            ("reply", |ws, caller, _origin| {
                assert!(
                    ws.review_reply(
                        caller,
                        "forge",
                        "feat",
                        "a",
                        "implementer",
                        "fixed",
                        "2026-07-23T12:00:00Z",
                    )
                    .is_err(),
                    "reply is refused when the store is unavailable",
                );
            }),
            ("resolve", |ws, caller, _origin| {
                assert!(
                    ws.review_resolve(caller, "forge", "feat", "a").is_err(),
                    "resolve is refused when the store is unavailable",
                );
            }),
        ];

        for (name, write) in refused {
            let dir = tempdir().expect("tempdir");
            let (ws, mut rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
            let caller = SessionSlot::from_str_for_test("review-writer");
            let origin = SessionSlot::from_str_for_test("reviewer");
            write(&ws, &caller, &origin);
            assert!(drain_changed(&mut rx).is_empty(), "{name}: a refused write announces nothing");
        }

        let no_op: [(&str, ReviewWrite); 4] = [
            ("delete", |ws, _caller, _origin| {
                seed(ws, "forge", "feat", &[sweep_thread("a")]);
                assert!(
                    !ws.delete_review_thread("forge", "feat", "missing"),
                    "deleting a missing thread is a no-op",
                );
            }),
            ("set status", |ws, _caller, _origin| {
                seed(ws, "forge", "feat", &[sweep_thread("a")]);
                ws.set_review_thread_status(
                    "forge",
                    "feat",
                    "missing",
                    forge_primitives::review::ReviewStatus::Resolved,
                );
            }),
            ("reply", |ws, caller, _origin| {
                seed(ws, "forge", "feat", &[sweep_thread("a")]);
                assert!(
                    ws.review_reply(
                        caller,
                        "forge",
                        "feat",
                        "missing",
                        "implementer",
                        "fixed",
                        "2026-07-23T12:00:00Z",
                    )
                    .is_err(),
                    "replying to a missing comment is refused",
                );
            }),
            ("resolve", |ws, caller, _origin| {
                seed(ws, "forge", "feat", &[sweep_thread("a")]);
                assert!(
                    ws.review_resolve(caller, "forge", "feat", "missing").is_err(),
                    "resolving a missing comment is refused",
                );
            }),
        ];

        for (name, write) in no_op {
            let dir = tempdir().expect("tempdir");
            let (ws, mut rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
            ws.install_db_for_test(
                crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"),
            );
            let caller = SessionSlot::from_str_for_test("review-writer");
            let origin = SessionSlot::from_str_for_test("reviewer");
            write(&ws, &caller, &origin);
            assert!(drain_changed(&mut rx).is_empty(), "{name}: a no-op write announces nothing");
        }
    }

    fn sweep_git(dir: &std::path::Path, args: &[&str]) {
        let out =
            std::process::Command::new("git").arg("-C").arg(dir).args(args).output().expect("git");
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    /// A repo at `dir` on `branch`, with one commit so HEAD resolves.
    /// `git init -b` needs git 2.28; CI runs 2.25, hence `symbolic-ref`.
    fn sweep_init_repo(dir: &std::path::Path, branch: &str) {
        sweep_git(dir, &["init", "-q"]);
        sweep_git(dir, &["symbolic-ref", "HEAD", &format!("refs/heads/{branch}")]);
        sweep_git(dir, &["config", "user.email", "test@example.com"]);
        sweep_git(dir, &["config", "user.name", "Test"]);
        sweep_git(dir, &["config", "commit.gpgsign", "false"]);
        std::fs::write(dir.join("README.md"), "hi\n").expect("write");
        sweep_git(dir, &["add", "."]);
        sweep_git(dir, &["commit", "-q", "-m", "init"]);
    }

    /// `origin/HEAD` as a clone leaves it: a symref, not a plain ref.
    /// The distinction is what the population count turns on.
    fn sweep_symref_head(root: &std::path::Path, target: &str) {
        sweep_git(root, &["update-ref", &format!("refs/remotes/origin/{target}"), "HEAD"]);
        sweep_git(
            root,
            &["symbolic-ref", "refs/remotes/origin/HEAD", &format!("refs/remotes/origin/{target}")],
        );
    }

    fn sweep_thread(id: &str) -> forge_primitives::review::ReviewThread {
        use forge_primitives::review::{
            ReviewAnchor, ReviewAuthor, ReviewComment, ReviewSide, ReviewStatus, ReviewThread,
        };
        ReviewThread {
            id: id.to_owned(),
            anchor: ReviewAnchor {
                path: "src/x.rs".to_owned(),
                side: ReviewSide::New,
                line: 1,
                content_hash: 1,
                context: vec!["ctx".to_owned()],
                base_ref: "main".to_owned(),
                html: None,
            },
            comments: vec![ReviewComment {
                author: ReviewAuthor::User,
                text: "look".to_owned(),
                at: "2026-07-19T10:00:00Z".to_owned(),
                review_id: None,
            }],
            status: ReviewStatus::Open,
            created_at: "2026-07-19T10:00:00Z".to_owned(),
            updated_at: "2026-07-19T10:00:00Z".to_owned(),
            commit: None,
        }
    }

    /// A workspace with the store open and one project rooted at `root`.
    fn sweep_ws(
        dir: &std::path::Path,
        name: &str,
        root: &std::path::Path,
    ) -> (Arc<Workspace>, tokio::sync::mpsc::UnboundedReceiver<crate::SeatUpdate>) {
        let (ws, rx) = Workspace::testing_stub_with_config_dir(dir.to_owned());
        ws.install_db_for_test(crate::store::Db::open(&dir.join("db.redb")).expect("open db"));
        ws.seed_test_project(name, &root.to_string_lossy());
        (ws, rx)
    }

    fn sweep_has_state(ws: &Arc<Workspace>, project: &str, branch: &str) -> bool {
        !ws.load_review_threads(project, branch).expect("load").is_empty()
            || !ws.load_reviews(project, branch).expect("load").is_empty()
    }

    /// Rows outlive the thread that wrote them on purpose, so the only
    /// thing that may clear them is the branch itself being gone. A
    /// remote-tracking ref counts as present - the local head is routinely
    /// deleted after a push while the PR is still open. And judgement is
    /// exact membership, not a ref pattern: `fix` and `fix/renamed` cannot
    /// coexist in git, so a stored `fix` beside a live `fix/renamed` means
    /// `fix` was deleted, where a pattern lookup would have matched its
    /// replacement and spared it forever.
    #[test]
    fn the_sweep_clears_dead_branches_and_spares_every_live_one() {
        let dir = tempdir().expect("tempdir");
        let root = dir.path().join("myproj");
        std::fs::create_dir_all(&root).expect("mkdir");
        sweep_init_repo(&root, "main");
        for branch in ["feat/live", "feat/second", "feat/third", "fix/renamed"] {
            sweep_git(&root, &["branch", branch]);
        }
        sweep_git(&root, &["update-ref", "refs/remotes/origin/feat/pushed", "HEAD"]);

        let (ws, _rx) = sweep_ws(dir.path(), "myproj", &root);
        let reviewer = SessionSlot::from_str_for_test("orchestrator-uuid");
        // Four live to three dead, so the pass stays under the refusal
        // bound - a sweep is meant to be a trickle, and the ratio that
        // trips the bound is asserted separately.
        for branch in
            ["feat/live", "feat/second", "feat/third", "feat/pushed", "feat/merged", "fix"]
        {
            seed(&ws, "myproj", branch, &[sweep_thread("a")]);
            ws.submit_review("myproj", branch, None, &["a".to_owned()], reviewer.clone())
                .expect("submit");
        }
        // Threads drafted but never submitted: no reviews row at all.
        seed(&ws, "myproj", "feat/drafts", &[sweep_thread("d")]);

        assert_eq!(ws.sweep_dead_review_branches(), 3, "feat/merged, fix and feat/drafts");

        assert!(sweep_has_state(&ws, "myproj", "feat/live"), "a local head survives");
        assert!(sweep_has_state(&ws, "myproj", "feat/second"), "so do the other live ones");
        assert!(sweep_has_state(&ws, "myproj", "feat/third"), "so do the other live ones");
        assert!(sweep_has_state(&ws, "myproj", "feat/pushed"), "a remote-tracking ref survives");
        assert!(!sweep_has_state(&ws, "myproj", "feat/merged"), "no ref anywhere, cleared");
        assert!(!sweep_has_state(&ws, "myproj", "fix"), "fix/renamed is not fix");
        assert!(!sweep_has_state(&ws, "myproj", "feat/drafts"), "drafts go with their branch");
    }

    /// A store the sweep cannot check against is left alone. With no repo
    /// there is nothing to be absent from, and reading that as absence
    /// would clear every row the project has.
    #[test]
    fn the_sweep_spares_a_project_it_cannot_check() {
        let dir = tempdir().expect("tempdir");
        let root = dir.path().join("plainproj");
        std::fs::create_dir_all(&root).expect("mkdir");

        let (ws, _rx) = sweep_ws(dir.path(), "plainproj", &root);
        seed(&ws, "plainproj", "feat/x", &[sweep_thread("a")]);

        assert_eq!(ws.sweep_dead_review_branches(), 0, "nothing to verify, nothing to clear");
        assert!(sweep_has_state(&ws, "plainproj", "feat/x"));
    }

    /// The case no per-branch check can catch: git succeeds, the path is
    /// right, and the branches really are absent from the ref set it can
    /// see. A shallow or `--single-branch` clone knows two names - its own
    /// branch, and `HEAD` via `origin/HEAD` - so the ref count is what
    /// tells it apart from a large but genuine cleanup.
    #[test]
    fn the_sweep_refuses_a_repo_that_knows_almost_no_branches() {
        let dir = tempdir().expect("tempdir");
        let root = dir.path().join("recloned");
        std::fs::create_dir_all(&root).expect("mkdir");
        sweep_init_repo(&root, "main");
        sweep_symref_head(&root, "main");

        let (ws, _rx) = sweep_ws(dir.path(), "recloned", &root);
        for branch in ["feat/a", "feat/b", "feat/c"] {
            seed(&ws, "recloned", branch, &[sweep_thread("a")]);
        }

        assert_eq!(ws.sweep_dead_review_branches(), 0, "refused, not swept");
        for branch in ["feat/a", "feat/b", "feat/c"] {
            assert!(sweep_has_state(&ws, "recloned", branch), "{branch} kept");
        }
    }

    /// **A doc scope is not a branch, and the sweep must not read it as a
    /// dead one.** The scope is stored in the branch column, so a document
    /// whose threads should survive a boot is exactly the row a naive
    /// sweep deletes: no repo has a ref named `doc:/Users/.../plan.md`.
    #[test]
    fn the_sweep_spares_a_doc_scope() {
        let dir = tempdir().expect("tempdir");
        let root = dir.path().join("docproj");
        std::fs::create_dir_all(&root).expect("mkdir");
        sweep_init_repo(&root, "main");
        for branch in ["feat/live", "feat/second", "feat/third"] {
            sweep_git(&root, &["branch", branch]);
        }

        let (ws, _rx) = sweep_ws(dir.path(), "docproj", &root);
        for branch in ["feat/live", "feat/second", "feat/third"] {
            seed(&ws, "docproj", branch, &[sweep_thread("a")]);
        }
        let doc_scope = forge_primitives::review::doc_scope_ref("/Users/me/proj/docs/plan.md");
        seed(&ws, "docproj", &doc_scope, &[sweep_thread("d")]);

        assert_eq!(
            ws.sweep_dead_review_branches(),
            0,
            "three live branches and a document: nothing is dead",
        );
        assert!(
            sweep_has_state(&ws, "docproj", &doc_scope),
            "the document's threads survive a boot",
        );
    }

    /// **A scope does not count as a branch in the refusal's ratio** (the
    /// orchestrator's gate, 2026-10-17): two dead branches against a repo that
    /// knows almost none is the shallow-clone shape the guard exists for,
    /// and scopes sharing the branch column must not water the majority
    /// down until it sweeps - which is exactly what they did: with the
    /// scopes counted, `4 > 4` failed and the guard stayed silent.
    #[test]
    fn the_sweep_refusal_counts_branch_entries_only() {
        let dir = tempdir().expect("tempdir");
        let root = dir.path().join("scoped");
        std::fs::create_dir_all(&root).expect("mkdir");
        sweep_init_repo(&root, "main");
        sweep_symref_head(&root, "main");

        let (ws, _rx) = sweep_ws(dir.path(), "scoped", &root);
        for branch in ["feat/gone-a", "feat/gone-b"] {
            seed(&ws, "scoped", branch, &[sweep_thread("a")]);
        }
        let doc = forge_primitives::review::doc_scope_ref("/Users/me/proj/docs/plan.md");
        seed(&ws, "scoped", &doc, &[sweep_thread("d")]);
        let tree = forge_primitives::review::tree_scope_ref(&SessionSlot::from_str_for_test(
            "Busytools/forge/orchestrator",
        ));
        seed(&ws, "scoped", &tree, &[sweep_thread("t")]);

        assert_eq!(
            ws.sweep_dead_review_branches(),
            0,
            "every branch dead against a repo that knows almost none: refused",
        );
        for branch in ["feat/gone-a", "feat/gone-b"] {
            assert!(sweep_has_state(&ws, "scoped", branch), "{branch} kept");
        }
        assert!(sweep_has_state(&ws, "scoped", &doc), "and the scopes, of course");
        assert!(sweep_has_state(&ws, "scoped", &tree), "both of them");
    }

    /// **A tree scope names a SEAT, not a ref, and the sweep must not read
    /// it as a dead branch.** A seat's tree threads follow the seat - a
    /// thread's worktree, the orchestrator's checkout - so no repo ref will ever
    /// carry the scope's name; without the guard the sweep deletes the
    /// files page's review the first time it runs.
    #[test]
    fn the_sweep_spares_a_tree_scope() {
        let dir = tempdir().expect("tempdir");
        let root = dir.path().join("treews");
        std::fs::create_dir_all(&root).expect("mkdir");
        sweep_init_repo(&root, "main");
        sweep_git(&root, &["branch", "feat/live"]);

        let (ws, _rx) = sweep_ws(dir.path(), "treews", &root);
        seed(&ws, "treews", "feat/live", &[sweep_thread("a")]);
        let slot = SessionSlot::thread("Busytools", "treews", "sweeper");
        let tree_scope = forge_primitives::review::tree_scope_ref(&slot);
        seed(&ws, "treews", &tree_scope, &[sweep_thread("t")]);

        assert_eq!(
            ws.sweep_dead_review_branches(),
            0,
            "one live branch and a seat's tree: nothing is dead",
        );
        assert!(
            sweep_has_state(&ws, "treews", &tree_scope),
            "the seat's tree threads survive a boot",
        );
    }

    /// The accumulation #598 exists to clear IS the dead set, so a bound
    /// keyed on the ratio alone would refuse hardest on the store it was
    /// written for. A repo full of refs is a real cleanup however lopsided
    /// the ratio.
    #[test]
    fn the_sweep_clears_a_long_backlog_when_the_repo_is_well_populated() {
        let dir = tempdir().expect("tempdir");
        let root = dir.path().join("busy");
        std::fs::create_dir_all(&root).expect("mkdir");
        sweep_init_repo(&root, "main");
        for branch in ["feat/live", "feat/second", "feat/third"] {
            sweep_git(&root, &["branch", branch]);
        }

        let (ws, _rx) = sweep_ws(dir.path(), "busy", &root);
        // Eight long-merged branches against one live one: the ratio is
        // lopsided, the repo is not.
        for n in 0..8 {
            seed(&ws, "busy", &format!("feat/merged-{n}"), &[sweep_thread("a")]);
        }
        seed(&ws, "busy", "feat/live", &[sweep_thread("b")]);

        assert_eq!(ws.sweep_dead_review_branches(), 8, "the backlog is what this is for");
        assert!(sweep_has_state(&ws, "busy", "feat/live"));
    }

    /// Both halves are required. A repo that knows few branches is only
    /// refused when most of the store reads dead against it - one merged
    /// branch beside a live one is an ordinary tidy-up, and a small local
    /// repo is still allowed to have it swept.
    #[test]
    fn a_sparse_repo_still_sweeps_when_only_a_minority_reads_dead() {
        let dir = tempdir().expect("tempdir");
        let root = dir.path().join("small");
        std::fs::create_dir_all(&root).expect("mkdir");
        sweep_init_repo(&root, "main");
        sweep_symref_head(&root, "main");

        let (ws, _rx) = sweep_ws(dir.path(), "small", &root);
        seed(&ws, "small", "main", &[sweep_thread("a")]);
        seed(&ws, "small", "feat/merged", &[sweep_thread("b")]);

        assert_eq!(ws.sweep_dead_review_branches(), 1, "one of two dead is not a majority");
        assert!(sweep_has_state(&ws, "small", "main"), "the live branch keeps its state");
        assert!(!sweep_has_state(&ws, "small", "feat/merged"));
    }

    /// Where the threshold sits, and that a symref is not counted toward
    /// it. Both poles use local heads only, so `names` and `ref_count`
    /// coincide here - this pins the position, NOT which of the two the
    /// guard reads; the slash test below is the only thing that does
    /// that.
    #[test]
    fn the_refusal_threshold_sits_between_two_and_three_branch_refs() {
        let scenario = |name: &str, extra_branches: usize| {
            let dir = tempdir().expect("tempdir");
            let root = dir.path().join(name);
            std::fs::create_dir_all(&root).expect("mkdir");
            sweep_init_repo(&root, "main");
            sweep_symref_head(&root, "main");
            for n in 0..extra_branches {
                sweep_git(&root, &["branch", &format!("feat/keep-{n}")]);
            }
            let (ws, _rx) = sweep_ws(dir.path(), name, &root);
            for branch in ["feat/a", "feat/b"] {
                seed(&ws, name, branch, &[sweep_thread("a")]);
            }
            (dir, ws.sweep_dead_review_branches())
        };
        // The clone shape alone is two refs - the local head and the one
        // remote-tracking branch its symref points at. Under the bound.
        let (_d1, under) = scenario("bare", 0);
        assert_eq!(under, 0, "two branch refs is not enough to trust a majority-dead pass");
        // One more local head makes three, and the same ratio goes through.
        let (_d2, over) = scenario("populated", 1);
        assert_eq!(over, 2, "at three branch refs the same ratio sweeps");
    }

    /// The guard has to survive a rename. Each slash in a branch name
    /// adds a phantom suffix to the over-including name set, so
    /// `release/2.0/rc1` contributes `2.0/rc1` and `rc1` on top of
    /// itself: a guard reading that set as a population sees three where
    /// the clone holds two refs, stops firing, and deletes. The count is
    /// of refs and does not move when a branch is renamed.
    ///
    /// Two slash levels, not one - at one the name set and the ref count
    /// are both two, and the test passes whichever quantity the guard
    /// reads.
    #[test]
    fn a_slash_in_a_branch_name_does_not_switch_the_refusal_off() {
        let shallow_clone_shaped = |name: &str, default: &str| {
            let dir = tempdir().expect("tempdir");
            let root = dir.path().join(name);
            std::fs::create_dir_all(&root).expect("mkdir");
            sweep_init_repo(&root, default);
            // What `git clone --depth 1` leaves: the local head, one
            // remote-tracking ref, and origin/HEAD.
            sweep_git(&root, &["update-ref", &format!("refs/remotes/origin/{default}"), "HEAD"]);
            sweep_symref_head(&root, default);
            let (ws, _rx) = sweep_ws(dir.path(), name, &root);
            for branch in ["feat/a", "feat/b"] {
                seed(&ws, name, branch, &[sweep_thread("a")]);
            }
            (dir, ws.sweep_dead_review_branches())
        };
        let (_d1, plain) = shallow_clone_shaped("plain", "main");
        assert_eq!(plain, 0, "the shallow clone is refused");
        let (_d2, slashed) = shallow_clone_shaped("slashed", "release/2.0/rc1");
        assert_eq!(slashed, 0, "and renaming its default branch does not turn the guard off");
    }

    /// The boot wave and the kick dispatcher are creating thread worktrees
    /// at the moment the sweep runs, so a registered thread's branch being
    /// absent right now is routine rather than evidence it is gone.
    #[test]
    fn the_sweep_spares_a_branch_a_live_thread_has_yet_to_create() {
        let dir = tempdir().expect("tempdir");
        let root = dir.path().join("myproj");
        std::fs::create_dir_all(&root).expect("mkdir");
        sweep_init_repo(&root, "main");

        let (ws, _rx) = sweep_ws(dir.path(), "myproj", &root);
        let project_key =
            ws.list_projects().into_iter().find(|v| v.name == "myproj").expect("project").key;
        ws.insert_live_thread(
            &project_key,
            crate::ThreadEntry {
                label: "reviewer".to_owned(),
                charter: "review".to_owned(),
                slot: SessionSlot::from_str_for_test("thread-uuid"),
                session_id: None,
                spawn_nonce: crate::threads::test_spawn_nonce(),
                status: forge_primitives::ThreadLiveness::Spawning,
                spawned_at: std::time::SystemTime::UNIX_EPOCH,
                spawned_by: SessionSlot::from_str_for_test("orchestrator"),
                needs_tag: false,
                is_git_repo_at_spawn: true,
                cwd: None,
                diagnostic: None,
                kick: None,
            },
        );
        seed(&ws, "myproj", "worktree-reviewer", &[sweep_thread("a")]);

        assert_eq!(ws.sweep_dead_review_branches(), 0, "its worktree is still being created");
        assert!(sweep_has_state(&ws, "myproj", "worktree-reviewer"));
    }

    #[test]
    fn submit_review_files_listed_threads_through_the_workspace() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.install_db_for_test(
            crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"),
        );

        assert!(ws.load_reviews("forge", "feat").expect("load").is_empty(), "empty on miss");
        seed(&ws, "forge", "feat", &[sweep_thread("a"), sweep_thread("b"), sweep_thread("c")]);

        let filed = |id: &str| {
            ws.load_review_threads("forge", "feat")
                .expect("load")
                .into_iter()
                .find(|t| t.id == id)
                .expect("thread")
                .origin_review()
                .map(str::to_owned)
        };

        let origin = SessionSlot::from_str_for_test("reviewer");
        let r1 = ws
            .submit_review(
                "forge",
                "feat",
                Some("first".to_owned()),
                &["a".to_owned(), "b".to_owned()],
                origin.clone(),
            )
            .expect("submit mints a review");
        assert_eq!(r1.number, 1);
        assert_eq!(filed("a"), Some(r1.id.clone()), "a filed");
        assert_eq!(filed("b"), Some(r1.id.clone()), "b filed");
        assert_eq!(filed("c"), None, "c unlisted stays unfiled");
        assert_eq!(ws.load_reviews("forge", "feat").expect("load").len(), 1);

        let r2 =
            ws.submit_review("forge", "feat", None, &["c".to_owned()], origin).expect("submit 2");
        assert_eq!(r2.number, 2, "the number increments");
        assert_eq!(filed("a"), Some(r1.id.clone()), "a stays in r1");
        assert_eq!(filed("c"), Some(r2.id), "c filed into r2");
    }

    #[test]
    fn review_conversation_methods_round_trip_through_the_workspace() {
        use forge_primitives::review::{
            ReviewAnchor, ReviewAuthor, ReviewComment, ReviewSide, ReviewStatus, ReviewThread,
        };
        let make = |id: &str| ReviewThread {
            id: id.to_owned(),
            anchor: ReviewAnchor {
                path: "src/x.rs".to_owned(),
                side: ReviewSide::New,
                line: 12,
                content_hash: 1,
                context: vec!["fn f() {".to_owned()],
                base_ref: "main".to_owned(),
                html: None,
            },
            comments: vec![ReviewComment {
                author: ReviewAuthor::User,
                text: format!("look at {id}"),
                at: "2026-07-23T10:00:00Z".to_owned(),
                review_id: None,
            }],
            status: ReviewStatus::Open,
            created_at: "2026-07-23T10:00:00Z".to_owned(),
            updated_at: "2026-07-23T10:00:00Z".to_owned(),
            commit: None,
        };

        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.install_db_for_test(
            crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"),
        );
        seed(&ws, "forge", "feat", &[make("a"), make("b")]);
        let caller = SessionSlot::from_str_for_test("thread");
        let r1 = ws
            .submit_review(
                "forge",
                "feat",
                Some("overview".to_owned()),
                &["a".to_owned(), "b".to_owned()],
                SessionSlot::from_str_for_test("reviewer"),
            )
            .expect("submit");

        let list = ws.review_list("forge", "feat").expect("list");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].review_id, r1.id);
        assert_eq!(list[0].comment_count, 2);
        assert_eq!(list[0].open, 2);

        let detail = ws.review_get("forge", "feat", &r1.id).expect("get").expect("review present");
        assert_eq!(detail.comments.len(), 2);
        assert_eq!(detail.summary.as_deref(), Some("overview"));
        assert!(!detail.comments[0].context.is_empty(), "anchor context is handed back");

        let status = ws
            .review_reply(
                &caller,
                "forge",
                "feat",
                "a",
                "implementer",
                "fixed",
                "2026-07-23T12:00:00Z",
            )
            .expect("reply");
        assert_eq!(status.status, "addressed", "a reply flips Open -> Addressed");
        let list = ws.review_list("forge", "feat").expect("list");
        assert_eq!((list[0].open, list[0].addressed), (1, 1));

        ws.review_resolve(&caller, "forge", "feat", "a").expect("resolve");
        let list = ws.review_list("forge", "feat").expect("list");
        assert_eq!((list[0].addressed, list[0].resolved), (0, 1));

        // An unknown / cross-branch comment id is rejected, not a no-op -
        // for reply (append_reply path) and resolve (set_status path) alike.
        assert!(ws.review_reply(&caller, "forge", "feat", "missing", "x", "y", "z").is_err());
        assert!(ws.review_resolve(&caller, "forge", "feat", "missing").is_err());
        assert!(
            ws.review_reply(&caller, "forge", "other", "a", "x", "y", "z").is_err(),
            "reply: a lives on feat, not other",
        );
        assert!(
            ws.review_resolve(&caller, "forge", "other", "a").is_err(),
            "resolve: a lives on feat, not other",
        );
    }

    /// A reply and a resolve both answer with the comment's anchor and the
    /// review round its turn is filed in, so the caller can name the spot
    /// and the round instead of only the comment id.
    ///
    /// **`c-71` spans rounds and the branch runs on past it**: it is filed
    /// in rounds 1 and 2, and a third round then stamps nothing (`c-1`'s
    /// only turn is already filed), so the newest round exists and no
    /// comment is in it. The number must be the round this comment's
    /// LATEST turn is filed in (2) - the thread's first round reads 1 and
    /// the branch's newest reads 3, and both are wrong here. Its side is
    /// Old while the other fixture is New, so a hardcoded side fails too.
    #[test]
    fn reply_and_resolve_echo_the_comment_anchor() {
        use forge_primitives::review::{
            ReviewAnchor, ReviewAuthor, ReviewComment, ReviewSide, ReviewStatus, ReviewThread,
        };
        let thread = |id: &str, path: &str, line: u32, side: ReviewSide| ReviewThread {
            id: id.to_owned(),
            anchor: ReviewAnchor {
                path: path.to_owned(),
                side,
                line,
                content_hash: 1,
                context: vec!["const glyph = ...".to_owned()],
                base_ref: "main".to_owned(),
                html: None,
            },
            comments: vec![ReviewComment {
                author: ReviewAuthor::User,
                text: format!("look at {id}"),
                at: "2026-07-23T10:00:00Z".to_owned(),
                review_id: None,
            }],
            status: ReviewStatus::Open,
            created_at: "2026-07-23T10:00:00Z".to_owned(),
            updated_at: "2026-07-23T10:00:00Z".to_owned(),
            commit: None,
        };
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.install_db_for_test(
            crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"),
        );
        seed(
            &ws,
            "forge",
            "feat",
            &[
                thread("c-1", "src/other.rs", 3, ReviewSide::New),
                thread("c-71", "src/chat/units.ts", 919, ReviewSide::Old),
            ],
        );
        let reviewer = SessionSlot::from_str_for_test("reviewer");
        ws.submit_review(
            "forge",
            "feat",
            None,
            &["c-1".to_owned(), "c-71".to_owned()],
            reviewer.clone(),
        )
        .expect("first round seals both");
        // A fresh user turn on c-71, so the second round has something to
        // seal and the thread spans two rounds.
        let mut threads = ws.load_review_threads("forge", "feat").expect("load");
        let c71 = threads.iter_mut().find(|t| t.id == "c-71").expect("c-71 is there");
        c71.comments.push(ReviewComment {
            author: ReviewAuthor::User,
            text: "still unguarded".to_owned(),
            at: "2026-07-24T10:00:00Z".to_owned(),
            review_id: None,
        });
        seed(&ws, "forge", "feat", &threads);
        ws.submit_review("forge", "feat", None, &["c-71".to_owned()], reviewer.clone())
            .expect("second round");
        ws.submit_review("forge", "feat", None, &["c-1".to_owned()], reviewer)
            .expect("third round, c-71 in neither the first nor the last");
        let caller = SessionSlot::from_str_for_test("thread");

        let replied = ws
            .review_reply(&caller, "forge", "feat", "c-71", "implementer", "replay-only", "t")
            .expect("reply");
        assert_eq!(replied.comment_id, "c-71");
        assert_eq!(replied.file, "src/chat/units.ts", "the file the comment is anchored to");
        assert_eq!(replied.line, 919);
        assert_eq!(replied.side, "old", "the side the anchor holds, not a default");
        assert_eq!(replied.number, Some(2), "the round this comment's latest turn is filed in");
        assert_eq!(replied.status, "addressed");

        let resolved = ws.review_resolve(&caller, "forge", "feat", "c-71").expect("resolve");
        assert_eq!(resolved.comment_id, "c-71");
        assert_eq!(resolved.file, "src/chat/units.ts", "the anchor survives the resolve");
        assert_eq!(resolved.line, 919);
        assert_eq!(resolved.side, "old");
        assert_eq!(resolved.number, Some(2));
        assert_eq!(resolved.status, "resolved");
    }

    /// A corrupt reviews row refuses the reply BEFORE the write lands: the
    /// thread is found (the read that can fail is the reviews side), so
    /// this is the one arrangement where read-before-write and
    /// write-before-read differ. If the read ran after the append, this
    /// reply would be reported failed while it had already landed, and a
    /// retry would duplicate it.
    #[test]
    fn a_reply_whose_anchor_cannot_be_read_lands_nothing() {
        use forge_primitives::review::{
            ReviewAnchor, ReviewAuthor, ReviewComment, ReviewSide, ReviewStatus, ReviewThread,
        };
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.install_db_for_test(
            crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"),
        );
        seed(
            &ws,
            "forge",
            "feat",
            &[ReviewThread {
                id: "c-1".to_owned(),
                anchor: ReviewAnchor {
                    path: "src/x.rs".to_owned(),
                    side: ReviewSide::New,
                    line: 1,
                    content_hash: 1,
                    context: vec!["ctx".to_owned()],
                    base_ref: "main".to_owned(),
                    html: None,
                },
                comments: vec![ReviewComment {
                    author: ReviewAuthor::User,
                    text: "look here".to_owned(),
                    at: "2026-07-23T10:00:00Z".to_owned(),
                    review_id: None,
                }],
                status: ReviewStatus::Open,
                created_at: "2026-07-23T10:00:00Z".to_owned(),
                updated_at: "2026-07-23T10:00:00Z".to_owned(),
                commit: None,
            }],
        );
        ws.submit_review(
            "forge",
            "feat",
            None,
            &["c-1".to_owned()],
            SessionSlot::from_str_for_test("reviewer"),
        )
        .expect("a reviews row exists to corrupt");
        {
            let guard = ws.db.lock();
            crate::store::review::write_corrupt_reviews_row_for_test(
                guard.as_ref().expect("db installed"),
                "forge",
                "feat",
            )
            .expect("corrupt the reviews row");
        }
        let caller = SessionSlot::from_str_for_test("thread");

        let err = ws
            .review_reply(&caller, "forge", "feat", "c-1", "implementer", "fixed", "t")
            .expect_err("the anchor's read fails, so the reply is refused");

        assert!(!err.is_empty(), "the failure is reported: {err}");
        let threads = ws.load_review_threads("forge", "feat").expect("the threads row still reads");
        assert_eq!(
            threads[0].comments.len(),
            1,
            "nothing landed behind the refused read, so a retry duplicates nothing",
        );
        assert_eq!(threads[0].status, ReviewStatus::Open, "and the status is untouched");
    }

    /// A comment filed in no review answers a null number through the real
    /// store path, not only at the tool's mock: there is no round to name
    /// yet, and the key is still the shape every answer carries.
    #[test]
    fn an_unfiled_comment_answers_a_null_number() {
        use forge_primitives::review::{
            ReviewAnchor, ReviewAuthor, ReviewComment, ReviewSide, ReviewStatus, ReviewThread,
        };
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.install_db_for_test(
            crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"),
        );
        seed(
            &ws,
            "forge",
            "feat",
            &[ReviewThread {
                id: "c-9".to_owned(),
                anchor: ReviewAnchor {
                    path: "src/x.rs".to_owned(),
                    side: ReviewSide::New,
                    line: 1,
                    content_hash: 1,
                    context: vec!["ctx".to_owned()],
                    base_ref: "main".to_owned(),
                    html: None,
                },
                comments: vec![ReviewComment {
                    author: ReviewAuthor::User,
                    text: "unfiled".to_owned(),
                    at: "2026-07-23T10:00:00Z".to_owned(),
                    review_id: None,
                }],
                status: ReviewStatus::Open,
                created_at: "2026-07-23T10:00:00Z".to_owned(),
                updated_at: "2026-07-23T10:00:00Z".to_owned(),
                commit: None,
            }],
        );
        let caller = SessionSlot::from_str_for_test("thread");

        let replied = ws
            .review_reply(&caller, "forge", "feat", "c-9", "implementer", "x", "t")
            .expect("a reply on an unfiled thread still lands");

        assert_eq!(replied.comment_id, "c-9");
        assert_eq!(replied.number, None, "no review is filed yet, so there is no round to name");
        assert_eq!(replied.status, "addressed");
    }

    #[test]
    fn drain_review_activity_batches_one_notice_per_review_routed_to_origin() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.install_db_for_test(
            crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"),
        );
        seed(&ws, "forge", "feat", &[sweep_thread("a"), sweep_thread("b"), sweep_thread("c")]);
        let reviewer = SessionSlot::from_str_for_test("reviewer");
        let thread = SessionSlot::from_str_for_test("thread");
        ws.submit_review(
            "forge",
            "feat",
            None,
            &["a".to_owned(), "b".to_owned(), "c".to_owned()],
            reviewer.clone(),
        )
        .expect("submit");

        // Nothing before the thread acts.
        assert!(ws.drain_review_activity(&thread).is_empty(), "no activity, no notice");

        // Thread replies to one comment and resolves another in one turn,
        // leaving the third (c) untouched so an open count survives.
        ws.review_reply(&thread, "forge", "feat", "a", "impl", "fixed a", "t").expect("reply a");
        ws.review_resolve(&thread, "forge", "feat", "b").expect("resolve b");

        let notices = ws.drain_review_activity(&thread);
        assert_eq!(notices.len(), 1, "one batched notice for the single touched review");
        match &notices[0] {
            SessionUpdate::ReviewActivityNotice { key, branch, waiting, message } => {
                assert_eq!(key, &reviewer, "routed to the submit origin, not the thread");
                assert_eq!(branch, "feat", "the notice names the branch it is about");
                // a -> Addressed (1 replied), b -> Resolved (1 resolved), c untouched (1 open).
                assert_eq!(*waiting, 1, "only the replied-to thread awaits the reviewer");
                assert!(message.contains("1 replied"), "tally counts the reply: {message}");
                assert!(message.contains("1 resolved"), "tally counts the resolve: {message}");
                assert!(
                    message.contains("1 open"),
                    "tally reflects the store's open count: {message}"
                );
            }
            other => panic!("expected ReviewActivityNotice, got {other:?}"),
        }
        // The buffer is drained - a second flush is empty.
        assert!(ws.drain_review_activity(&thread).is_empty(), "the turn buffer drained");
    }

    /// A review's notice target is the SLOT the review was submitted
    /// from, never the caller whose turn drained it. The thread replies
    /// on its own slot, and routing the notice there would put "the
    /// thread addressed review #N" into the thread's own chat.
    ///
    /// Before this change `review_origin` held the submitter's session
    /// id, and nothing corrected it when that id changed: a reviewer
    /// that ran `/new` between submitting and the thread's reply carried
    /// an id no bucket held, so the batched notice was routed onto
    /// nothing and dropped silently.
    #[test]
    fn a_review_notice_routes_by_slot_not_by_the_id_the_reviewer_started_under() {
        use forge_primitives::review::{
            ReviewAnchor, ReviewAuthor, ReviewComment, ReviewSide, ReviewStatus, ReviewThread,
        };
        let thread = ReviewThread {
            id: "a".to_owned(),
            anchor: ReviewAnchor {
                path: "src/x.rs".to_owned(),
                side: ReviewSide::New,
                line: 1,
                content_hash: 1,
                context: vec!["ctx".to_owned()],
                base_ref: "main".to_owned(),
                html: None,
            },
            comments: vec![ReviewComment {
                author: ReviewAuthor::User,
                text: "look at a".to_owned(),
                at: "2026-07-23T10:00:00Z".to_owned(),
                review_id: None,
            }],
            status: ReviewStatus::Open,
            created_at: "2026-07-23T10:00:00Z".to_owned(),
            updated_at: "2026-07-23T10:00:00Z".to_owned(),
            commit: None,
        };
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.install_db_for_test(
            crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"),
        );
        seed(&ws, "forge", "feat", &[thread]);
        let reviewer = SessionSlot::thread("TestOrg", "test-project", "reviewer");
        let thread = SessionSlot::thread("TestOrg", "test-project", "thread");
        ws.submit_review("forge", "feat", None, &["a".to_owned()], reviewer.clone())
            .expect("submit");

        ws.review_reply(&thread, "forge", "feat", "a", "impl", "fixed", "t").expect("reply");
        let notices = ws.drain_review_activity(&thread);
        assert_eq!(notices.len(), 1, "the reply still produces a notice");
        match &notices[0] {
            SessionUpdate::ReviewActivityNotice { key, .. } => {
                assert_eq!(key, &reviewer, "routed to the slot the review was submitted from");
            }
            other => panic!("expected ReviewActivityNotice, got {other:?}"),
        }
    }

    #[test]
    fn drain_drops_notice_when_no_submit_origin_recorded() {
        use forge_primitives::review::{
            ReviewAnchor, ReviewAuthor, ReviewComment, ReviewSet, ReviewSide, ReviewStatus,
            ReviewThread,
        };
        // Post-restart shape: a thread already filed into a review on disk
        // (review_id set) + its reviews row, but `review_origin` is empty
        // (in-memory, cleared by the restart) because we seed the store
        // directly instead of calling submit_review. A thread reply must
        // then drain to NO notice - never mis-routed to the thread.
        let dir = tempdir().expect("tempdir");
        let db = crate::store::Db::open(&dir.path().join("db.redb")).expect("open db");
        let thread = ReviewThread {
            id: "a".to_owned(),
            anchor: ReviewAnchor {
                path: "src/x.rs".to_owned(),
                side: ReviewSide::New,
                line: 1,
                content_hash: 1,
                context: vec!["ctx".to_owned()],
                base_ref: "main".to_owned(),
                html: None,
            },
            comments: vec![ReviewComment {
                author: ReviewAuthor::User,
                text: "look".to_owned(),
                at: "2026-07-23T10:00:00Z".to_owned(),
                review_id: None,
            }],
            status: ReviewStatus::Open,
            created_at: "2026-07-23T10:00:00Z".to_owned(),
            updated_at: "2026-07-23T10:00:00Z".to_owned(),
            commit: None,
        };
        crate::store::review::save(&db, "forge", "feat", &[thread]).expect("seed threads");
        crate::store::review::save_reviews(
            &db,
            "forge",
            "feat",
            &[ReviewSet {
                id: "r1".to_owned(),
                number: 1,
                summary: None,
                created_at: "2026-07-23T10:00:00Z".to_owned(),
            }],
        )
        .expect("seed reviews");

        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.install_db_for_test(db);
        let thread = SessionSlot::from_str_for_test("thread");
        ws.review_reply(&thread, "forge", "feat", "a", "impl", "fixed", "t").expect("reply");

        assert!(
            ws.drain_review_activity(&thread).is_empty(),
            "with no recorded origin the notice is dropped, not mis-routed to the thread",
        );
    }

    #[test]
    fn submit_and_drain_do_not_deadlock_under_concurrency() {
        // The two threads' own progress, which the guard below reads. Statics
        // rather than captured handles so both threads reach them without a
        // clone each, and reset here so a re-run in one process starts clean.
        static SUBMITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        static DRAINS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.install_db_for_test(
            crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"),
        );
        seed(&ws, "forge", "feat", &[sweep_thread("a"), sweep_thread("b"), sweep_thread("c")]);
        let reviewer = SessionSlot::from_str_for_test("reviewer");
        let thread = SessionSlot::from_str_for_test("thread");
        ws.submit_review(
            "forge",
            "feat",
            None,
            &["a".to_owned(), "b".to_owned(), "c".to_owned()],
            reviewer.clone(),
        );

        // Hammer the two lock-ordering-sensitive paths from separate threads:
        // the view submit path (`db` then `review_origin`) and the thread
        // turn-end path (`review_origin` after `db`). A regression that
        // reintroduces the opposite order deadlocks; each thread counts its
        // own iterations so the guard below can tell that deadlock from a
        // machine that is merely slow.
        SUBMITS.store(0, std::sync::atomic::Ordering::Relaxed);
        DRAINS.store(0, std::sync::atomic::Ordering::Relaxed);
        let (tx, rx) = std::sync::mpsc::channel();
        let ws_submit = ws.clone();
        let reviewer2 = reviewer.clone();
        let ws_drain = ws.clone();
        let thread2 = thread.clone();
        let coordinator = std::thread::spawn(move || {
            let submitter = std::thread::spawn(move || {
                for _ in 0..300 {
                    ws_submit.submit_review("forge", "feat", None, &[], reviewer2.clone());
                    SUBMITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
            });
            let drainer = std::thread::spawn(move || {
                for _ in 0..300 {
                    let _ = ws_drain.review_reply(&thread2, "forge", "feat", "a", "impl", "x", "t");
                    let _ = ws_drain.drain_review_activity(&thread2);
                    DRAINS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
            });
            let _ = submitter.join();
            let _ = drainer.join();
            let _ = tx.send(());
        });
        // **The guard is progress, not a clock.** A healthy run of this test
        // takes seconds unloaded and eleven-plus under the load a parallel
        // gate brings, and a wall-clock budget read that as a deadlock: the
        // two firings that filed #1921 ran to the 20s watchdog line (20.75s
        // with setup and unwind in the log). Both threads count, and only a
        // spell in which NEITHER has advanced is a deadlock: an inversion
        // stops both counters, and no saturated run of the guard's own
        // campaign (50 loaded repetitions) produced a no-advance spell.
        let step = std::time::Duration::from_millis(200);
        let quiet = std::time::Duration::from_secs(10);
        let ceiling = std::time::Duration::from_secs(90);
        let started = std::time::Instant::now();
        let mut seen = (
            SUBMITS.load(std::sync::atomic::Ordering::Relaxed),
            DRAINS.load(std::sync::atomic::Ordering::Relaxed),
        );
        let mut still_since = std::time::Instant::now();
        while seen.0 < 300 || seen.1 < 300 {
            if rx.try_recv().is_ok() {
                break;
            }
            std::thread::sleep(step);
            let now = (
                SUBMITS.load(std::sync::atomic::Ordering::Relaxed),
                DRAINS.load(std::sync::atomic::Ordering::Relaxed),
            );
            if now != seen {
                seen = now;
                still_since = std::time::Instant::now();
            } else if still_since.elapsed() >= quiet {
                panic!(
                    "submit_review + drain_review_activity deadlocked (AB-BA on db vs \
                     review_origin): submitted {}/300, drained {}/300, and neither moved for \
                     {quiet:?}",
                    seen.0, seen.1,
                );
            }
            assert!(
                started.elapsed() < ceiling,
                "the two paths neither finished nor stalled: submitted {}/300, drained {}/300",
                seen.0,
                seen.1,
            );
        }
        let _ = coordinator.join();
        // A worker thread that panicked ends its loop short of 300, and its
        // join result is discarded above - so without this, a panicking
        // submitter or drainer would read as a pass.
        assert_eq!(
            (
                SUBMITS.load(std::sync::atomic::Ordering::Relaxed),
                DRAINS.load(std::sync::atomic::Ordering::Relaxed),
            ),
            (300, 300),
            "both threads ran to the end",
        );
    }
}
