//! The Slack integration: the Web API client, the family's subsystem (its
//! clients, subscription set, durable records, pumps and held drafts), the
//! MCP facade and its fifteen tools.
//!
//! The client is one uniform POST per method, form params and a Bearer
//! token; Slack answers `{"ok": false, "error": "..."}` with HTTP 200 for a
//! logical failure, so a 200 is not success. Only a 429 arrives as a
//! status, and it carries `Retry-After`.

use std::collections::{HashMap, HashSet};
use std::hash::BuildHasher;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use tokio::sync::oneshot;

use forge_primitives::slack::{
    SlackBookmark, SlackConversation, SlackFile, SlackFollowedThread, SlackMessage, SlackPin,
    SlackSearchMatch, SlackSubscription, SlackSubscriptionTarget, SlackThreadOwner, SlackUser,
    SlackWatchMode, ThreadAnchorClass, ThreadOwnerAnchor,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;

pub mod facade;
mod socket;
pub mod subsystem;
mod tools;

// `RateLimitWindow` is public surface for the pump's test harness: a caller
// driving `run_socket_pump` directly (the live test) owns one window across
// the connections it starts.
pub use socket::{RateLimitWindow, SlackSocketClient, SocketApi, run_socket_pump};

/// What one hand-off attempt did with a block. **An accepted message whose
/// outcome is not known is not a completed delivery**: another hand-off's
/// claim, this call's own routed delivery waiting for its prompt to start,
/// or its own parked block waiting for a drain, holds the shared cursor
/// rather than advancing over it.
pub enum SlackDelivery {
    /// Every message in the block had already been delivered by an earlier
    /// hand-off, or a synchronous consumer has taken it now. The caller may
    /// advance. **A block handed to a destination that will read it later is
    /// not this**: a routed prompt and a parked block both wait for their
    /// start, so they answer [`Self::Held`] and commit only when a prompt
    /// runs them (#3284).
    Committed {
        /// The `ts` values a synchronous consumer took at hand-off; empty
        /// for every answer the production host gives, whose deliveries are
        /// routed or parked and never taken synchronously.
        dispatched: Vec<String>,
    },
    /// The caller must hold its shared cursor over part of the block: a
    /// message is claimed by another hand-off in flight, was routed by this
    /// call and awaits its prompt's start, or was parked (buffered for a
    /// spawning thread or a sleeping project) and awaits the drain's start.
    Held {
        /// The `ts` values a synchronous consumer buffered at hand-off;
        /// empty for every answer the production host gives.
        dispatched: Vec<String>,
        /// The `ts` values whose outcome is still in flight - another
        /// hand-off's claim, this call's own routed delivery waiting to
        /// start, or its own parked block waiting for a drain. A caller that
        /// records per-destination delivery may only record through the
        /// newest reply below the lowest of these: a high-water above one
        /// would filter that reply out of every later pass if the holding
        /// hand-off failed.
        held: Vec<String>,
    },
    /// The destination refused the block; the claims were released.
    Failed,
}

pub use tools::SlackTools;

pub use subsystem::{
    DraftResolution, PumpHttp, Slack, SlackEmit, SlackSeams, SlackStore, SlackSubsystemHost,
    SlackUpdate, SlackWorkspaces, validate_configs,
};

/// What a pump needs from the subsystem that owns its state. The clients,
/// the subscription set and the liveness flag live on [`Slack`], and the
/// durable watermarks and followed threads live in the store behind it.
/// This is the port the pump drives them through.
#[async_trait::async_trait]
pub trait SlackHost: Send + Sync {
    /// A ready API for this workspace, or an error when the workspace is
    /// not configured. The subsystem builds it from its own config entry,
    /// so the pump never asks for the credential itself, and the trait
    /// object is what the pump drives - a test host can hand back a double
    /// instead of a live client.
    fn client(&self, workspace: &str, timeout: Duration) -> Result<Arc<dyn SlackApi>, String>;

    /// The Socket Mode credential for this workspace, or `None` when the
    /// entry names no `app_token` and the workspace is polling-only. The
    /// app token acts for the app, so it opens the socket and reads nothing:
    /// this is deliberately not the [`SlackApi`] client above.
    fn socket_api(
        &self,
        workspace: &str,
        timeout: Duration,
    ) -> Result<Option<Arc<dyn SocketApi>>, String>;

    /// The authenticated user's id for a workspace, resolved at boot.
    /// Needed to recognise `<@U...>` mentions.
    fn user_id(&self, workspace: &str) -> Option<String>;

    /// The display name this workspace has already resolved for a user id,
    /// or `None` when it has not. A `users.info` lookup is a call, so the
    /// host keeps what it has learned rather than the sweep re-asking for
    /// every message from a known author.
    fn user_name(&self, workspace: &str, user: &str) -> Option<String>;

    /// Record a user's display name, so the next message from them is free.
    fn set_user_name(&self, workspace: &str, user: &str, name: &str);

    /// The subscriptions scoped to one workspace.
    fn subscriptions(&self, workspace: &str) -> Vec<SlackSubscription>;

    /// The last timestamp delivered for a conversation, or `None` when it
    /// has never been swept. An error means the cursor could not be read:
    /// the caller skips the conversation rather than sweeping it from the
    /// beginning, which would deliver its whole history as new.
    fn watermark(&self, workspace: &str, conversation: &str) -> Result<Option<String>, String>;

    /// Record the last timestamp delivered. A `ts` is a string with a
    /// microsecond fraction; never round-trip it through a number.
    fn set_watermark(&self, workspace: &str, conversation: &str, ts: &str);

    /// Drop a conversation's cursor. The sweep does this for a conversation
    /// no subscription covers any more: a cursor left standing there makes
    /// every tick page the whole gap from it, and hands a later subscriber a
    /// backlog instead of a fresh seed.
    fn clear_watermark(&self, workspace: &str, conversation: &str);

    /// Whether this conversation answered `channel_not_found` (or
    /// `invalid_channel_id`) and the directory has not named it since.
    /// **Per conversation, never the workspace's**: one left channel must
    /// not keep every other conversation's read from being attempted, and
    /// it must not be retried every pass forever. The subscription that
    /// names it is the user's and is left alone.
    fn conversation_gone(&self, workspace: &str, conversation: &str) -> bool;

    /// Record or clear a conversation's `channel_not_found` verdict. **Two
    /// things clear it**: a fresh directory walk naming the conversation,
    /// whichever caller asked for the walk, and a new watch created for it
    /// (both watch paths clear, so a re-subscribe retries rather than
    /// staying skipped for a conversation the directory never names).
    fn set_conversation_gone(&self, workspace: &str, conversation: &str, gone: bool);

    /// Keep gone verdicts only for the conversations `watched` names, and
    /// drop the rest. Called once per pass with the conversations the pass
    /// would watch: a conversation whose last watcher left (an unsubscribe,
    /// or a followed thread pruned) is never named by the listing again, so
    /// its verdict could never clear there, and the set would otherwise grow
    /// with every subscribe/unsubscribe cycle.
    fn retain_conversation_gone(&self, workspace: &str, watched: &HashSet<String>);

    /// The threads tracked for a conversation, each with the owners still
    /// subscribed to it and the participants that joined by posting. The
    /// host prunes while listing: an owner whose subscription is gone is
    /// dropped from the record, a row left with no owner AND no participant
    /// is removed, and a row idle past the host's drop age never comes back.
    fn followed_threads(&self, workspace: &str, conversation: &str) -> Vec<SlackFollowedThread>;

    /// Every conversation the workspace holds a followed thread in. The
    /// sweep widens its candidate list by this, so a thread a session joined
    /// stays walked after the conversation's subscription is gone.
    fn followed_conversations(&self, workspace: &str) -> Vec<String>;

    /// How far a thread's replies have been delivered: normally the newest
    /// reply seen, nothing at all before the first walk, and the joining
    /// seat's own post for a row a post created. An error means the cursor
    /// could not be read: the caller skips the thread this tick rather than
    /// walking it from the parent.
    fn thread_watermark(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
    ) -> Result<Option<String>, String>;

    /// Advance a thread's reply cursor, but only on the row the caller
    /// listed: `generation` is the row's generation as the walk read it, and
    /// a row pruned or re-created since keeps its own position instead of
    /// inheriting the walk's. A missing row is a pruned thread, not a new
    /// one: the write does not create it. **The write also applies only when
    /// every owner and participant on the row is present in
    /// `destinations`**: that set is the walk's snapshot taken before its
    /// fetch, and a follower added since has not seen the block, so
    /// advancing the shared cursor would put those replies above it for that
    /// follower forever. **The cursor only moves forward**: a stale
    /// backwards write landing between the block's cursor gate and its
    /// high-water write makes the block record a high-water above the
    /// watermark for replies it never carried - the walk's filter hides
    /// them unless an edit stamp newer than the thread's edit watermark
    /// re-offers them - and it costs the next walk a re-read of replies an
    /// earlier pass already carried (the block, or an earlier walk when its
    /// record is below them), which is a duplicate for any destination
    /// whose durable high-water does not cover them: below them, or never
    /// written while the row trailed the conversation watermark. The cursor
    /// is compared as a string, and the per-tick read sends one microsecond
    /// below it as the walk's `oldest` - see `just_below` - so a reply at
    /// the cursor is re-read for an edit.
    fn set_thread_watermark(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
        ts: &str,
        generation: u64,
        destinations: &[SlackThreadOwner],
    );

    /// Record that the user is in a thread, so later walks read past the
    /// cursor instead of reading the thread whole to find out again. Bound
    /// to the row the walk listed: `generation` is the row's generation as
    /// the walk read it.
    fn mark_thread_participating(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
        generation: u64,
    );

    /// Record the class a listing named for the conversation, on one thread
    /// row. Durable so a learned class outlives the listing's TTL: the
    /// directory is a cache, and a class read only from it made a followed
    /// DM walk as a channel while the cache lacked it.
    fn mark_thread_dm_class(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
        dm_class: bool,
    );

    /// When this thread was last read whole, if it ever was. **The attempt
    /// is stamped whether or not the read lands**, so a thread that errors or
    /// is past the page cap backs off instead of retrying every tick. The
    /// row read behind this may heal an undecodable row (quarantined and
    /// deleted), so it is not a query-only call.
    fn thread_full_read_at(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
    ) -> Option<std::time::Instant>;

    /// Record a whole-thread read attempt at `at`, but only on the row the
    /// walk listed: `generation` is the row's generation as the walk read
    /// it, so a stale walk's backoff cannot suppress the first walk of a row
    /// re-created under the same key.
    fn mark_thread_full_read(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
        at: std::time::Instant,
        generation: u64,
    );

    /// Whether this thread's next walk is its first since the row was
    /// created. **Peek, not take**: a throttled or failed first walk must
    /// keep the mark, or the replay guard is lost for the row's life. A first
    /// walk filters by `ts` alone: its seed is `latest_reply`, which an edit
    /// does not move, so an edit-aware filter would hand over corrections the
    /// previous row already had. The row read behind this may heal an
    /// undecodable row (quarantined and deleted), so it is not a query-only
    /// call.
    fn thread_first_walk(&self, workspace: &str, conversation: &str, parent_ts: &str) -> bool;

    /// The generation of a followed thread's row right now. `Ok(None)` when
    /// it does not exist; an error means the store could not be read, which
    /// is not "no row" and must not be treated as one. A write that is not
    /// part of the thread walk - the batch path's delivery high-water and
    /// edit stamp - binds to the row through this.
    fn thread_generation(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
    ) -> Result<Option<u64>, String>;

    /// How long a walk has been holding this thread because no listing names
    /// its conversation. `None` on the first sight, `Some(age)` after. The
    /// read is kept - a reply from the user in it would prove participation
    /// - so the wait is named once per thread, and the hold is bounded: past
    /// the listing's TTL the conversation is not a DM the directory would
    /// have named, and the page cursor persists as a channel's would.
    fn unclassified_thread_age(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
    ) -> Option<Duration>;

    /// Clear the first-walk mark, once that walk has actually read the
    /// thread. Bound to the row the walk listed: `generation` is the row's
    /// generation as the walk read it, so a stale walk cannot clear a row
    /// re-created under the same key. The row read behind this may heal an
    /// undecodable row (quarantined and deleted), so it is not a query-only
    /// call.
    fn clear_thread_first_walk(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
        generation: u64,
    );

    /// The newest edit stamp a whole read has already judged. A whole read
    /// tests `edited` against this, never against the reply cursor: the cheap
    /// tick moves the cursor to the newest reply, and an edit below it would
    /// otherwise be behind the cursor forever. **Durable with the thread
    /// row**, not process state: a restart that lost it would judge every
    /// edited reply against nothing and re-offer corrections already
    /// delivered. The row read behind this may heal an undecodable row
    /// (quarantined and deleted), so it is not a query-only call.
    fn thread_edit_watermark(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
    ) -> Option<String>;

    /// Advance a thread's edit watermark to `ts`, but only on the row the
    /// caller listed: `generation` is the row's generation as the walk read
    /// it, and a row pruned and re-created since takes no stamp from this
    /// walk.
    fn set_thread_edit_watermark(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
        ts: &str,
        generation: u64,
    );

    /// The newest reply of a thread already handed over to `owner`, durable
    /// with the thread row. The reply cursor cannot answer this: a hand-off
    /// that failed for a second owner holds the shared cursor, and a
    /// revisit after any interval must not re-deliver what the first owner
    /// already received. The delivered set is per destination, which is
    /// what makes a re-run at any cycle length idempotent.
    fn thread_delivery(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
        owner: &SlackThreadOwner,
    ) -> Option<String>;

    /// Record that `owner` has been handed the thread's replies through
    /// `ts`, but only on the row the caller listed: `generation` is the
    /// row's generation as the walk read it, and a row pruned and re-created
    /// since is a different thread that takes no position from this walk.
    /// The writer keeps the newest value: a later hand-off of an older reply
    /// (an out-of-order edit) must not move the high-water back.
    fn set_thread_delivery(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
        owner: &SlackThreadOwner,
        ts: &str,
        generation: u64,
    );

    /// Whether this is the first time an author lookup has failed for this
    /// user. The lookup is retried either way; this only decides whether the
    /// failure is worth a line a reader sees, since a persistent one - a
    /// token missing `users:read`, a network that is down - would otherwise
    /// report itself for every author on every tick.
    fn first_author_failure(&self, workspace: &str, user: &str) -> bool;

    /// The same once-per-user line for a held draft's tag lookup. Kept apart
    /// from [`Self::first_author_failure`] so a draft's miss does not spend
    /// the line the sweep relies on, and the sweep's does not hide the draft's.
    fn first_draft_user_failure(&self, workspace: &str, user: &str) -> bool;

    /// Whether this is the first time a durable mark's read or write has
    /// failed for this workspace, scope and kind. The call is retried either
    /// way; this only decides whether the failure is worth a line a reader
    /// sees, since a persistent one - a store that cannot open - would
    /// otherwise report itself every pass. **The record is
    /// process-lifetime**: a later success does not clear it, so the line is
    /// once per process rather than once per episode. The scope names either
    /// a sweep or a settlement pass.
    fn first_sweep_mark_failure(&self, workspace: &str, scope: &str, kind: &str) -> bool;

    /// Track a thread, anchored by an owner and the subscription that put
    /// it there. A new row's cursor starts at `since`, which the caller
    /// picks to be recent enough to survive the idle window and below
    /// everything still worth delivering. Tracking again by another anchor
    /// adds that anchor and keeps the cursor; the row's `owners` are the
    /// materialized delivery set derived from its anchors.
    fn follow_thread_anchored(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
        anchor: ThreadOwnerAnchor,
        since: &str,
    );

    /// A follow with no anchoring subscription: the shape a test fixture
    /// writes when it only needs a row to exist. It synthesizes the
    /// subscription-less legacy anchor, governed by the alive-owner rule.
    /// **Test-only**: no production path follows a thread without knowing
    /// the subscription that asked for it.
    #[cfg(any(test, feature = "testing"))]
    fn follow_thread(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
        owner: SlackThreadOwner,
        since: &str,
    ) {
        self.follow_thread_anchored(
            workspace,
            conversation,
            parent_ts,
            ThreadOwnerAnchor::legacy(owner),
            since,
        );
    }

    /// Liveness for the Inspector's status line.
    fn set_connected(&self, workspace: &str, connected: bool);

    /// Liveness for one pump instance. **Liveness belongs to a pump
    /// instance, not to a label**: the write is accepted only from the
    /// generation the registry currently holds, so a pump a stop removed
    /// can never write again. A host with no registry (a test double)
    /// accepts every write.
    fn set_connected_if_current(&self, workspace: &str, generation: u64, connected: bool) {
        let _ = generation;
        self.set_connected(workspace, connected);
    }

    /// Fill in a conversation's display name on any subscription that has
    /// none, so the Inspector can render the name rather than the raw id.
    /// Only unnamed records are touched: a conversation renamed since it
    /// was subscribed keeps the stored name.
    fn name_conversation(&self, workspace: &str, conversation: &str, name: &str);

    /// Hand one conversation's matched messages to its destination's
    /// session, as the one block they will be read as. The destination is
    /// the owner - project and thread label - because a thread's delivery
    /// set is owners ∪ participants and a participant need hold no
    /// subscription. `class` is the watch class the pass matched it under,
    /// snapshotted at the match: a subscription changed after the pass
    /// cannot change what the delivery carried. `corrections` is the
    /// per-parent set of edits the thread still owes (the pass's read-through
    /// threads), so a parked or routed block can settle the shared edit
    /// watermark at its own start under the full-coverage proof (#3284). A
    /// pass that did not read a parent through carries none of its
    /// corrections.
    fn deliver(
        &self,
        project: &str,
        team_role: Option<&str>,
        messages: &[SlackMessage],
        class: DeliveryClass,
        corrections: &[SlackEditCorrection],
    ) -> SlackDelivery;

    /// Called after a mention is delivered, so the conversation it came
    /// from is watched too and the agent can reply into it rather than
    /// only seeing the ping. Returns whether a record was added: the host
    /// does nothing when that owner already covers the conversation.
    fn auto_subscribe(&self, workspace: &str, message: &SlackMessage) -> bool;

    /// Whether forge posted this message itself, and whether `owner` is the
    /// session that posted it. This is what the sweep refuses: forge posts as
    /// the user, so the author says nothing about who wrote the words. A
    /// message is refused only for the session that posted it; every other
    /// participant in the conversation or thread still receives it.
    fn own_post_by(
        &self,
        workspace: &str,
        conversation: &str,
        ts: &str,
        owner: &SlackThreadOwner,
    ) -> bool;

    /// Whether forge posted this message at all, whoever posted it. The
    /// mention sweep refuses such a hit outright: a mention in forge's own
    /// words must not pull a seat into the conversation it came from.
    fn own_post_any(&self, workspace: &str, conversation: &str, ts: &str) -> bool;

    /// The conversation a throttled pass of `scope` stopped at, so the next
    /// pass resumes there rather than restarting at the head of the listing
    /// and starving the tail. `None` when the last pass finished cleanly.
    fn sweep_resume(&self, workspace: &str, scope: &str) -> Result<Option<String>, String>;

    /// Record where a throttled pass stopped, or clear it with `None` when
    /// the pass finished.
    fn set_sweep_resume(
        &self,
        workspace: &str,
        scope: &str,
        conversation: Option<&str>,
    ) -> Result<(), String>;

    /// The followed thread a pass's replies slice stopped before, as
    /// `conversation\u{0}parent ts`, so the next pass picks up where the
    /// slice left off. `None` when the last slice reached the end of the
    /// followed set.
    fn thread_resume(&self, workspace: &str, scope: &str) -> Result<Option<String>, String>;

    /// Record where a pass's replies slice stopped, or clear it with `None`
    /// when the slice reached the end of the followed set.
    fn set_thread_resume(
        &self,
        workspace: &str,
        scope: &str,
        position: Option<&str>,
    ) -> Result<(), String>;

    /// The mention hits a workspace already handed over, as
    /// `(conversation, ts)`, durable across restarts. The overlap floor is
    /// computed from the cursor, not wall time, so a hit inside the window
    /// is re-offered on every pass until the cursor moves five minutes past
    /// it - and the in-memory delivery memory is empty after a restart. This
    /// set is what keeps a delivered hit from being dispatched again.
    fn mention_delivered(&self, workspace: &str) -> HashSet<(String, String)>;

    /// When the DM scope's previous pass started, as a Slack `ts`, or `None`
    /// when it never ran. A first-seen DM is seeded from the later of the
    /// class subscription's `created_at` and the instant's earlier edge
    /// (this start minus the listing TTL, the clock interval and the
    /// worst-case slice cycle): "now minus the poll interval" is not the
    /// previous pass, and after a downtime longer than the interval it skips
    /// everything a DM created during the outage opened with.
    fn sweep_instant(&self, workspace: &str, scope: &str) -> Result<Option<String>, String>;
    fn set_sweep_instant(&self, workspace: &str, scope: &str, instant: &str) -> Result<(), String>;

    /// The page cursor a previous pass stopped at inside one conversation's
    /// history walk, or `None` when the last walk completed. A backlog wider
    /// than the pass's slice either resumes at this page or restarts at the
    /// same leading page every pass and never finishes.
    fn history_resume(&self, workspace: &str, conversation: &str)
    -> Result<Option<String>, String>;
    fn set_history_resume(
        &self,
        workspace: &str,
        conversation: &str,
        cursor: Option<&str>,
    ) -> Result<(), String>;

    /// The page cursor one thread's reply walk stopped at, or `None` when
    /// the last walk completed. A thread wider than a pass's slice either
    /// resumes here or re-reads its first page every pass and never
    /// completes, pinning every thread behind it.
    fn reply_resume(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
    ) -> Result<Option<String>, String>;
    /// Record or clear one thread's reply page cursor, but only on the row
    /// the caller listed: `generation` is the row's generation as the walk
    /// read it, and a row pruned and re-created since refuses the write.
    fn set_reply_resume(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
        cursor: Option<&str>,
        generation: u64,
    ) -> Result<(), String>;

    /// Record a pass's handed-over mention hits in one write. Bounded by the
    /// host: only the newest entries are kept, since anything older than the
    /// overlap's worth of mentions is behind the cursor and cannot be
    /// re-offered.
    fn mark_mentions_delivered(&self, workspace: &str, hits: &[(String, String)]);

    /// Count a pass whose followed-thread walk never reached a thread at or
    /// after its resume mark, returning the consecutive streak. The mark is
    /// persisted, so a wedge would outlive a restart; the streak is what
    /// bounds it, and it lives in memory because a restart is itself a
    /// reason to give the mark one more chance.
    fn note_thread_walk_stalled(&self, workspace: &str, scope: &str) -> usize;

    /// Reset the streak after a pass whose walk reached the set from its
    /// mark.
    fn reset_thread_walk_stalled(&self, workspace: &str, scope: &str);

    /// The conversation listing a sweep reads, from one `users.conversations`
    /// walk shared by both scopes and the tool path for [`CONVERSATION_TTL`].
    /// A per-pass-per-scope walk plus one per tool call is what the audit
    /// measured; the cache is the cut.
    ///
    /// **A failure comes back as [`WalkFailure`] with the walked pages
    /// already held by the host**: `conversations` is empty and `resume`
    /// cleared, while `pages` and `attempted` stay for the caller's meter.
    async fn list_conversations_cached(
        &self,
        api: &dyn SlackApi,
        workspace: &str,
    ) -> Result<ConversationWalk, Box<WalkFailure>>;

    /// **The listing a live path may use without waiting behind a walk.**
    /// The cache when one exists, whatever its age, and `None` when it does
    /// not. An event, or a tool call that only resolves one conversation,
    /// must never block on a directory walk: the walk can legitimately run
    /// for its whole budget, the event queue holds a bounded number of
    /// notices behind it, and a delete or a reaction dropped from that queue
    /// is lost for good. An explicit directory listing read may still walk
    /// (the `conversations` tool does). The fallback is
    /// the event's own shape or the raw id, and the next sweep fills the
    /// cache.
    fn list_conversations_live(&self, workspace: &str) -> Option<ConversationWalk>;

    /// The class one conversation's bounded lookup learned, if any. An
    /// event whose own shape carries no conversation class asks this before
    /// spending a lookup, so a repeated classless event costs nothing.
    fn conversation_class(&self, workspace: &str, conversation: &str) -> Option<SlackConversation>;

    /// Remember the class a lookup learned, so the next classless event in
    /// the same conversation resolves from memory.
    fn remember_conversation_class(&self, workspace: &str, conversation: SlackConversation);

    /// Whether this conversation's class lookup failed inside the negative
    /// cache window. **A failing conversation costs no repeated calls**: a
    /// classless event that finds this set falls back to its own shape
    /// without spending another `conversations.info`.
    ///
    /// **The default is the no-cache double**: a host that has not modelled
    /// the negative cache reports no failure and records nothing, so its
    /// classless events keep spending lookups. The production host overrides
    /// both methods.
    fn class_lookup_failed_recently(&self, _workspace: &str, _conversation: &str) -> bool {
        false
    }

    /// Record that this conversation's class lookup failed now, so the next
    /// classless event in it falls back until the window expires. A success
    /// is remembered through [`Self::remember_conversation_class`] instead;
    /// this is only the failure half, and a 429 is never recorded here (its
    /// backoff is the rate-limit window). The default is the no-cache
    /// double, as above.
    fn remember_class_lookup_failure(&self, _workspace: &str, _conversation: &str) {}

    /// How long the oldest live post call in `conversation` has been in
    /// flight, or `None` when none is. A message can reach history before
    /// the post call returns and its ts is ledgered, so the sweep skips
    /// the conversation for the tick instead of delivering its own post.
    /// A mark older than [`REQUEST_TIMEOUT`] is the host's to expire,
    /// never something to obey.
    fn post_in_flight(&self, workspace: &str, conversation: &str) -> Option<Duration>;
}

/// The watch class the pass matched a delivery under. **The pass's own
/// snapshot**: the host records it on the claim, so a subscription changed
/// after the pass cannot change what the delivery carried.
///
/// **Only a delivery that read the thread through may record its reply
/// high-water.** The batch's whole replies read and the thread walk carry a
/// thread's contiguous run from the row's cursor; a push event carries one
/// message, whose earlier neighbours it did not deliver (they may have been
/// missed while the socket was down), so recording it would hide them from
/// the walk forever.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryClass {
    /// Every reply of a followed thread reaches this destination and the
    /// delivery read the thread through: an all-replies watch's batch
    /// block, the DM class's block, or the thread walk's own delivery.
    EveryReply,
    /// The destination matched only because the message named it: a
    /// mentions-only watch or the mention sweep. Non-recording.
    MentionsOnly,
    /// **A batch block whose whole-replies claim could not be proved**: an
    /// all-replies watch's block that also carried a reply whose parent the
    /// batch did not read through (a broadcast reply, or a parent deferred
    /// by the slice). It still carries every reply it read, but stamping it
    /// would sit above replies it never carried, so it records no reply
    /// high-water. Non-recording like [`Self::MentionsOnly`]; the cost is a
    /// duplicate after a restart, never a loss.
    MixedBlock,
    /// One message carried by a push event. The delivery holds no
    /// whole-thread read, so it records no reply high-water.
    Single,
}

/// One edit correction a delivery carries to settle on its thread's shared
/// edit watermark when its prompt starts: the reply whose text changed and
/// the edit stamp that changed it.
///
/// **The pump cannot settle a correction at hand-off time any more.** A
/// parked or routed block may never run, and a mark advanced over a
/// correction its block never delivered hides the correction from every
/// later walk. So the corrections ride the delivery claim (the workspace's
/// `ThreadStamp`) and settle with its start, under the same coverage proof
/// the sweep applies in-pass (#3284, judge L2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlackEditCorrection {
    pub workspace: String,
    pub conversation: String,
    pub parent_ts: String,
    pub reply_ts: String,
    pub edit_ts: String,
}

/// The edit corrections a block carries: every reply it hands over whose
/// text was edited. The parent repeated as its thread's own first row is not
/// a reply; a parent's own edit travels the conversation batch (its `ts` is
/// news there), not a thread correction.
pub fn edit_corrections(messages: &[SlackMessage]) -> Vec<SlackEditCorrection> {
    messages
        .iter()
        .filter_map(|message| {
            let parent_ts = message.thread_ts.as_deref()?;
            if parent_ts == message.ts {
                return None;
            }
            let edit_ts = message.edited.as_deref()?;
            Some(SlackEditCorrection {
                workspace: message.workspace.clone(),
                conversation: message.conversation.clone(),
                parent_ts: parent_ts.to_owned(),
                reply_ts: message.ts.clone(),
                edit_ts: edit_ts.to_owned(),
            })
        })
        .collect()
}

/// The Web API calls this connector makes, behind a trait so a sweep or
/// an outbound call can be driven from a test double instead of a live
/// workspace.
///
/// Public because forge-workspace holds one and cannot store a trait it
/// cannot name, the same reason [`SlackHost`] is public. It abstracts
/// this one connector's own surface; it is not a trait shared between
/// connectors.
#[async_trait::async_trait]
pub trait SlackApi: Send + Sync {
    /// Who the token belongs to; the boot probe's only call.
    async fn auth_test(&self) -> Result<AuthTest, SlackError>;
    /// The token's user's conversations, paged to the end, with the pages
    /// the walk spent - so the sweep's meter counts calls, not reads.
    async fn list_conversations(&self) -> Result<(Vec<SlackConversation>, usize), SlackError>;

    /// **`conversations.info` for one conversation.** A classless event -
    /// a reaction, a delete whose previous message is gone - has no channel
    /// type, and the listing is a cache that may not name a conversation it
    /// has not read yet; this one bounded lookup is how the event learns the
    /// class. The default refuses: a double that has not modelled the call
    /// falls back to the event's own shape, and the refusal is reported once
    /// per workspace.
    async fn conversation_info(&self, channel: &str) -> Result<SlackConversation, SlackError> {
        Err(SlackError::Api {
            method: "conversations.info".to_owned(),
            error: format!("no conversations.info for `{channel}` on this client"),
            needed: None,
        })
    }

    /// **One bounded slice of the directory walk (#3209).** `start` is the
    /// page cursor a previous slice stopped at (or `None` for the head) and
    /// `budget` bounds how long this slice may page. A budget the clock
    /// cannot hold - [`Duration::MAX`], or any duration whose deadline
    /// overflows the instant type - means no deadline, so the walk runs to
    /// the page cap; the trait must not panic on a caller's budget. The
    /// default reads the whole directory as a single slice, which is all a
    /// test double needs; the real client enforces the budget and hands back
    /// the cursor.
    async fn walk_conversations(
        &self,
        start: Option<&str>,
        budget: Duration,
    ) -> Result<ConversationWalk, Box<WalkFailure>> {
        let _ = (start, budget);
        let (conversations, pages) = self.list_conversations().await.map_err(|error| {
            Box::new(WalkFailure {
                error,
                conversations: Vec::new(),
                pages: 0,
                resume: None,
                attempted: true,
            })
        })?;
        Ok(ConversationWalk { conversations, pages, resume: None, stop: WalkStop::Complete })
    }
    /// `conversations.history`: one page of a conversation's messages,
    /// newest first, with `oldest`/`newest` compared against each message's
    /// own `ts`, never its edit stamp.
    ///
    /// **Two things this read path does not deliver today, and the bound
    /// behind each:**
    ///
    /// - **A top-level edit below the conversation cursor.** The pass reads
    ///   the newest page plus, when that page does not reach the cursor, a
    ///   backlog walk from the cursor. Both are keyed on each message's own
    ///   `ts`, never its edit stamp, so an edit to a message the cursor has
    ///   passed is offered only while that message is still inside the
    ///   newest page; an edit above the cursor is read wherever it lands,
    ///   window or backlog. Slack does not hide it (a read walking back to
    ///   the message's ts range would return it): the cursor is the pass's
    ///   read position and the newest page its only reach below it. A
    ///   thread reply's correction is reached by the thread's periodic whole
    ///   read, which judges it against the edit watermark instead.
    /// - **A deletion.** A deleted message is absent from history, so there
    ///   is no frame to decide on at any read position. `message_changed`
    ///   and `message_deleted` are Events API shapes; the push route is a
    ///   separate decision.
    ///
    /// **An unreadable DM is skipped by its error, not by its identity.**
    /// A listed IM/MPIM whose history answers `channel_not_found` or
    /// `invalid_channel_id` is skipped with an info line on every pass: a
    /// user token cannot read it, and the code has no evidence beyond the
    /// error that it is any particular conversation.
    async fn history(
        &self,
        channel: &str,
        oldest: Option<&str>,
        newest: Option<&str>,
        limit: u32,
        cursor: Option<&str>,
    ) -> Result<MessagePage, SlackError>;
    async fn replies(
        &self,
        channel: &str,
        ts: &str,
        oldest: Option<&str>,
        limit: u32,
        cursor: Option<&str>,
    ) -> Result<MessagePage, SlackError>;
    /// Post one message, as a root or into an existing thread. Returns the
    /// posted message's `ts`, the handle a reply, an edit, a delete and a
    /// reaction all take, and the channel it landed in - a request can
    /// address a user id or a channel name instead of the conversation id.
    async fn post_message(
        &self,
        channel: &str,
        text: &str,
        thread_ts: Option<&str>,
    ) -> Result<PostedMessage, SlackError>;
    /// Replace the text of one of the authenticated user's own messages.
    async fn update_message(&self, channel: &str, ts: &str, text: &str) -> Result<(), SlackError>;
    /// Delete one of the authenticated user's own messages.
    async fn delete_message(&self, channel: &str, ts: &str) -> Result<(), SlackError>;
    /// Add or remove one reaction on a message.
    async fn set_reaction(
        &self,
        channel: &str,
        ts: &str,
        name: &str,
        add: bool,
    ) -> Result<(), SlackError>;
    /// GET an absolute URL with the bearer attached, for a private file.
    async fn get_bytes(&self, url: &str) -> Result<Vec<u8>, SlackError>;
    /// POST raw bytes to an absolute pre-signed URL, with no bearer.
    async fn post_bytes(&self, url: &str, body: Vec<u8>) -> Result<(), SlackError>;
    /// `files.info` for one file id.
    async fn file_info(&self, id: &str) -> Result<SlackFile, SlackError>;
    /// `files.getUploadURLExternal`: the pre-signed URL to POST the bytes
    /// to, plus the file id the completion call needs.
    async fn get_upload_url(
        &self,
        name: &str,
        length: usize,
    ) -> Result<(String, String), SlackError>;
    /// `files.completeUploadExternal`, which can be called once only.
    /// Returns the files it reports: when Slack fills their `shares`, that
    /// already names the message the upload was posted as.
    async fn complete_upload(
        &self,
        file_id: &str,
        channel: &str,
        thread_ts: Option<&str>,
    ) -> Result<Vec<SlackFile>, SlackError>;
    /// `search.messages`, always timestamp-ordered. The cursor follows a
    /// previous page when one sweep has more hits than one page holds.
    async fn search_messages(
        &self,
        query: &str,
        count: u32,
        cursor: Option<&str>,
    ) -> Result<SearchPage, SlackError>;
    /// `users.info` for one user id.
    async fn user_info(&self, user: &str) -> Result<SlackUser, SlackError>;
    /// Every member in the workspace. Deactivated members are included so
    /// the caller decides what a row means.
    async fn list_users(&self) -> Result<Vec<SlackUser>, SlackError>;
    /// `pins.list` for one conversation.
    async fn pins(&self, channel: &str) -> Result<Vec<SlackPin>, SlackError>;
    /// `bookmarks.list` for one conversation.
    async fn bookmarks(&self, channel: &str) -> Result<Vec<SlackBookmark>, SlackError>;
}

#[async_trait::async_trait]
impl SlackApi for SlackClient {
    async fn auth_test(&self) -> Result<AuthTest, SlackError> {
        SlackClient::auth_test(self).await
    }

    async fn list_conversations(&self) -> Result<(Vec<SlackConversation>, usize), SlackError> {
        SlackClient::list_conversations(self).await
    }

    async fn walk_conversations(
        &self,
        start: Option<&str>,
        budget: Duration,
    ) -> Result<ConversationWalk, Box<WalkFailure>> {
        walk_directory(start, budget, |cursor| async move {
            let mut params =
                vec![("types", CONVERSATION_TYPES.to_owned()), ("limit", "200".to_owned())];
            if let Some(cursor) = cursor {
                params.push(("cursor", cursor));
            }
            let body = self.call_text("users.conversations", &params).await?;
            let page = decode_conversations_page(&body)?;
            Ok((page.conversations, page.next_cursor))
        })
        .await
    }

    async fn conversation_info(&self, channel: &str) -> Result<SlackConversation, SlackError> {
        SlackClient::conversation_info(self, channel).await
    }

    async fn history(
        &self,
        channel: &str,
        oldest: Option<&str>,
        newest: Option<&str>,
        limit: u32,
        cursor: Option<&str>,
    ) -> Result<MessagePage, SlackError> {
        SlackClient::history(self, channel, oldest, newest, limit, cursor).await
    }

    async fn replies(
        &self,
        channel: &str,
        ts: &str,
        oldest: Option<&str>,
        limit: u32,
        cursor: Option<&str>,
    ) -> Result<MessagePage, SlackError> {
        SlackClient::replies(self, channel, ts, oldest, limit, cursor).await
    }

    async fn post_message(
        &self,
        channel: &str,
        text: &str,
        thread_ts: Option<&str>,
    ) -> Result<PostedMessage, SlackError> {
        SlackClient::post_message(self, channel, text, thread_ts).await
    }

    async fn update_message(&self, channel: &str, ts: &str, text: &str) -> Result<(), SlackError> {
        SlackClient::update_message(self, channel, ts, text).await
    }

    async fn delete_message(&self, channel: &str, ts: &str) -> Result<(), SlackError> {
        SlackClient::delete_message(self, channel, ts).await
    }

    async fn set_reaction(
        &self,
        channel: &str,
        ts: &str,
        name: &str,
        add: bool,
    ) -> Result<(), SlackError> {
        SlackClient::set_reaction(self, channel, ts, name, add).await
    }

    async fn get_bytes(&self, url: &str) -> Result<Vec<u8>, SlackError> {
        SlackClient::get_bytes(self, url).await
    }

    async fn post_bytes(&self, url: &str, body: Vec<u8>) -> Result<(), SlackError> {
        SlackClient::post_bytes(self, url, body).await
    }

    async fn file_info(&self, id: &str) -> Result<SlackFile, SlackError> {
        SlackClient::file_info(self, id).await
    }

    async fn get_upload_url(
        &self,
        name: &str,
        length: usize,
    ) -> Result<(String, String), SlackError> {
        SlackClient::get_upload_url(self, name, length).await
    }

    async fn complete_upload(
        &self,
        file_id: &str,
        channel: &str,
        thread_ts: Option<&str>,
    ) -> Result<Vec<SlackFile>, SlackError> {
        SlackClient::complete_upload(self, file_id, channel, thread_ts).await
    }

    async fn search_messages(
        &self,
        query: &str,
        count: u32,
        cursor: Option<&str>,
    ) -> Result<SearchPage, SlackError> {
        SlackClient::search_messages(self, query, count, cursor).await
    }

    async fn user_info(&self, user: &str) -> Result<SlackUser, SlackError> {
        SlackClient::user_info(self, user).await
    }

    async fn list_users(&self) -> Result<Vec<SlackUser>, SlackError> {
        SlackClient::list_users(self).await
    }

    async fn pins(&self, channel: &str) -> Result<Vec<SlackPin>, SlackError> {
        SlackClient::pins(self, channel).await
    }

    async fn bookmarks(&self, channel: &str) -> Result<Vec<SlackBookmark>, SlackError> {
        SlackClient::bookmarks(self, channel).await
    }
}

/// The largest text `chat.postMessage` carries without truncating. The
/// probe measured a silent cut at 4000 with `ok: true`, so a longer draft
/// is split and posted in sequence rather than quietly halved.
pub const POST_LIMIT: usize = 4000;

/// Budget per part once a draft is split, leaving room for the `[i/n] `
/// prefix each part carries.
const POST_PART_BUDGET: usize = 3800;

/// Split `text` into parts each under [`POST_LIMIT`], numbered so a
/// reader can see the order. Text at or under the limit is one part.
pub fn split_for_post(text: &str) -> Vec<String> {
    if text.chars().count() <= POST_LIMIT {
        return vec![text.to_owned()];
    }
    let chars: Vec<char> = text.chars().collect();
    let total = chars.len().div_ceil(POST_PART_BUDGET);
    chars
        .chunks(POST_PART_BUDGET)
        .enumerate()
        .map(|(index, chunk)| {
            format!("[{}/{}] {}", index + 1, total, chunk.iter().collect::<String>())
        })
        .collect()
}

/// Whether `text` carries a mention of `user_id`.
pub fn mentions(text: &str, user_id: &str) -> bool {
    text.contains(&format!("<@{user_id}>"))
}

/// Every user id a message's text tags, once each, in order of appearance.
/// Slack writes a mention as `<@U...>`, optionally carrying a display label
/// after a `|`; a channel reference and a link start with a different sigil
/// and are not people.
pub fn mention_ids(text: &str) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("<@") {
        let after = &rest[start + 2..];
        let Some(end) = after.find('>') else { break };
        let id = after[..end].split('|').next().unwrap_or_default();
        if is_user_id(id) && !ids.iter().any(|seen| seen == id) {
            ids.push(id.to_owned());
        }
        rest = &after[end + 1..];
    }
    ids
}

/// Whether a token is a Slack user id rather than some other `<@...>` text.
fn is_user_id(id: &str) -> bool {
    id.chars().next().is_some_and(|first| first.is_ascii_alphabetic())
        && id.chars().all(|ch| ch.is_ascii_alphanumeric())
}

/// The prose a message reads as when a card quotes it: Slack's mrkdwn is
/// flattened - a mention is `@name` from `names` (the bare id when it
/// cannot be named), a link its label or address, and `*text*` its text.
/// A token this does not understand is left exactly as written. Flattening
/// stops once `limit` non-space characters have been emitted, which is
/// enough for the excerpt bound; a single long token still scans the text
/// after the bound.
pub fn flatten_mrkdwn<S: BuildHasher>(
    text: &str,
    names: &HashMap<String, String, S>,
    limit: usize,
) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len().min(limit.saturating_mul(2)));
    let mut non_space = 0usize;
    let mut index = 0;
    while index < chars.len() && non_space <= limit {
        match chars[index] {
            // Only a recognised token is markup; a literal `<` in the text
            // is not a bracket that runs to the next `>` somewhere later.
            '<' => {
                let token = chars[index + 1..]
                    .iter()
                    .position(|&ch| ch == '>')
                    .map(|offset| index + 1 + offset)
                    .filter(|end| is_markup_token(&chars[index + 1..*end]));
                if let Some(end) = token {
                    let inner: String = chars[index + 1..end].iter().collect();
                    let flat = flatten_token(&inner, names);
                    non_space += flat.chars().filter(|ch| !ch.is_whitespace()).count();
                    out.push_str(&flat);
                    index = end + 1;
                } else {
                    out.push('<');
                    non_space += 1;
                    index += 1;
                }
            }
            // A `*` pair is bold only where Slack would read it as bold; a
            // glob such as `src/*.rs` keeps both stars.
            '*' if opens_bold(&chars, index) => {
                if let Some(close) = first_bold_closer(&chars, index) {
                    let inner: String = chars[index + 1..close].iter().collect();
                    let flat = flatten_mrkdwn(&inner, names, limit);
                    non_space += flat.chars().filter(|ch| !ch.is_whitespace()).count();
                    out.push_str(&flat);
                    index = close + 1;
                } else {
                    out.push('*');
                    non_space += 1;
                    index += 1;
                }
            }
            ch => {
                if !ch.is_whitespace() {
                    non_space += 1;
                }
                out.push(ch);
                index += 1;
            }
        }
    }
    out
}

/// A `*` opens a bold span only at a word boundary, with text after it and
/// no doubled marker either side - the `**` of a literal and the `*` of a
/// glob are literals rather than openers. The rule mirrors `strip_emphasis`
/// in `forge-server`'s `envelope.rs`; a change there should move here.
fn opens_bold(chars: &[char], at: usize) -> bool {
    let before = at.checked_sub(1).and_then(|p| chars.get(p));
    let after = chars.get(at + 1).copied();
    before.is_none_or(|p| !p.is_alphanumeric() && *p != '*')
        && after.is_some_and(|n| !n.is_whitespace() && n != '*')
}

/// The first `*` after `open` able to close a span opened there: non-space
/// before it, no word character after it, and no ability to open a span of
/// its own - otherwise the two stars of a pair of globs would close a span
/// between them.
fn first_bold_closer(chars: &[char], open: usize) -> Option<usize> {
    ((open + 1)..chars.len()).find(|&j| {
        chars[j] == '*'
            && chars.get(j - 1).is_some_and(|p| !p.is_whitespace())
            && chars.get(j + 1).is_none_or(|n| !n.is_alphanumeric())
            && !opens_bold(chars, j)
    })
}

/// Whether `<token>` is one of Slack's markup tokens rather than text that
/// happens to sit between two brackets.
fn is_markup_token(token: &[char]) -> bool {
    match token.first().copied() {
        Some('@' | '#' | '!') => true,
        Some('h') => {
            token.starts_with(&['h', 't', 't', 'p', 's', ':', '/', '/'])
                || token.starts_with(&['h', 't', 't', 'p', ':', '/', '/'])
        }
        Some('m') => token.starts_with(&['m', 'a', 'i', 'l', 't', 'o', ':']),
        _ => false,
    }
}

/// One `<...>` token flattened. A mention takes its name from `names`, a
/// link its label or address; a channel reference, a broadcast and any
/// token this does not recognise keep their own text.
fn flatten_token<S: BuildHasher>(inner: &str, names: &HashMap<String, String, S>) -> String {
    if let Some(rest) = inner.strip_prefix('@') {
        let id = rest.split('|').next().unwrap_or_default();
        if is_user_id(id) {
            return names.get(id).map_or_else(|| id.to_owned(), |name| format!("@{name}"));
        }
        return format!("<{inner}>");
    }
    if inner.starts_with('#') || inner.starts_with('!') {
        return format!("<{inner}>");
    }
    match inner.split_once('|') {
        Some((_, label)) if !label.is_empty() => label.to_owned(),
        Some((address, _)) => address.to_owned(),
        None => inner.to_owned(),
    }
}

/// One flattened line of a message's text, for a card that quotes it: the
/// whitespace collapses, and a line past `limit` characters stops at the
/// last space before the bound where there is one, marked with an ellipsis.
pub fn one_line_excerpt(text: &str, limit: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= limit {
        return flat;
    }
    let prefix: String = flat.chars().take(limit).collect();
    let kept = prefix.rfind(' ').map_or(prefix.as_str(), |at| &prefix[..at]);
    format!("{}...", kept.trim_end())
}

/// Every message a file was shared as, as `(conversation, ts)`. The
/// conversation is the share's own - the channel Slack posted into, which
/// need not be the string the upload was addressed with. Both the upload's
/// answer and `files.info` carry these when Slack fills them.
pub fn shared_messages(file: &SlackFile) -> Vec<(String, String)> {
    file.shares
        .public
        .iter()
        .chain(file.shares.private.iter())
        .flat_map(|(conversation, shares)| {
            shares.iter().map(move |share| (conversation.clone(), share.ts.clone()))
        })
        .collect()
}

/// Whether one subscription wants this message. forge posts as the user, so
/// a message is refused by identity - its ts in the outbound ledger - and
/// never by author: refusing every message the user wrote drops the user's
/// typed replies, and a thread they are in then reads one-sided. The refusal is
/// per session: a post one session made through forge still reaches every
/// other subscriber, so a shared thread reads whole on every side.
fn matches(
    subscription: &SlackSubscription,
    conversation: &SlackConversation,
    text: &str,
    ts: &str,
    user_id: &str,
    own_post: &dyn Fn(&str, &SlackThreadOwner) -> bool,
) -> bool {
    let owner = SlackThreadOwner {
        project: subscription.project.clone(),
        team_role: subscription.team_role.clone(),
    };
    if own_post(ts, &owner) {
        return false;
    }
    match &subscription.target {
        SlackSubscriptionTarget::DirectMessages => conversation.is_im || conversation.is_mpim,
        SlackSubscriptionTarget::Conversation { id, mode, .. } => {
            id == &conversation.id
                && match mode {
                    SlackWatchMode::All => true,
                    SlackWatchMode::MentionsOnly => mentions(text, user_id),
                }
        }
        // Swept by search, never by conversation.
        SlackSubscriptionTarget::Mentions => false,
    }
}

/// Whether any of `subscriptions` wants this message.
pub fn wants(
    subscriptions: &[SlackSubscription],
    conversation: &SlackConversation,
    text: &str,
    ts: &str,
    user_id: &str,
    own_post: &dyn Fn(&str, &SlackThreadOwner) -> bool,
) -> bool {
    subscriptions.iter().any(|s| matches(s, conversation, text, ts, user_id, own_post))
}

/// Whether any subscription names this conversation, ignoring the mode and
/// the author. Decides which conversations a sweep fetches history for: a
/// mentions-only subscription still has to look, or it would never see a
/// mention arrive.
fn targets(subscriptions: &[SlackSubscription], conversation: &SlackConversation) -> bool {
    subscriptions.iter().any(|subscription| covers(subscription, conversation))
}

/// Whether one subscription watches this conversation at all, whatever its
/// mode and whoever wrote the message.
fn covers(subscription: &SlackSubscription, conversation: &SlackConversation) -> bool {
    match &subscription.target {
        SlackSubscriptionTarget::DirectMessages => conversation.is_im || conversation.is_mpim,
        SlackSubscriptionTarget::Conversation { id, .. } => id == &conversation.id,
        // Swept by search, never by conversation.
        SlackSubscriptionTarget::Mentions => false,
    }
}

/// Whether a delivered block's thread-ts high-water belongs to this
/// subscription. **Only a subscription that wants every reply may keep
/// one.** A `mentions`-mode subscription receives the messages that named
/// it; recording their thread ts as the destination's high-water makes the
/// thread walk skip every non-mention reply below that ts, which the
/// subscription would otherwise have been handed once it is in the thread.
fn records_thread_high_water(subscription: &SlackSubscription) -> bool {
    match &subscription.target {
        SlackSubscriptionTarget::DirectMessages => true,
        SlackSubscriptionTarget::Conversation { mode, .. } => matches!(mode, SlackWatchMode::All),
        SlackSubscriptionTarget::Mentions => false,
    }
}

/// Whether this subscription wants a thread's replies. Watching a
/// conversation is not the same as wanting everything in it: a
/// `mentions`-mode subscription asked to be told when it is named, and it is
/// told through the match, so it owns no thread - or every thread the sweep
/// anchors would deliver every reply to a session that asked for mentions.
/// A `Mentions` target is swept by search and owns no conversation at all.
fn owns_threads(subscription: &SlackSubscription, conversation: &SlackConversation) -> bool {
    covers(subscription, conversation)
        && !matches!(
            &subscription.target,
            SlackSubscriptionTarget::Conversation { mode: SlackWatchMode::MentionsOnly, .. }
        )
}

/// The thread a delivered message anchors: its own thread when it is a
/// reply, the thread it starts when it is a parent that already has
/// replies, and nothing for a plain top-level message - or every message
/// would grow the tracked set.
fn followed_parent_of(message: &SlackHistoryMessage) -> Option<String> {
    message.thread_ts.clone().or_else(|| is_thread_parent(message).then(|| message.ts.clone()))
}

/// The anchor a subscription's own rule puts on a thread it follows: its
/// owner, its id, and the class the rule gives the thread. The conversation
/// wrap and the DM class anchor every reply; a mentions-mode watch anchors
/// only what named the user.
fn subscribed_anchor(
    subscription: &SlackSubscription,
    class: ThreadAnchorClass,
) -> ThreadOwnerAnchor {
    ThreadOwnerAnchor::subscribed(
        SlackThreadOwner {
            project: subscription.project.clone(),
            team_role: subscription.team_role.clone(),
        },
        subscription.id,
        class,
    )
}

/// The anchor a conversation-level follow puts on a thread: AllWatch for a
/// watch that owns its replies, Mention for a mentions-mode one.
fn thread_anchor(subscription: &SlackSubscription) -> ThreadOwnerAnchor {
    let class = if records_thread_high_water(subscription) {
        ThreadAnchorClass::AllWatch
    } else {
        ThreadAnchorClass::Mention
    };
    subscribed_anchor(subscription, class)
}

/// The corrections one conversation block handed over, per parent and per
/// destination: a correction's stamp is shared, but which corrections a
/// destination holds is not. Each destination's entry is its corrected
/// replies as `(reply ts, edit stamp)`, so the advance proves the SET per
/// destination: a destination handed a newer correction but not an older
/// one still has the older one cleared below its newest stamp, and the
/// shared mark is the only path back to it (#3230).
type HandedEdits =
    HashMap<String, Vec<(SlackThreadOwner, std::collections::BTreeMap<String, String>)>>;

/// Record one message a conversation block handed to a subscription: the
/// per-pass dedupe set and the thread's edit stamp per destination. Kept out
/// of the delivery loop so the per-thread delivery high-water bookkeeping
/// beside it stays readable. **The thread anchor is not recorded here**: a
/// Committed or Held answer anchors every matched reply (a parked or routed
/// block holds its messages in flight but still follows their threads), and
/// the loop writes it before this call; a Failed answer skips the anchor
/// that pass, and the sweep re-runs the message (#3284, L1).
fn hand_over_message(
    conversation: &str,
    subscription: &SlackSubscription,
    message: &SlackHistoryMessage,
    handed: &mut HashSet<(String, String, Option<String>, String)>,
    handed_edits: &mut HandedEdits,
) {
    let owner = SlackThreadOwner {
        project: subscription.project.clone(),
        team_role: subscription.team_role.clone(),
    };
    handed.insert((
        conversation.to_owned(),
        owner.project.clone(),
        owner.team_role.clone(),
        message.ts.clone(),
    ));
    let Some(parent_ts) = followed_parent_of(message) else { return };
    if message.ts != parent_ts
        && let Some(edited) = message.edited.as_deref()
    {
        // **The stamp is per destination and per reply.** One shared max
        // would say every destination had the newest correction whenever
        // any one did; a per-destination max would say a destination that
        // held one newer correction also held every older one (#3230).
        let handed_to = handed_edits.entry(parent_ts.clone()).or_default();
        if !handed_to.iter().any(|(seen, _)| seen == &owner) {
            handed_to.push((owner.clone(), std::collections::BTreeMap::new()));
        }
        if let Some((_, corrections)) = handed_to.iter_mut().find(|(seen, _)| seen == &owner) {
            match corrections.get_mut(&message.ts) {
                Some(stamp) => {
                    if edited > stamp.as_str() {
                        edited.clone_into(stamp);
                    }
                }
                None => {
                    corrections.insert(message.ts.clone(), edited.to_owned());
                }
            }
        }
    }
}

/// Whether a message is a thread's parent, which is what decides whose
/// replies the sweep fetches. Slack sends a parent with `thread_ts` equal
/// to its own `ts`; `thread_ts` being present therefore says nothing about
/// whether a message is a reply, and a parent is instead the message that
/// reports replies and is its own thread root.
fn is_thread_parent(message: &SlackHistoryMessage) -> bool {
    message.reply_count > 0 && message.thread_ts.as_deref() == Some(message.ts.as_str())
}

/// Whether a thread is one the user is in, read from its replies: their own
/// message, or one that names them.
///
/// They reply from the Slack app rather than through forge, so this is
/// detected from the wire rather than remembered from forge's own record.
/// A mention counts, because being named in a thread is the other half of
/// the spec's rule.
fn participating(replies: &[SlackHistoryMessage], user_id: &str) -> bool {
    replies
        .iter()
        .any(|reply| reply.user.as_deref() == Some(user_id) || mentions(&reply.text, user_id))
}

/// The workspace's own identity, read from `auth.test` at most once a sweep.
struct OwnIdentity<'a> {
    /// The token's own user id, the one `auth.test` reports.
    id: &'a str,
    /// The name that id goes by; `asked` separates "not asked" from
    /// "asked, no name".
    name: Option<String>,
    asked: bool,
}

impl OwnIdentity<'_> {
    /// The name the token's own user goes by, asked of `auth.test` once a
    /// sweep. A failed call reads as no name; a throttle belongs to the
    /// sweep.
    async fn resolve_name(
        &mut self,
        api: &dyn SlackApi,
        workspace: &str,
        calls: &mut SweepCalls,
    ) -> Result<Option<&str>, SlackError> {
        if !self.asked {
            // The attempt is the call: a 429 or a transport failure still
            // spent it, and the budget record must say so.
            calls.auth_test += 1;
            match api.auth_test().await {
                Ok(auth) => self.name = Some(auth.user).filter(|name| !name.is_empty()),
                Err(error @ SlackError::RateLimited { .. }) => return Err(error),
                Err(error) => {
                    tracing::warn!(
                        target: "forge_tools::slack",
                        event_name = "slack_auth_test_failed",
                        workspace,
                        %error,
                        "auth.test failed; the author falls back to the name on the message, the app's on an app-authored post",
                    );
                }
            }
            self.asked = true;
        }
        Ok(self.name.as_deref())
    }
}

/// The name to show for a message's author, asked once per user per
/// conversation, or `None` when no name is known - the block drops the
/// clause rather than printing a raw id.
///
/// The conversation owns the memo so the same author costs one lookup however
/// many messages they sent; the host owns the longer memory, because a name is
/// worth keeping across sweeps. What the host keeps is only what Slack
/// settled: that a user has no name, or none worth showing. A lookup that
/// failed for any other reason - a dead socket, a 5xx, a throttled call -
/// says nothing about the user, so it is not remembered and the next message
/// asks again.
async fn author_of(
    host: &dyn SlackHost,
    api: &dyn SlackApi,
    workspace: &str,
    message: &SlackHistoryMessage,
    names: &mut HashMap<String, Option<String>>,
    own: &mut OwnIdentity<'_>,
    calls: &mut SweepCalls,
) -> Result<Option<String>, SlackError> {
    let Some(user) = message.user.as_deref() else { return Ok(None) };
    if let Some(known) = names.get(user) {
        return Ok(known.clone());
    }
    let name = resolve_author(host, api, workspace, message, own, calls).await?;
    names.insert(user.to_owned(), name.clone());
    Ok(name)
}

/// The name the token's own user goes by. A failed `auth.test` falls back to
/// the name the host already learned; `None` only when neither is known, and
/// the caller then uses whatever the wire offered.
///
/// Kept on the host as well as in `own`, because the host outlives a
/// sweep: a later `auth.test` that fails must not resurrect an app name
/// the host remembered.
async fn own_name(
    host: &dyn SlackHost,
    api: &dyn SlackApi,
    workspace: &str,
    own: &mut OwnIdentity<'_>,
    calls: &mut SweepCalls,
) -> Result<Option<String>, SlackError> {
    let id = own.id;
    if let Some(name) = own.resolve_name(api, workspace, calls).await? {
        host.set_user_name(workspace, id, name);
        return Ok(Some(name.to_owned()));
    }
    Ok(host.user_name(workspace, own.id).filter(|name| !name.is_empty()))
}

/// Resolves one author outright, without the per-conversation memo
/// [`author_of`] keeps.
async fn resolve_author(
    host: &dyn SlackHost,
    api: &dyn SlackApi,
    workspace: &str,
    message: &SlackHistoryMessage,
    own: &mut OwnIdentity<'_>,
    calls: &mut SweepCalls,
) -> Result<Option<String>, SlackError> {
    let Some(user) = message.user.as_deref() else { return Ok(None) };
    // A message the user posts through the Slack app carries the app's
    // `bot_profile`; their own id is recognised before that name is read.
    if user == own.id
        && let Some(name) = own_name(host, api, workspace, own, calls).await?
    {
        return Ok(Some(name));
    }
    if let Some(known) = host.user_name(workspace, user) {
        // An empty name is what a settled refusal leaves behind.
        return Ok((!known.is_empty()).then_some(known));
    }
    // A bot names itself in the payload, but an empty name there is no name:
    // it falls through to the lookup rather than being kept as one.
    let inline = message.bot_name.as_deref().filter(|name| !name.is_empty()).map(str::to_owned);
    let name = if let Some(name) = inline {
        Some(name)
    } else {
        {
            // The attempt is the call, whether or not it lands: a 429 or a
            // transport failure still spent a users.info from the tier.
            calls.users_info += 1;
            match api.user_info(user).await {
                Ok(found) => Some(found.name).filter(|name| !name.is_empty()),
                // A rate limit belongs to the sweep: the pump has to back off
                // the way it does for every other call.
                Err(error @ SlackError::RateLimited { .. }) => return Err(error),
                // Slack says there is no such user, which is settled: asking
                // again would spend a call on every message from them forever.
                Err(SlackError::Api { error, .. }) if error == "user_not_found" => {
                    tracing::debug!(
                        target: "forge_tools::slack",
                        workspace,
                        user,
                        error = %error,
                        "slack knows no user by this id; the message carries no name",
                    );
                    None
                }
                // Anything else is forge's own call failing, and the reader
                // sees it as a message with no author at all - so it is
                // reported where the default log shows it, and nothing about
                // the user is remembered. Once per author: a failure that
                // persists would otherwise say so for every author on every
                // tick, and the retry is what recovers it, not the line.
                Err(error) => {
                    if host.first_author_failure(workspace, user) {
                        tracing::warn!(
                            target: "forge_tools::slack",
                            event_name = "slack_author_resolve_failed",
                            workspace,
                            user,
                            %error,
                            "resolving a slack author failed; the message carries no name this time",
                        );
                    } else {
                        tracing::debug!(
                            target: "forge_tools::slack",
                            workspace,
                            user,
                            %error,
                            "resolving a slack author failed again",
                        );
                    }
                    return Ok(None);
                }
            }
        }
    };
    host.set_user_name(workspace, user, name.as_deref().unwrap_or_default());
    Ok(name)
}

/// The display name for a user id, from the host's cache or a `users.info`
/// lookup that is then remembered. `None` when the id cannot be named - the
/// caller draws the id rather than a guess. A failure that is not settled is
/// not remembered, so a later ask tries again.
pub async fn user_display_name(
    host: &dyn SlackHost,
    api: &dyn SlackApi,
    workspace: &str,
    user: &str,
) -> Option<String> {
    if let Some(known) = host.user_name(workspace, user) {
        return (!known.is_empty()).then_some(known);
    }
    match api.user_info(user).await {
        Ok(found) => {
            let name = Some(found.name).filter(|name| !name.is_empty());
            host.set_user_name(workspace, user, name.as_deref().unwrap_or_default());
            name
        }
        // Slack says there is no such user, which is settled: remember the
        // miss so every later draft does not spend a call on it.
        Err(SlackError::Api { error, .. }) if error == "user_not_found" => {
            host.set_user_name(workspace, user, "");
            None
        }
        Err(error) => {
            if host.first_draft_user_failure(workspace, user) {
                tracing::warn!(
                    target: "forge_tools::slack",
                    event_name = "slack_draft_user_unreadable",
                    workspace,
                    user,
                    %error,
                    "resolving a slack user for a held draft failed; the card draws the id",
                );
            } else {
                tracing::debug!(
                    target: "forge_tools::slack",
                    event_name = "slack_draft_user_unreadable",
                    workspace,
                    user,
                    %error,
                    "resolving a slack user for a held draft failed again",
                );
            }
            None
        }
    }
}

const API_ROOT: &str = "https://slack.com/api";

/// Used when the response carries no `Retry-After`.
pub(crate) const RETRY_FALLBACK: Duration = Duration::from_secs(5);
/// Floor for a `Retry-After` that asks for no wait at all. `Retry-After: 0`
/// is legal, and retrying at once is the opposite of what it asked.
pub(crate) const RETRY_FLOOR: Duration = Duration::from_secs(1);
/// Ceiling for a hostile or broken `Retry-After`.
pub(crate) const RETRY_CAP: Duration = Duration::from_secs(60);

/// What to wait after a 429. Slack sends whole seconds.
pub(crate) fn retry_delay(retry_after_secs: Option<u64>) -> Duration {
    match retry_after_secs {
        None => RETRY_FALLBACK,
        Some(secs) => Duration::from_secs(secs).clamp(RETRY_FLOOR, RETRY_CAP),
    }
}

/// Slack's whole-second `Retry-After`, when the response carries one.
fn retry_after_of(response: &reqwest::Response) -> Option<u64> {
    response
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
}

/// Bounded so a gateway's error page cannot flood the log or the tool output.
const BODY_PREFIX_LEN: usize = 200;

fn body_prefix(body: &str) -> String {
    body.chars().take(BODY_PREFIX_LEN).collect()
}

/// A non-success status other than 429. The body may be an HTML error
/// page, which the envelope decoder would report as a JSON parse failure
/// - the status is what the operator needs, so name it and bound the body.
fn status_failure(method: &str, status: reqwest::StatusCode, body: &str) -> SlackError {
    SlackError::Transport {
        method: method.to_owned(),
        detail: format!("HTTP {status}: {}", body_prefix(body)),
    }
}

/// `application/x-www-form-urlencoded` body for one call.
fn encode_form(params: &[(&str, String)]) -> String {
    let mut serializer = form_urlencoded::Serializer::new(String::new());
    for (key, value) in params {
        serializer.append_pair(key, value);
    }
    serializer.finish()
}

/// `Debug` is hand-written because the token must never be printed.
pub struct SlackClient {
    http: reqwest::Client,
    token: String,
}

impl std::fmt::Debug for SlackClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SlackClient").finish_non_exhaustive()
    }
}

#[derive(Debug, Clone)]
pub enum SlackError {
    /// Slack answered `ok: false`. `needed` names the scope when it is a scope failure.
    Api { method: String, error: String, needed: Option<String> },
    /// The transport failed, or the body was not the envelope we expect.
    Transport { method: String, detail: String },
    /// HTTP 429. Slack's Web API surfaces these as a status, not an `ok: false`.
    RateLimited { method: String, retry_after: Duration },
    /// A walk hit its page cap. The pages collected are the oldest the walk
    /// saw, not the whole thread, so it is a refusal rather than a success:
    /// advancing a cursor over a partial read would hide every reply past
    /// the cap for good.
    Truncated { method: String, pages: usize },
}

impl std::fmt::Display for SlackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Api { method, error, needed } => {
                write!(f, "slack {method} failed: {error}")?;
                if let Some(needed) = needed {
                    write!(f, " (needs {needed})")?;
                }
                Ok(())
            }
            Self::Transport { method, detail } => write!(f, "slack {method} transport: {detail}"),
            Self::RateLimited { method, retry_after } => {
                write!(f, "slack {method} rate limited, retry in {}s", retry_after.as_secs())
            }
            Self::Truncated { method, pages } => {
                write!(
                    f,
                    "slack {method} exceeded {pages} pages; the walk is longer than forge reads"
                )
            }
        }
    }
}

impl std::error::Error for SlackError {}

/// Slack wraps every payload in `ok`, and reports logical failures with HTTP 200.
#[derive(Deserialize)]
struct Envelope<T> {
    ok: bool,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    needed: Option<String>,
    #[serde(flatten)]
    value: T,
}

/// Split out of `call` so the envelope rules are testable without HTTP.
pub(crate) fn decode_envelope<T: DeserializeOwned>(
    method: &str,
    body: &str,
) -> Result<T, SlackError> {
    let envelope: Envelope<T> = serde_json::from_str(body).map_err(|detail| {
        SlackError::Transport { method: method.to_owned(), detail: detail.to_string() }
    })?;
    if !envelope.ok {
        return Err(SlackError::Api {
            method: method.to_owned(),
            error: envelope.error.unwrap_or_else(|| "unknown".to_owned()),
            needed: envelope.needed,
        });
    }
    Ok(envelope.value)
}

/// Messages fetched per `conversations.history` call.
const SWEEP_LIMIT: u32 = 200;

/// A cursor Slack hands back unchanged must not spin the history walk
/// forever, the same guard the conversation walk carries.
const MAX_HISTORY_PAGES: usize = 200;

/// A cursor Slack hands back unchanged must not spin the reply walk
/// forever, the same guard the conversation walk carries.
const MAX_REPLY_PAGES: usize = 200;

/// How often a followed thread is read whole. The per-tick walk is cheap -
/// it re-reads from the newest reply - so this is the only pass that finds a
/// correction to a reply below that one, and reading every long thread whole
/// on every tick would spend the sweep's rate budget.
const FULL_THREAD_READ_INTERVAL: Duration = Duration::from_secs(600);

/// Whole-thread reads one sweep may spend. The walk is global, so the budget
/// is the pass's, not one conversation's; each read pages through its
/// thread, so the cap keeps one long thread from using calls the rest of the
/// set needs.
const MAX_FULL_THREAD_READS_PER_SWEEP: usize = 2;

/// The replies allowance the two sweeps share for one workspace: Tier 3 is
/// 50+ per minute per method, and the batch path's parent reads ride the
/// same bucket. One meter, split by scope below, so the two clocks cannot
/// each spend the whole allowance.
pub(crate) const REPLIES_BUDGET_PER_MIN: usize = 48;

/// The DM class's fixed share of the replies allowance. Its slower clock
/// covers the minority of the followed set - the measured Subspace DM-thread
/// rows are in named DMs and ride the conversation clock - so the
/// conversation walk keeps the rest and the DM slice never borrows from it.
///
/// **The clock is why the DM class's real rate is 4.8 calls a minute, not
/// 12.** A 150 s pass bursts at most one minute's share (12 calls), and
/// twelve calls every 150 s is 4.8/min sustained - the burst cap holds the
/// pass inside Tier 3 while the cycle lengthens. The number below is the
/// allowance; the rate the workspace actually sees is this divided by the
/// DM clock's minutes.
const DM_REPLIES_SHARE_PER_MIN: usize = 12;

/// The conversation walk's share: the workspace allowance minus the DM
/// class's fixed share. At the shipped 5 s clock the slice is three calls a
/// pass - 36 a minute - so the 725-thread followed set cycles in about
/// twenty minutes, or about thirty when a busy batch takes its share and
/// the walk is left its floor of two.
const CONVERSATION_REPLIES_SHARE_PER_MIN: usize = REPLIES_BUDGET_PER_MIN - DM_REPLIES_SHARE_PER_MIN;

/// The replies share one scope's clock may spend, per minute.
fn replies_share(scope: SweepScope) -> usize {
    match scope {
        SweepScope::Conversations => CONVERSATION_REPLIES_SHARE_PER_MIN,
        SweepScope::DirectMessages => DM_REPLIES_SHARE_PER_MIN,
    }
}

/// One pass's slice of a per-minute allowance: the share scaled to the
/// pass's interval, never more than one minute's share. A pass longer than
/// a minute - a 150 s DM clock, a slowed workspace - must not spend the
/// whole interval's allowance as one burst past the tier, so the cap holds
/// the burst at a minute and the cycle lengthens instead. A pass always
/// spends at least one call.
fn pass_budget(per_minute: usize, interval_secs: u64) -> usize {
    let interval = usize::try_from(interval_secs).unwrap_or(usize::MAX);
    per_minute.saturating_mul(interval).saturating_div(60).clamp(1, per_minute)
}

/// How many followed threads one pass may walk, from its scope's share.
fn thread_walk_budget(interval_secs: u64, scope: SweepScope) -> usize {
    pass_budget(replies_share(scope), interval_secs)
}

/// The calls a pass reserves for the followed-thread walk before the batch
/// parents take the rest, never fewer than two.
fn thread_walk_floor(slice: usize) -> usize {
    (slice / 2).max(2)
}

/// The batch parents' share of a pass's replies slice.
fn thread_walk_batch_limit(slice: usize) -> usize {
    slice.saturating_sub(thread_walk_floor(slice))
}

/// How many history calls one pass may spend, from the same scope split: the
/// two clocks share the method's tier too, so a conversation pass reading
/// one page per conversation cannot take the DM class's.
fn history_budget(interval_secs: u64, scope: SweepScope) -> usize {
    pass_budget(replies_share(scope), interval_secs)
}

/// One directory walk as the sweep reads it: the conversations, and the
/// pages the call spent. A cached answer is the same list with zero pages
/// and `WalkStop::Complete`: the budget counts `pages`, and the stop says
/// how the read ended.
pub struct ConversationWalk {
    pub conversations: Vec<SlackConversation>,
    /// The pages this walk's call paged through, which is how many calls it
    /// actually spent: the listing is paged, so a read is not a call.
    pub pages: usize,
    /// **Where this walk stopped**, `None` when there is no page to resume
    /// at. The `None` cases are three: a complete walk, a stuck walk with no
    /// position left to continue from, and a cached answer that walked
    /// nothing; [`WalkStop`] tells the first two apart, and a cached answer
    /// is `Complete`.
    pub resume: Option<String>,
    /// Why the walk stopped, so the host can name the condition with the
    /// workspace it holds.
    pub stop: WalkStop,
}

/// Why a directory walk stopped where it did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WalkStop {
    /// The walk reached the end of the directory.
    Complete,
    /// The slice's budget ran out; `resume` continues next pass.
    Budget,
    /// The page cap (`MAX_CONVERSATION_PAGES`) ended the slice; `resume` continues next
    /// pass, so a directory wider than the cap is read across passes.
    PageCap,
    /// The server handed back a page cursor this walk had already used.
    /// There is no position to resume, and walking it again would repeat
    /// the same pages; the next pass starts from the head.
    Stuck,
}

/// **A directory walk that stopped on an error carries what it walked.** The
/// API-level walk returns this with the completed pages and the failed
/// page's cursor (`resume`), so a head-started walk's progress survives the
/// error, the way the history walk's `FetchFailure` works. **The host holds
/// those and the caller charges**: the host seam inserts the completed pages
/// into its listing and stores the resume cursor, then re-raises the same
/// failure with `conversations` empty and `resume` cleared, while `pages`
/// and `attempted` stay for the caller's meter (`pages` plus one attempt
/// when `attempted` is set).
#[derive(Debug)]
pub struct WalkFailure {
    pub error: SlackError,
    /// The completed pages, kept so the caller can hold them.
    pub conversations: Vec<SlackConversation>,
    /// The pages spent before the error; the failed attempt is charged once
    /// more by the caller when `attempted` is set.
    pub pages: usize,
    /// Where the walk stopped: the failed page's cursor.
    pub resume: Option<String>,
    /// Whether a Slack call was actually made. A lock-wait timeout or a host
    /// that is gone spent nothing and must not be charged to the budget.
    pub attempted: bool,
}

/// The whole-walk bound for the shared directory read, derived from the page
/// cap rather than the single-request timeout (#3209): a user in a few
/// thousand conversations needs every page, and 30 s for the whole walk turns
/// a legitimate listing into a pass that sweeps nothing. 500 ms a page is
/// generous for one `users.conversations` response; a walk that outlives this
/// hands back its page cursor and the next pass carries on from there.
pub(crate) const CONVERSATION_WALK_TIMEOUT: Duration =
    Duration::from_millis(MAX_CONVERSATION_PAGES as u64 * 500);

/// Pages the directory from `start` until its end, the page cap, or `budget`.
/// Split from the HTTP call so the bound and the resume are testable without
/// a network: the closure fetches one page and names the next cursor.
async fn walk_directory<F, Fut>(
    start: Option<&str>,
    budget: Duration,
    mut fetch: F,
) -> Result<ConversationWalk, Box<WalkFailure>>
where
    F: FnMut(Option<String>) -> Fut,
    Fut: std::future::Future<Output = Result<(Vec<SlackConversation>, Option<String>), SlackError>>,
{
    // A budget the clock cannot hold means no deadline: `Duration::MAX`
    // from a caller must not panic the walk.
    let deadline = tokio::time::Instant::now().checked_add(budget);
    let mut out = Vec::new();
    let mut cursor: Option<String> = start.map(str::to_owned);
    // Every cursor handed out so far: a server that returns one twice has
    // no position to advance to, and resuming would walk the same pages
    // forever.
    let mut seen_cursors: HashSet<String> = cursor.iter().cloned().collect();
    let mut pages = 0;
    loop {
        let (page, next) = match fetch(cursor.clone()).await {
            Ok(page) => page,
            // **The error carries the walked pages and the failed page's
            // cursor.** Dropping them re-walked every completed page on the
            // next pass, uncounted; the history walk's `FetchFailure` has the
            // same shape.
            Err(error) => {
                return Err(Box::new(WalkFailure {
                    error,
                    conversations: out,
                    pages,
                    resume: cursor,
                    attempted: true,
                }));
            }
        };
        out.extend(page);
        pages += 1;
        match next {
            // A repeated cursor is not a position: stopped, with nothing to
            // resume that would not replay the same pages.
            Some(next) if seen_cursors.contains(&next) => {
                return Ok(ConversationWalk {
                    conversations: out,
                    pages,
                    resume: None,
                    stop: WalkStop::Stuck,
                });
            }
            // The cap slices a directory wider than any single pass: the
            // cursor resumes the rest next pass.
            Some(next) if pages >= MAX_CONVERSATION_PAGES => {
                return Ok(ConversationWalk {
                    conversations: out,
                    pages,
                    resume: Some(next),
                    stop: WalkStop::PageCap,
                });
            }
            // The budget decides whether the NEXT page starts, so the page
            // just walked is always kept and charged. No deadline (an
            // unrepresentable budget) runs the walk to the page cap.
            Some(next)
                if deadline.is_some_and(|deadline| tokio::time::Instant::now() >= deadline) =>
            {
                return Ok(ConversationWalk {
                    conversations: out,
                    pages,
                    resume: Some(next),
                    stop: WalkStop::Budget,
                });
            }
            Some(next) => {
                seen_cursors.insert(next.clone());
                cursor = Some(next);
            }
            None => {
                return Ok(ConversationWalk {
                    conversations: out,
                    pages,
                    resume: None,
                    stop: WalkStop::Complete,
                });
            }
        }
    }
}

/// What one pass spent, per Web API method, so the operator reads the fit
/// against Slack's per-method tiers instead of inferring it from 429s.
#[derive(Debug, Default)]
struct SweepCalls {
    conversations: usize,
    history: usize,
    replies: usize,
    search: usize,
    /// The `auth.test` attempts a pass made: the probe's handle lookup and
    /// the sweeps' own-name resolution. **Counted as attempts**: a 429 or a
    /// transport failure spent the call from the tier too.
    auth_test: usize,
    /// The `users.info` attempts the author resolution made, counted the
    /// same way: an attempt is a call whether or not it lands.
    users_info: usize,
    /// The `conversations.info` lookups a classless event needed, counted
    /// like every other attempt.
    conversation_info: usize,
    /// Followed threads the window proved quiet, which cost no call.
    window_skips: usize,
    /// Set when the replies slice ran out before the followed set did, so
    /// the walk resumes there next pass.
    deferred: bool,
    /// The scope's replies share and the pass's slice of it, so the record
    /// names the meter's arithmetic rather than only what it spent.
    replies_share_per_min: usize,
    thread_slice_budget: usize,
    history_slice_budget: usize,
    /// Where the pass started: the conversation and the followed thread the
    /// last pass stopped on, or `None` when it reached the head.
    conversation_resume: Option<String>,
    thread_resume: Option<String>,
    /// The threads the probe followed this pass.
    followed: usize,
}

impl SweepCalls {
    fn report(&self, workspace: &str, scope: SweepScope, rate_limited: Option<Duration>) {
        tracing::debug!(
            target: "forge_tools::slack::budget",
            event_name = "slack_sweep_budget",
            workspace,
            scope = scope.name(),
            users_conversations = self.conversations,
            conversations_history = self.history,
            conversations_replies = self.replies,
            conversations_info = self.conversation_info,
            auth_test = self.auth_test,
            users_info = self.users_info,
            replies_budget_per_min = REPLIES_BUDGET_PER_MIN,
            replies_share_per_min = self.replies_share_per_min,
            thread_slice_budget = self.thread_slice_budget,
            history_slice_budget = self.history_slice_budget,
            conversation_resume = ?self.conversation_resume,
            thread_resume = ?self.thread_resume,
            thread_window_skips = self.window_skips,
            thread_slice_deferred = self.deferred,
            retry_after_secs = rate_limited.map(|delay| delay.as_secs()),
            "slack sweep spent its calls",
        );
    }

    /// The socket path's call record: the same meter the sweeps write, so
    /// an operator reads one place for every path that spends Slack calls.
    /// A directory walk's pages and an author lookup are calls like any
    /// other, whether a sweep or an event asked for them.
    fn report_socket(&self, workspace: &str, rate_limited: Option<Duration>) {
        tracing::debug!(
            target: "forge_tools::slack::budget",
            event_name = "slack_sweep_budget",
            workspace,
            scope = "socket",
            users_conversations = self.conversations,
            conversations_history = self.history,
            conversations_replies = self.replies,
            conversations_info = self.conversation_info,
            search = self.search,
            auth_test = self.auth_test,
            users_info = self.users_info,
            retry_after_secs = rate_limited.map(|delay| delay.as_secs()),
            "slack socket spent its calls",
        );
    }

    fn report_mentions(&self, workspace: &str, rate_limited: Option<Duration>) {
        tracing::debug!(
            target: "forge_tools::slack::budget",
            event_name = "slack_sweep_budget",
            workspace,
            scope = "mentions",
            search_messages = self.search,
            auth_test = self.auth_test,
            users_info = self.users_info,
            conversations_info = self.conversation_info,
            retry_after_secs = rate_limited.map(|delay| delay.as_secs()),
            "slack sweep spent its calls",
        );
    }

    fn report_probe(&self, workspace: &str, rate_limited: Option<Duration>) {
        tracing::debug!(
            target: "forge_tools::slack::budget",
            event_name = "slack_sweep_budget",
            workspace,
            scope = "threads-probe",
            search_messages = self.search,
            auth_test = self.auth_test,
            threads_followed = self.followed,
            retry_after_secs = rate_limited.map(|delay| delay.as_secs()),
            "slack sweep spent its calls",
        );
    }
}

/// One pass's slice of the followed-thread walk: where it resumes, how many
/// replies calls it may spend, and where it got to.
struct ThreadWalk {
    /// Replies calls this pass may spend, from its clock's interval.
    budget: usize,
    /// Batch parents may spend at most this many of the slice's calls: a
    /// busy channel's batch would otherwise take the whole slice before the
    /// followed walk ran, starve the walk's advance, and re-serve its head
    /// every pass. The rest is the followed walk's floor.
    batch_limit: usize,
    /// Replies calls spent so far, the batch path's included.
    spent: usize,
    /// The `(conversation, parent ts)` the last pass stopped at, or `None`
    /// when it finished the set.
    resume: Option<(String, String)>,
    /// Whether the walk has reached the resume point in this pass.
    started: bool,
    /// The last thread this pass walked, the mark it leaves.
    last: Option<(String, String)>,
    /// Whether the budget ran out before the set did.
    exhausted: bool,
}

/// A thread mark as the store keeps it: `conversation\u{0}parent ts`.
/// Neither part can carry one: a conversation id is alphanumeric and a ts
/// is Slack's own fixed shape.
fn thread_mark_key(conversation: &str, parent_ts: &str) -> String {
    format!("{conversation}\u{0}{parent_ts}")
}

fn parse_thread_mark(mark: &str) -> Option<(String, String)> {
    let (conversation, parent_ts) = mark.split_once('\u{0}')?;
    Some((conversation.to_owned(), parent_ts.to_owned()))
}

/// Whether `key` is strictly after `mark` in the walk's order: by
/// conversation, then by parent ts, both compared as the strings the store
/// and Slack hold.
///
/// **The mark names the last thread the walk completed, and the next pass
/// starts after it.** Resuming ON the mark re-walked the very thread the
/// slice stopped on, so at the default 5 s clock - a slice of three calls
/// with two reserved for the walk - the walk spent its whole floor on that
/// one thread and never advanced: `rows / slice` was really the rows
/// divided by the slice minus the batch share and the resume, and one
/// membership's cycle was unbounded. Skipping the completed thread makes
/// every pass advance at least one new thread.
///
/// A mark whose row was pruned, whose subscription went, or whose
/// conversation left the scope is stepped over the same way: the first key
/// after it is the next thread, not a wedge.
fn thread_key_after(mark: &(String, String), key: &(String, String)) -> bool {
    key > mark
}
/// How many consecutive passes may leave a thread resume mark unreached
/// before the sweep warns and clears it. The at-or-after resume above
/// already moves past a vanished key; this bounds a mark the walk cannot
/// reach for any other reason (a pass that stops before the walk every
/// tick), so the failure is loud and self-healing rather than silent.
const THREAD_RESUME_STALL_PASSES: usize = 5;

/// How long one Web API call gets. The pump waits this long, and every
/// Web API request carries it, so a post that stalls cannot pin its
/// in-flight mark past it. File bodies are not Web API calls and keep
/// their own transfer behaviour.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// How long one `users.conversations` walk is shared. Both sweeps and every
/// tool call that names a conversation read the same directory, and a walk
/// per call is what the audit measured; a minute is long enough for a burst
/// of calls and short enough that a channel joined in the Slack UI appears.
pub const CONVERSATION_TTL: Duration = Duration::from_secs(60);

/// What one sweep did.
#[derive(Debug, Default)]
pub(crate) struct SweepOutcome {
    /// Blocks handed over: one per conversation per subscription that had
    /// news, and one per mention hit.
    pub delivered: usize,
    /// Set when a call was throttled, so the caller backs off rather than
    /// hammering. A 429 is a report, not an error.
    pub rate_limited: Option<Duration>,
}

/// The exclusive read position just below `ts`.
///
/// A thread's cursor is exclusive, so seeding one from a reply would skip
/// that reply - the reply is usually the news that brought the thread in.
/// Seeding it from the parent instead would skip nothing, but a parent can
/// be weeks old, and the idle window reads the cursor: the thread would be
/// dropped before its first walk. One microsecond below the newest reply is
/// both recent and below everything still worth delivering.
/// One instant as the Slack `ts` string the API sends: whole seconds and a
/// microsecond fraction, the fixed width the cursor's string order needs.
fn slack_ts(at: SystemTime) -> String {
    let since = at.duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    format!("{}.{:06}", since.as_secs(), since.subsec_micros())
}

/// The instant `secs` before now, as a Slack `ts`.
fn slack_ts_ago(secs: u64) -> String {
    let now = SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    format!("{}.{:06}", now.as_secs().saturating_sub(secs), now.subsec_micros())
}

/// `ts` moved back by `back`, as a Slack `ts`: the earlier edge of a
/// window that a stored instant alone cannot vouch for. The subtraction
/// saturates at the epoch, which reads as "everything is news" rather
/// than as a wrap.
fn ts_before(ts: &str, back: Duration) -> String {
    let (seconds, micros) = ts.split_once('.').unwrap_or((ts, "0"));
    let seconds: i128 = seconds.parse().unwrap_or(0);
    let micros: i128 = micros.parse().unwrap_or(0);
    let back = i128::from(back.as_secs()) * 1_000_000 + i128::from(back.subsec_micros());
    let moved = (seconds * 1_000_000 + micros - back).max(0);
    format!("{}.{:06}", moved / 1_000_000, moved % 1_000_000)
}

fn just_below(ts: &str) -> String {
    let (seconds, micros) = ts.split_once('.').unwrap_or((ts, "0"));
    let seconds: u64 = seconds.parse().unwrap_or(0);
    let micros: u64 = micros.parse().unwrap_or(0);
    // Borrowing from the seconds on a zero fraction, because the cursor is
    // compared as a string: `150.000000` sorts AFTER `150.0`, the same
    // instant written shorter. **The borrow keeps the cursor's width**: a
    // Slack ts is ten seconds wide, so `1700000000` borrows to
    // `1699999999`, but a test fixture's `100` must not borrow to the
    // shorter `99`, which sorts ABOVE it as a string and would move the
    // read position up instead of down.
    if micros == 0 {
        let width = seconds.to_string().len();
        format!("{:0width$}.{:06}", seconds.saturating_sub(1), 999_999, width = width)
    } else {
        format!("{seconds}.{:06}", micros - 1)
    }
}

/// Whether `ts` is strictly after `watermark`. Timestamps are compared as
/// the strings Slack sent: they carry a microsecond fraction, and parsing
/// one to a number loses it and silently moves the cursor.
fn is_newer(ts: &str, watermark: Option<&str>) -> bool {
    match watermark {
        None => true,
        Some(watermark) => ts > watermark,
    }
}

/// Whether a message carries news the cursor has not passed: the message
/// is newer than the cursor, or it was edited after the cursor. An edit
/// keeps the message's own `ts`, so the ts test alone drops every
/// correction.
fn is_news(message: &SlackHistoryMessage, cursor: Option<&str>) -> bool {
    is_newer(&message.ts, cursor)
        || message.edited.as_deref().is_some_and(|edited| is_newer(edited, cursor))
}

/// The newest cursor value a message owns: its `ts`, or the later ts of
/// its newest edit. A cursor advanced over a handed edit has to clear the
/// edit too, or the next sweep re-offers the message forever and, once
/// the delivery memory lapses, redispatches it.
fn newest_stamp(message: &SlackHistoryMessage) -> &str {
    match message.edited.as_deref() {
        Some(edited) if is_newer(edited, Some(message.ts.as_str())) => edited,
        _ => message.ts.as_str(),
    }
}

#[cfg(test)]
mod is_newer_tests {
    use super::is_newer;

    /// Slack ts strings share the fixed-width seconds prefix, so string
    /// order matches time order only while that holds. The disagreeing
    /// pair pins the comparison as string order: numerically 1700000000.1
    /// equals 1700000000.10, and a numeric compare would call the newer
    /// cursor "not newer" and silently skip real messages.
    #[test]
    fn string_order_survives_trailing_zeros_a_numeric_compare_does_not() {
        assert!(
            is_newer("1700000000.000100", Some("1700000000.0001")),
            "string order, not numeric - these are equal as f64",
        );
        assert!(!is_newer("1700000000.0001", Some("1700000000.000100")));
    }
}

/// What one paged read of `conversations.history` got through: the
/// messages, the calls it spent, and the page cursor to resume from when the
/// pass's budget ran out before the end.
#[derive(Debug)]
struct HistoryWalk {
    messages: Vec<SlackHistoryMessage>,
    pages: usize,
    /// Set when the budget stopped the walk with pages left. The caller
    /// persists it so the next pass resumes at the page the last one could
    /// not reach, instead of re-reading the same leading pages forever.
    resume: Option<String>,
}

/// A paged read's failure: the error, and the pages the read had already
/// spent when it hit it. **The spent pages are still calls** and are
/// charged by the caller, and so is the failed request itself - a 429'd
/// attempt is a call Slack counted - so a failure charges `pages + 1`.
/// Dropping the pages let a page-2 5xx spend two or three calls the meter
/// recorded as one, and the slice admitted several times its allowance on
/// an error episode.
struct FetchFailure {
    error: SlackError,
    pages: usize,
}

/// Every history message after each page boundary, following the cursor, up
/// to `max_pages` calls this pass. One page is `SWEEP_LIMIT` messages, and a
/// sweep that read only the first would advance the watermark past
/// everything it never fetched, losing those messages silently.
///
/// **The calls are charged where they happen.** A read that pages nine
/// times spends nine of the pass's slice, not one: charging per conversation
/// is what let a backlog spend ~54 calls the meter recorded as 2 and answer
/// 429. `start` resumes a read a previous pass's budget stopped.
async fn fetch_history(
    api: &dyn SlackApi,
    workspace: &str,
    channel: &str,
    oldest: Option<&str>,
    max_pages: usize,
    start: Option<&str>,
) -> Result<HistoryWalk, FetchFailure> {
    let mut out = Vec::new();
    let mut cursor: Option<String> = start.map(str::to_owned);
    let mut pages = 0;
    loop {
        let page = match api.history(channel, oldest, None, SWEEP_LIMIT, cursor.as_deref()).await {
            Ok(page) => page,
            Err(error) => return Err(FetchFailure { error, pages }),
        };
        out.extend(page.messages);
        pages += 1;
        match page.next_cursor {
            Some(next) if pages < MAX_HISTORY_PAGES && pages < max_pages => cursor = Some(next),
            // Out of this pass's budget with pages left: hand the cursor
            // back for the next pass rather than a partial read presented as
            // complete.
            Some(next) if pages < MAX_HISTORY_PAGES => {
                return Ok(HistoryWalk { messages: out, pages, resume: Some(next) });
            }
            Some(_) => {
                tracing::warn!(
                    target: "forge_tools::slack",
                    event_name = "slack_history_page_cap",
                    workspace,
                    channel,
                    pages,
                    "conversations.history exceeded the page cap; the channel is longer than \
                     forge reads, so the walk is not treated as complete",
                );
                return Err(FetchFailure {
                    error: SlackError::Truncated {
                        method: "conversations.history".to_owned(),
                        pages,
                    },
                    pages,
                });
            }
            None => return Ok(HistoryWalk { messages: out, pages, resume: None }),
        }
    }
}

/// The conversation's newest page, and only that page. Not [`fetch_history`]:
/// walking back from a cursor would page through the channel's whole past,
/// and this is a window over what is recent rather than a read position.
///
/// A thread's parent stays inside it, which is the only way the sweep can see
/// that a thread has moved - `conversations.history` never returns a reply,
/// and a parent the cursor has moved past is otherwise invisible for good.
///
/// **An edit to a message this page still holds is found here**, and the
/// conversation cursor is the bound on what this route delivers: a message
/// above the cursor is read (here or on the backlog walk), while an edit to
/// a message the cursor has passed is offered only if the message is inside
/// this newest page. That bound, and the delete gap (absent from history at
/// any read position), are documented on [`SlackApi::history`].
async fn fetch_recent(
    api: &dyn SlackApi,
    channel: &str,
) -> Result<Vec<SlackHistoryMessage>, SlackError> {
    Ok(api.history(channel, None, None, SWEEP_LIMIT, None).await?.messages)
}

/// The two ways a thread read starts, as the reply page cursor keys them.
/// A cursor belongs to the mode that stored it: applying a tail read's page
/// to the interval's whole read would begin that read mid-thread, and
/// applying a whole read's page to a tail read would read the thread's whole
/// history on the cheap tick.
const REPLY_MARK_WHOLE: &str = "whole";
const REPLY_MARK_TAIL: &str = "tail";

/// A reply page cursor as the store keeps it: the read mode, then the page.
fn reply_mark(mode: &str, cursor: &str) -> String {
    format!("{mode}\u{1}{cursor}")
}

fn parse_reply_mark(mark: &str) -> Option<(&str, &str)> {
    mark.split_once('\u{1}')
}

/// What one paged read of a thread's replies got through: the messages, the
/// calls it spent, and whether the pass's budget cut it short.
#[derive(Debug)]
struct ReplyWalk {
    messages: Vec<SlackHistoryMessage>,
    pages: usize,
    /// Whether pages were left when the budget ran out. The caller holds the
    /// thread's cursor and retries it on a later pass; a partial read is
    /// never treated as the whole thread.
    incomplete: bool,
    /// The page cursor to resume at when `incomplete`: without it the next
    /// pass re-reads the thread's first page and a thread wider than the
    /// slice never completes.
    resume: Option<String>,
}

/// Every reply in a thread, following the cursor, up to `max_pages` calls
/// this pass. Dedupe is the caller's: Slack repeats the parent on every
/// page, so the caller takes the newest by comparing `ts` rather than by
/// taking the last one it read.
///
/// **Pages are the calls a read spends**, so a long thread's whole read
/// draws its page count from the slice, not a single unit charged per
/// thread.
async fn fetch_replies(
    api: &dyn SlackApi,
    workspace: &str,
    channel: &str,
    ts: &str,
    oldest: Option<&str>,
    max_pages: usize,
    start: Option<&str>,
) -> Result<ReplyWalk, FetchFailure> {
    let mut out = Vec::new();
    let mut cursor: Option<String> = start.map(str::to_owned);
    let mut pages = 0;
    loop {
        let page = match api.replies(channel, ts, oldest, SWEEP_LIMIT, cursor.as_deref()).await {
            Ok(page) => page,
            Err(error) => return Err(FetchFailure { error, pages }),
        };
        out.extend(page.messages);
        pages += 1;
        match page.next_cursor {
            Some(next) if pages < MAX_REPLY_PAGES && pages < max_pages => cursor = Some(next),
            Some(next) if pages < MAX_REPLY_PAGES => {
                return Ok(ReplyWalk {
                    messages: out,
                    pages,
                    incomplete: true,
                    resume: Some(next),
                });
            }
            Some(_) => {
                tracing::warn!(
                    target: "forge_tools::slack",
                    event_name = "slack_thread_page_cap",
                    workspace,
                    channel,
                    parent = %ts,
                    pages,
                    "conversations.replies exceeded the page cap; the thread is longer than \
                     forge reads, so the walk is not treated as complete",
                );
                return Err(FetchFailure {
                    error: SlackError::Truncated {
                        method: "conversations.replies".to_owned(),
                        pages,
                    },
                    pages,
                });
            }
            None => {
                return Ok(ReplyWalk { messages: out, pages, incomplete: false, resume: None });
            }
        }
    }
}

/// Every reply in a thread, the parent first, for a caller reading the thread
/// rather than advancing a cursor. Slack repeats the parent at the top of
/// every page, so the result is deduped by `ts`; the first occurrence wins,
/// which keeps the parent where the contract puts it. `limit` bounds the rows
/// returned, and the walk stops as soon as it has them.
pub async fn read_thread(
    api: &dyn SlackApi,
    channel: &str,
    ts: &str,
    limit: u32,
) -> Result<Vec<SlackHistoryMessage>, SlackError> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let mut out: Vec<SlackHistoryMessage> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut cursor: Option<String> = None;
    let mut pages = 0;
    loop {
        let page = api.replies(channel, ts, None, limit, cursor.as_deref()).await?;
        for message in page.messages {
            if seen.insert(message.ts.clone()) {
                out.push(message);
                if out.len() >= limit as usize {
                    return Ok(out);
                }
            }
        }
        pages += 1;
        match page.next_cursor {
            Some(next) if pages < MAX_REPLY_PAGES => cursor = Some(next),
            Some(_) => {
                tracing::warn!(
                    target: "forge_tools::slack",
                    event_name = "slack_thread_read_page_cap",
                    channel,
                    parent = %ts,
                    pages,
                    "conversations.replies exceeded the page cap; the read is not complete",
                );
                return Err(SlackError::Truncated {
                    method: "conversations.replies".to_owned(),
                    pages,
                });
            }
            None => return Ok(out),
        }
    }
}

/// The parent message of the thread `ts` starts, which is the message a
/// draft's card names. An error is the caller's to draw around: the card
/// names the thread "a thread" rather than inventing a name.
pub async fn thread_parent(
    api: &dyn SlackApi,
    channel: &str,
    ts: &str,
) -> Result<Option<SlackHistoryMessage>, SlackError> {
    let page = api.replies(channel, ts, None, 1, None).await?;
    Ok(page.messages.into_iter().next())
}

/// Which conversations one pass reads. The DM class covers every DM rather
/// than a list, so it costs one history read per DM however many
/// subscriptions exist - which is why it is swept on its own clock, and why
/// a pass reads only what it is for.
#[derive(Clone, Copy)]
pub(crate) enum SweepScope {
    /// The conversations a subscription names, and the mention-pulled ones.
    Conversations,
    /// The conversations only the DM class covers. A DM a subscription also
    /// names is read on the conversation clock rather than twice.
    DirectMessages,
}

impl SweepScope {
    /// The stable name a resume mark and the budget record key on: a name
    /// that moves would strand every persisted position under the old one.
    fn name(self) -> &'static str {
        match self {
            SweepScope::Conversations => "conversations",
            SweepScope::DirectMessages => "dms",
        }
    }
}

/// Whether this pass is for this conversation. `targets` has already said the
/// conversation is watched by someone or holds a followed thread; this
/// narrows that to the clock the sweep is running on. `followed` is the
/// widened half: a thread row keeps its conversation swept after the
/// subscription that anchored it is gone, and a DM-shaped one stays on the DM
/// clock.
fn in_scope(
    subscriptions: &[SlackSubscription],
    conversation: &SlackConversation,
    scope: SweepScope,
    followed: bool,
) -> bool {
    let named = subscriptions.iter().any(|subscription| {
        matches!(
            &subscription.target,
            SlackSubscriptionTarget::Conversation { id, .. } if id == &conversation.id
        )
    });
    let dm = conversation.is_im || conversation.is_mpim;
    match scope {
        SweepScope::Conversations => named || (followed && !dm),
        SweepScope::DirectMessages => {
            dm && !named
                && (followed
                    || subscriptions
                        .iter()
                        .any(|s| matches!(s.target, SlackSubscriptionTarget::DirectMessages)))
        }
    }
}

/// Both passes in one call, the way the pump runs them within a DM interval.
/// The tests drive this, so a test asserts what a sweep does without naming a
/// clock.
#[cfg(test)]
pub(crate) async fn sweep(
    host: &dyn SlackHost,
    api: &dyn SlackApi,
    workspace: &str,
) -> Result<SweepOutcome, SlackError> {
    use forge_primitives::slack::{DEFAULT_DM_POLL_SECONDS, DEFAULT_POLL_SECONDS};
    let conversations =
        sweep_scope(host, api, workspace, SweepScope::Conversations, DEFAULT_POLL_SECONDS).await?;
    let dms =
        sweep_scope(host, api, workspace, SweepScope::DirectMessages, DEFAULT_DM_POLL_SECONDS)
            .await?;
    Ok(SweepOutcome {
        delivered: conversations.delivered + dms.delivered,
        rate_limited: conversations.rate_limited.or(dms.rate_limited),
    })
}

/// Per-conversation context the global thread walk reads for the window's
/// parent -> latest-reply proof. A conversation the window pass did not
/// reach has no proof: its threads are still walked, at a replies call
/// each. **The conversation's class and label do not live here** - a
/// conversation the pass never reached has no context either, and reading
/// the class from this map made a followed thread in an unreached DM walk
/// as a channel.
struct WalkContext {
    latest_replies: HashMap<String, String>,
}

/// One followed thread as the global walk sees it, in `(conversation,
/// parent)` order.
struct WalkThread {
    conversation: String,
    parent_ts: String,
    /// The row's generation as this walk listed it. The page-cursor write
    /// carries it, and a row pruned and re-created mid-walk refuses the
    /// stale cursor instead of inheriting it.
    generation: u64,
    /// The class the listing named this pass, when it named the conversation
    /// at all: `Some(true)` for a DM (`is_im` or `is_mpim`), `Some(false)`
    /// for a channel. A followed conversation the cached listing does not
    /// carry is synthesized with no class, and "no class" is not "channel" -
    /// the conversation may be a DM created since the last directory fill.
    listed_dm_class: Option<bool>,
    /// The class a previous pass learned and wrote on the row. The walk
    /// classifies from `listed_dm_class.or(stored)` and persists a fresh
    /// listing verdict, so a learned class survives the listing's TTL.
    stored_dm_class: Option<bool>,
    /// The label a delivered reply's block carries, from the
    /// conversation's name or its DM partner; empty when the listing named
    /// neither, and the walk falls back to the conversation id.
    label: String,
    owners: Vec<SlackThreadOwner>,
    participants: Vec<SlackThreadOwner>,
    participating: bool,
}

/// One pass over the conversations in `scope`: fetch what is newer than each
/// conversation's watermark, follow the threads of the parents that report
/// replies, and hand every survivor to the host.
pub(crate) async fn sweep_scope(
    host: &dyn SlackHost,
    api: &dyn SlackApi,
    workspace: &str,
    scope: SweepScope,
    poll_seconds: u64,
) -> Result<SweepOutcome, SlackError> {
    let mut calls = SweepCalls::default();
    let outcome = sweep_pass(host, api, workspace, scope, poll_seconds, &mut calls).await;
    let rate_limited = outcome.as_ref().ok().and_then(|outcome| outcome.rate_limited);
    calls.report(workspace, scope, rate_limited);
    outcome
}

/// One pass's body, so [`sweep_scope`] can report what every path spent -
/// the early returns included - through one record.
async fn sweep_pass(
    host: &dyn SlackHost,
    api: &dyn SlackApi,
    workspace: &str,
    scope: SweepScope,
    poll_seconds: u64,
    calls: &mut SweepCalls,
) -> Result<SweepOutcome, SlackError> {
    let subscriptions = host.subscriptions(workspace);
    // A followed thread outlives the subscription that anchored it, so the
    // sweep must still run with no subscriptions at all: its conversations
    // come from the thread rows themselves.
    let followed = host.followed_conversations(workspace);
    if subscriptions.is_empty() && followed.is_empty() {
        return Ok(SweepOutcome { delivered: 0, ..Default::default() });
    }
    let user_id = host.user_id(workspace).unwrap_or_default();
    if user_id.is_empty() {
        // A mentions-only subscription matches on the id, and the thread
        // walk reads participation from it; sweeping without either would
        // miss every own-engagement signal. Fail quiet-but-visible rather
        // than sweep half-blind; the host retries the id in the
        // background.
        tracing::warn!(
            target: "forge_tools::slack",
            event_name = "slack_sweep_without_user_id",
            workspace,
            "slack user id unresolved; the sweep is skipped this tick",
        );
        return Ok(SweepOutcome { delivered: 0, ..Default::default() });
    }

    let mut conversations = match host.list_conversations_cached(api, workspace).await {
        Ok(walk) => {
            // This walk counts its pages as calls: the listing is paged, so a
            // read is not a call even when it lands.
            calls.conversations += walk.pages;
            walk.conversations
        }
        Err(failure) => {
            // **Every page walked, and the attempt when one was made, are
            // spent calls.** The walk hands back the pages it completed
            // before the error, so the record charges `pages + 1` the way
            // the history walk's `FetchFailure` arm does - a 12-page slice
            // that 429s on page 9 is nine calls, not one. A failure that
            // never reached Slack (a lock-wait timeout, a gone subsystem)
            // spent nothing and is charged nothing.
            calls.conversations += failure.pages + usize::from(failure.attempted);
            if let SlackError::RateLimited { retry_after, .. } = failure.error {
                // The pass stops; the pump's backoff reads the window.
                return Ok(SweepOutcome { delivered: 0, rate_limited: Some(retry_after) });
            }
            return Err(failure.error);
        }
    };
    // **The listing's own answers, before any synthetic entry joins them.**
    // A conversation appended below was not named by the directory, so its
    // class is unknown rather than "channel": the walk leaves a thread in an
    // unnamed conversation untouched until a listing names its class. A
    // fresh walk has already cleared the gone verdicts for the conversations
    // it names, whichever caller asked for the walk, so a verdict still
    // standing here means the last fresh walk did not name the conversation
    // - or this call was served from the cache.
    let listed: HashSet<String> = conversations.iter().map(|held| held.id.clone()).collect();
    // A subscription can name a conversation the token's user never joined:
    // a mention pulled us into a public channel, and users.conversations is
    // membership-scoped. Those arrive from the subscription set itself, or
    // the headline mention case dies after its first delivery.
    for subscription in &subscriptions {
        if let SlackSubscriptionTarget::Conversation { id, .. } = &subscription.target
            && !conversations.iter().any(|conversation| &conversation.id == id)
        {
            conversations.push(SlackConversation {
                id: id.clone(),
                name: None,
                is_channel: false,
                is_private: false,
                is_im: false,
                is_mpim: false,
                is_archived: false,
                user: None,
                purpose: None,
                topic: None,
            });
        }
    }
    // A followed thread names its conversation, and that conversation must
    // stay swept after its subscription is gone - a seat that posted into a
    // thread keeps receiving it. Same synthetic shape as the entries above:
    // the directory list cannot be relied on to carry a conversation the
    // token's user has left.
    for id in &followed {
        if !conversations.iter().any(|conversation| &conversation.id == id) {
            conversations.push(SlackConversation {
                id: id.clone(),
                name: None,
                is_channel: false,
                is_private: false,
                is_im: false,
                is_mpim: false,
                is_archived: false,
                user: None,
                purpose: None,
                topic: None,
            });
        }
    }
    // The synthetic entries above carry no name, so they are skipped
    // without a case of their own.
    for subscription in &subscriptions {
        if let SlackSubscriptionTarget::Conversation { id, name: None, .. } = &subscription.target
            && let Some(name) = conversations
                .iter()
                .find(|conversation| &conversation.id == id)
                .and_then(|conversation| conversation.name.as_deref())
            && !name.is_empty()
            && name != id
        {
            host.name_conversation(workspace, id, name);
        }
    }

    // **The walk iterates in id order, the order its thread keys compare
    // in.** The listing is Slack's own order plus the synthetic entries
    // appended and then rotated to the conversation mark; a walk whose
    // order disagrees with the `(conversation, parent)` comparison reads a
    // key before or after the mark that its id says the other way, and a
    // synthetic low-id conversation can be skipped for a whole cycle.
    conversations.sort_by(|left, right| left.id.cmp(&right.id));

    // **A gone verdict outlives the reason it existed unless it is
    // reconciled.** A conversation whose last watcher left (an unsubscribe,
    // or a followed thread pruned) is never named by the listing again, so
    // the verdict could never clear there and the set would grow with every
    // subscribe/unsubscribe cycle. The set is in memory, so one pass is
    // enough; no store write rides this.
    if matches!(scope, SweepScope::Conversations) {
        let watched: HashSet<String> = conversations
            .iter()
            .filter(|conversation| {
                targets(&subscriptions, conversation)
                    || followed.iter().any(|id| id == &conversation.id)
            })
            .map(|conversation| conversation.id.clone())
            .collect();
        host.retain_conversation_gone(workspace, &watched);
    }

    let mut delivered = 0;
    // A throttled thread arms the pump's backoff without ending the sweep;
    // every other step's early return carries its own.
    let mut rate_limited: Option<Duration> = None;
    // The conversation this pass stopped on: the first one it could not read,
    // a throttle or the history slice. The mark is written from this one
    // place, so an arm cannot return without leaving the place it stopped.
    let mut stopped_at: Option<String> = None;
    let mut own = OwnIdentity { id: &user_id, name: None, asked: false };

    // **A throttled pass resumes where it stopped, never at the head of the
    // listing.** A stable call order under a fixed budget serves the same
    // prefix every pass and starves the tail, which is what #3191 measured:
    // the mark names the conversation the last pass aborted on, so this pass
    // starts there and the conversations already served wait for the wrap.
    //
    // **A mark that cannot be read sweeps from the head for this pass.** The
    // failure is reported once per process - a store that cannot answer
    // would otherwise report itself every pass - and the mark is left
    // untouched: the write below skips a failed read, so this pass's stop
    // does not overwrite a position it could not see.
    let mut conversation_mark_read_failed = false;
    let mut stored_conversation_mark: Option<String> = None;
    let resume = match host.sweep_resume(workspace, scope.name()) {
        Ok(mark) => {
            stored_conversation_mark = mark.clone();
            mark
        }
        Err(error) => {
            conversation_mark_read_failed = true;
            if host.first_sweep_mark_failure(workspace, scope.name(), "conversation-read") {
                tracing::debug!(
                    target: "forge_tools::slack::budget",
                    event_name = "slack_sweep_mark_failed",
                    workspace,
                    scope = scope.name(),
                    kind = "conversation-read",
                    %error,
                    "reading the sweep marker failed; the pass sweeps the listing it has",
                );
            }
            None
        }
    };
    if let Some(resume) = &resume
        && let Some(at) = conversations.iter().position(|conversation| &conversation.id == resume)
    {
        conversations.rotate_left(at);
    }

    // The followed-thread walk's slice: its own clock, resumed where the last
    // pass stopped, spending at most this pass's share of the replies
    // allowance. A mark that is absent means the last pass finished the set.
    let mut thread_mark_read_failed = false;
    let mut stored_thread_mark: Option<String> = None;
    let thread_resume = match host.thread_resume(workspace, scope.name()) {
        Ok(mark) => {
            stored_thread_mark = mark.clone();
            mark
        }
        Err(error) => {
            thread_mark_read_failed = true;
            if host.first_sweep_mark_failure(workspace, scope.name(), "thread-read") {
                tracing::debug!(
                    target: "forge_tools::slack::budget",
                    event_name = "slack_sweep_mark_failed",
                    workspace,
                    scope = scope.name(),
                    kind = "thread-read",
                    %error,
                    "reading the followed-thread marker failed; the walk sweeps the set it has",
                );
            }
            None
        }
    };
    let slice = thread_walk_budget(poll_seconds, scope);
    // **The walk's floor is two calls, not one.** The batch parents take the
    // rest, and a busy channel's pass cannot take the walk's turn. One was
    // not enough at the default 5 s clock: with a slice of three the walk
    // got a single call, and with the resume now starting after the last
    // completed thread, a steady batch left the walk exactly one new thread
    // a pass - enough to advance, but two is the reserve that keeps the
    // `rows / (slice - batch share - resume)` cycle from stretching when a
    // pass also must retry a partial read. A slice of one (a sub-second
    // clock) degenerates to batch_limit 0: every batch parent is anchored
    // for the walk instead of read inline.
    let mut thread_walk = ThreadWalk {
        budget: slice,
        batch_limit: thread_walk_batch_limit(slice),
        spent: 0,
        resume: thread_resume.as_deref().and_then(parse_thread_mark),
        started: thread_resume.is_none(),
        last: None,
        exhausted: false,
    };
    // The history slice paces the listing: every conversation's window read
    // and cursor walk spends from it, and a pass that runs out stops at the
    // conversation it could not read. At the default 5 s this is three
    // conversations a pass - twelve passes a minute, inside Tier 3's 50+ -
    // although the named conversations a workspace holds usually fit in one.
    let history_slice = history_budget(poll_seconds, scope);
    let mut history_spent = 0usize;
    calls.replies_share_per_min = replies_share(scope);
    calls.thread_slice_budget = slice;
    calls.history_slice_budget = history_slice;
    calls.conversation_resume.clone_from(&resume);
    calls.thread_resume.clone_from(&thread_resume);

    // **The DM scope's previous pass start is durable.** A first-seen DM is
    // seeded from the earlier edge of that instant and the class
    // subscription's `created_at` (the baseline below has the arithmetic): a
    // conversation created while forge was down has its opening after it and
    // the opening is news, while one that existed before it has no backlog
    // worth replaying. `now` minus the poll interval is not the previous
    // pass - after a downtime longer than the interval it lands inside the
    // outage and skips the DM's opening - and a process-local clock is empty
    // on every restart.
    let pass_start = if matches!(scope, SweepScope::DirectMessages) {
        let previous = match host.sweep_instant(workspace, scope.name()) {
            Ok(previous) => previous,
            Err(error) => {
                if host.first_sweep_mark_failure(workspace, scope.name(), "instant-read") {
                    tracing::debug!(
                        target: "forge_tools::slack::budget",
                        event_name = "slack_sweep_mark_failed",
                        workspace,
                        scope = scope.name(),
                        kind = "instant-read",
                        %error,
                        "reading the pass instant failed; the first-sight seed falls back to the \
                         poll interval",
                    );
                }
                None
            }
        };
        let now = slack_ts(SystemTime::now());
        if let Err(error) = host.set_sweep_instant(workspace, scope.name(), &now)
            && host.first_sweep_mark_failure(workspace, scope.name(), "instant-write")
        {
            tracing::debug!(
                target: "forge_tools::slack::budget",
                event_name = "slack_sweep_mark_failed",
                workspace,
                scope = scope.name(),
                kind = "instant-write",
                %error,
                "writing the pass instant failed; the next first-sight seed uses this pass's clock",
            );
        }
        previous.unwrap_or_else(|| slack_ts_ago(poll_seconds))
    } else {
        slack_ts_ago(poll_seconds)
    };

    // Per-conversation context the global thread walk reads, filled by the
    // conversation pass below.
    let mut walk_contexts: HashMap<String, WalkContext> = HashMap::new();
    // Which (conversation, project, team_role, ts) pairs a conversation
    // block already carried to a seat, so the global thread walk does not
    // hand the same reply to the same seat twice.
    let mut handed: HashSet<(String, String, Option<String>, String)> = HashSet::new();

    for conversation in &conversations {
        let holds_thread = followed.iter().any(|id| id == &conversation.id);
        if !(targets(&subscriptions, conversation) || holds_thread)
            || !in_scope(&subscriptions, conversation, scope, holds_thread)
        {
            continue;
        }
        // **A DM is participation-agnostic.** Ved's rule for DMs is every
        // message, unlike channels where thread participation is the gate: a
        // 1:1 thread the other person starts and replies in must land, and
        // the DM subscriber is the destination. The conversation type is
        // already here, so both the batch's replies and the thread walk
        // below bypass the participation gate on it.
        let dm_class = conversation.is_im || conversation.is_mpim;
        // **A conversation the directory has stopped naming is not retried
        // forever.** A subscribed id stays (the subscription is the user's),
        // but once Slack answers `channel_not_found` for it the read is
        // skipped until a fresh directory walk names it or a new watch is
        // created for it (the two releases; the host clears on a fresh walk
        // and both watch paths clear). The workspace glyph is the pass's own
        // outcome, never one conversation's: a left channel must not mark
        // every other conversation's delivery down.
        if host.conversation_gone(workspace, &conversation.id) {
            // The idle prune still runs: a followed thread in a conversation
            // that can never be read must expire with the rest.
            let _ = host.followed_threads(workspace, &conversation.id);
            continue;
        }
        // A message can reach history before the post call returns and its
        // ts is ledgered. Skipping the conversation for this tick, and not
        // moving its cursor, is what keeps that window from delivering a
        // self-post. Marks are keyed by the conversation a post resolved
        // to, so the id answers first; the name and the DM partner cover a
        // post whose listing failed and fell back to the request address.
        let in_flight = host.post_in_flight(workspace, &conversation.id).or_else(|| {
            conversation.name.as_deref().and_then(|name| host.post_in_flight(workspace, name))
        });
        let in_flight = in_flight.or_else(|| {
            conversation.user.as_deref().and_then(|user| host.post_in_flight(workspace, user))
        });
        if let Some(age) = in_flight {
            tracing::debug!(
                target: "forge_tools::slack",
                event_name = "slack_post_in_flight",
                workspace,
                conversation = %conversation.id,
                age_ms = age.as_millis(),
                "a post is in flight; skipping this conversation this tick",
            );
            continue;
        }
        let mut watermark = match host.watermark(workspace, &conversation.id) {
            Ok(watermark) => watermark,
            Err(error) => {
                // "Could not read the cursor" is not "never swept": sweeping
                // from the beginning would deliver the channel's whole
                // history as new. Skip it for this tick.
                tracing::warn!(
                    target: "forge_tools::slack",
                    event_name = "slack_watermark_read_failed",
                    workspace,
                    conversation = %conversation.id,
                    %error,
                    "reading the slack watermark failed; skipping the conversation this tick",
                );
                continue;
            }
        };
        // **A conversation only thread rows hold keeps no conversation
        // cursor.** Unsubscribe clears it on purpose so a later subscriber
        // seeds `now`; a cursor left standing - an ephemeral thread's
        // subscription gone at a restart, a raced clear - would make every
        // tick page the whole gap from it, and past the history cap wedge
        // the sweep for good. Clearing it here also means this tick
        // baselines, and the thread walk below runs on its own cursor.
        let subscribed_here = targets(&subscriptions, conversation);
        if !subscribed_here && watermark.is_some() {
            host.clear_watermark(workspace, &conversation.id);
            watermark = None;
        }

        if history_spent >= history_slice {
            stopped_at = Some(conversation.id.clone());
            calls.deferred = true;
            break;
        }
        let window = match fetch_recent(api, &conversation.id).await {
            Ok(window) => {
                history_spent += 1;
                calls.history += 1;
                window
            }
            Err(SlackError::RateLimited { retry_after, .. }) => {
                // **A throttled window read is still a spent call** (see
                // FetchFailure): Slack counted the attempt, so the budget
                // record carries it like the cursor walk's and the replies
                // arms' failures do. The slice needs no charge here because
                // the pass stops: nothing later consults it.
                calls.history += 1;
                // The pass stops here; the conversations behind this one were
                // not read, so the next pass resumes at this conversation
                // rather than at the head of the listing.
                stopped_at = Some(conversation.id.clone());
                rate_limited = Some(retry_after);
                break;
            }
            // One conversation's failure is not the workspace's: the
            // sweep continues with the conversations after it. The cursor
            // stays where it was, so nothing is skipped.
            Err(error) => {
                // **A failed attempt is a spent call.** Slack counted it,
                // so the slice and the record must too: without this an
                // error episode makes every pass try the whole listing and
                // the slice never fires.
                history_spent += 1;
                calls.history += 1;
                let gone = matches!(&error, SlackError::Api { error: api_error, .. }
                    if api_error == "channel_not_found" || api_error == "invalid_channel_id");
                // **A listed DM whose history answers channel_not_found (or
                // invalid_channel_id) is skipped, and the rule is the
                // ERROR, not the identity.** The code cannot tell which
                // conversation this is - the retained log shows a listed DM
                // answering it on every pass, but nothing establishes which
                // one - and a user token cannot read such a conversation
                // either way. It earns no glyph and no per-conversation
                // verdict: Slack lists that DM, so a verdict keyed on the
                // listing would be cleared and retried every pass.
                if gone && (conversation.is_im || conversation.is_mpim) {
                    tracing::info!(
                        target: "forge_tools::slack",
                        workspace,
                        conversation = %conversation.id,
                        %error,
                        "slack withholds this DM's history from user tokens; skipping it every tick",
                    );
                    // The listing is the only idle prune a followed thread
                    // gets, and this conversation is not walked past this
                    // point: without it a participant row here never ages out.
                    let _ = host.followed_threads(workspace, &conversation.id);
                    continue;
                }
                // **A gone channel is recorded per conversation.** The
                // subscription stays, but every later pass skips the read
                // until a fresh directory walk names the conversation or a
                // new watch is created for it; the glyph is the pass's
                // outcome and must not follow this one conversation.
                if gone {
                    if !host.conversation_gone(workspace, &conversation.id) {
                        tracing::info!(
                            target: "forge_tools::slack",
                            event_name = "slack_conversation_gone",
                            workspace,
                            conversation = %conversation.id,
                            %error,
                            "a watched conversation is gone from Slack; its read is skipped until \
                             a fresh directory walk names it or a new watch is created for it",
                        );
                    }
                    host.set_conversation_gone(workspace, &conversation.id, true);
                    let _ = host.followed_threads(workspace, &conversation.id);
                    continue;
                }
                // Once per process, then at debug: an error episode would
                // otherwise re-warn per conversation per pass. The kind is
                // distinct from the store-mark reads so neither consumes the
                // other's warn.
                if host.first_sweep_mark_failure(workspace, scope.name(), "window-read-failed") {
                    tracing::warn!(
                        target: "forge_tools::slack",
                        event_name = "slack_window_read_failed",
                        workspace,
                        conversation = %conversation.id,
                        %error,
                        "reading a conversation's history failed; skipping it this tick",
                    );
                } else {
                    tracing::debug!(
                        target: "forge_tools::slack::budget",
                        event_name = "slack_window_read_failed",
                        workspace,
                        conversation = %conversation.id,
                        %error,
                        "reading a conversation's history still fails; skipping it this tick",
                    );
                }
                // Same as the DM arm: prune on the way out, or a followed
                // thread in a channel that can never be read never expires.
                let _ = host.followed_threads(workspace, &conversation.id);
                continue;
            }
        };

        // The DM class covers conversations that cannot be pre-seeded per
        // id, so first sight baselines instead of replaying: the newest
        // message the window holds becomes the cursor and the back catalogue
        // is not new. Read before the walk below, which would otherwise page
        // a DM's whole history to find the same ts. Logged, because the same
        // shape hides a named conversation whose subscribe-time cursor write
        // failed - a swallowed backlog. That is still the right direction:
        // refusing to sweep would deliver nothing forever, and replaying the
        // backlog would spam every session watching it.
        let mut baselined = watermark.is_none();
        if subscribed_here
            && baselined
            && let Some(newest) = window.iter().map(|message| message.ts.as_str()).max()
        {
            // **A first-seen DM starts at the class's own reach, not the
            // newest message.** Baselining at the newest marks a brand-new
            // DM's opening messages read - the very news that brought it in -
            // and after downtime the whole of a conversation created while
            // forge was down. The seed is the later of the class
            // subscription's `created_at` and the earlier edge below, the
            // latter anchored on the previous pass start read from the
            // durable sweep mark rather than derived from the poll interval:
            // a subscription older than the last pass has no backlog worth
            // replaying, and a fresh one's messages are.
            // **The seed is the earlier edge of what the listing and the
            // slice cycle cannot say.** The directory is a shared cache, so
            // the pass before this one may have used a listing filled up to
            // [`CONVERSATION_TTL`] earlier, and a DM created between that
            // fill and that pass was not named by it. And the DM scope reads
            // its conversations in a slice, so a DM named by the listing can
            // wait a whole cycle of passes before its turn comes: a
            // conversation first reached several passes after its creation
            // has an opening older than the previous pass start. Seeding
            // just below that instant marks the opening read, so the seed
            // moves back by the listing TTL, the clock interval and the
            // worst-case cycle (`dm_count` conversations at `history_slice`
            // a pass). The window read bounds the replay, and the own-post
            // ledger absorbs the overlap. The named-path seed keeps the
            // newest message, because a named backlog is not news.
            let named_here = subscriptions.iter().any(|subscription| {
                matches!(
                    &subscription.target,
                    SlackSubscriptionTarget::Conversation { id, .. } if id == &conversation.id
                )
            });
            let (seed, first_sight) = if dm_class && !named_here {
                let created = subscriptions
                    .iter()
                    .filter(|subscription| {
                        matches!(subscription.target, SlackSubscriptionTarget::DirectMessages)
                    })
                    .map(|subscription| slack_ts(subscription.created_at))
                    .min();
                // The DM scope's worst-case cycle: how long a conversation
                // named by the listing can wait for its turn at one window
                // read per pass.
                let dm_count = conversations
                    .iter()
                    .filter(|conversation| conversation.is_im || conversation.is_mpim)
                    .count();
                let passes = dm_count.div_ceil(history_slice.max(1));
                let cycle = Duration::from_secs(
                    poll_seconds.saturating_mul(u64::try_from(passes).unwrap_or(u64::MAX)),
                );
                // Saturating: the clock is a config value, and a clock wide
                // enough to overflow the reach must widen the reach, not
                // panic the pass.
                let reach = ts_before(
                    &pass_start,
                    CONVERSATION_TTL
                        .saturating_add(Duration::from_secs(poll_seconds))
                        .saturating_add(cycle),
                );
                let seed = match created {
                    Some(created) if is_newer(&created, Some(&reach)) => just_below(&created),
                    _ => just_below(&reach),
                };
                (seed, true)
            } else {
                (newest.to_owned(), false)
            };
            tracing::info!(
                target: "forge_tools::slack",
                workspace,
                conversation = %conversation.id,
                cursor = %seed,
                first_sight,
                "no cursor for this conversation; baselining at its start",
            );
            host.set_watermark(workspace, &conversation.id, &seed);
            // **A baseline clears any stored history page.** The cursor
            // belonged to a walk under a previous subscription (or a
            // pre-restart state); resuming at its page would skip every
            // page before it in the conversation just baselined.
            if let Err(error) = host.set_history_resume(workspace, &conversation.id, None)
                && host.first_sweep_mark_failure(workspace, scope.name(), "history-write")
            {
                tracing::debug!(
                    target: "forge_tools::slack::budget",
                    event_name = "slack_sweep_mark_failed",
                    workspace,
                    scope = scope.name(),
                    kind = "history-write",
                    conversation = %conversation.id,
                    %error,
                    "clearing a stale history page cursor at baseline failed",
                );
            }
            // The local read position moves with the store's, or the batch
            // below filters against "never swept" and hands the back
            // catalogue over as new.
            watermark = Some(seed);
            // The DM class's seed is a read position, not a proof of quiet:
            // the messages after it are read below. The named path's newest
            // seed says its past is not news.
            baselined = !first_sight;
        }

        // The window reaches back past the cursor on the common tick, so it
        // IS everything new. When it does not - more arrived between two
        // sweeps than one page holds - the rest is behind it, and only the
        // cursor walk reaches that. That walk starts at the cursor and ends
        // on the very page the window just returned, so the overlap is
        // deliberate: the window is a view, not a read position.
        //
        // A baselined conversation reads no history at all: its past is not
        // news. Its followed threads are walked below regardless, because
        // their cursor is their own and the channel's missing one says
        // nothing about them.
        let reaches_back =
            window.last().is_some_and(|oldest| !is_newer(&oldest.ts, watermark.as_deref()));
        // Set when this conversation's history walk ran out of the pass's
        // slice with pages left: the partial read is delivered, the cursor
        // holds, and the pass stops after this conversation. The page cursor
        // is persisted at the end, once the hand-off's outcome is known.
        let mut history_incomplete = false;
        let mut history_resume_pending: Option<String> = None;
        // Set when a resumed backlog completed this pass: the page cursor is
        // cleared only after the batch's hand-off, so a failed delivery
        // leaves it for the retry to resume at.
        let mut history_clear_pending = false;
        let history = if baselined {
            Vec::new()
        } else if reaches_back {
            window.clone()
        } else {
            // **The window read may have spent the slice's last call.** The
            // cursor walk waits for the next pass rather than taking one
            // past the allowance; stopping here is the same deferral a
            // spent slice takes before the window read.
            let remaining = history_slice.saturating_sub(history_spent);
            if remaining == 0 {
                stopped_at = Some(conversation.id.clone());
                calls.deferred = true;
                break;
            }
            // **A history walk the slice cut short resumes at its page.** The
            // cursor is persisted per conversation, so the next pass reads
            // what was behind it instead of re-reading the same leading page
            // and restarting the backlog every pass. The remaining slice is
            // passed in as the read's page allowance, and the pages it spends
            // are charged to that slice.
            let resume_page = match host.history_resume(workspace, &conversation.id) {
                Ok(resume) => resume,
                Err(error) => {
                    if host.first_sweep_mark_failure(workspace, scope.name(), "history-read") {
                        tracing::debug!(
                            target: "forge_tools::slack::budget",
                            event_name = "slack_sweep_mark_failed",
                            workspace,
                            scope = scope.name(),
                            kind = "history-read",
                            conversation = %conversation.id,
                            %error,
                            "reading a history page cursor failed; the walk starts at the first \
                             page",
                        );
                    }
                    None
                }
            };
            match fetch_history(
                api,
                workspace,
                &conversation.id,
                watermark.as_deref(),
                remaining,
                resume_page.as_deref(),
            )
            .await
            {
                Ok(walk) => {
                    history_spent += walk.pages;
                    calls.history += walk.pages;
                    if let Some(resume) = walk.resume.as_deref() {
                        // **The page cursor is persisted only once the batch
                        // is handed over.** Writing it here advanced past
                        // pages whose messages then failed delivery: the
                        // next pass resumed beyond them and they were lost.
                        // The write happens after the delivery outcome is
                        // known, at the end of this conversation.
                        history_resume_pending = Some(resume.to_owned());
                        history_incomplete = true;
                    }
                    // **The clear belongs to a COMPLETED walk, and it waits
                    // for the hand-off.** Clearing it here - before the
                    // batch was handed over - meant a failed delivery left
                    // no cursor to resume at. The write happens at the end
                    // of the conversation, after the delivery outcome.
                    if walk.resume.is_none() && resume_page.is_some() {
                        history_clear_pending = true;
                    }
                    walk.messages
                }
                Err(failure) => {
                    // **A failed read still spent its pages** (see
                    // FetchFailure), and the failed attempt is itself a call.
                    let spent = failure.pages + 1;
                    history_spent += spent;
                    calls.history += spent;
                    let error = failure.error;
                    if let SlackError::RateLimited { retry_after, .. } = error {
                        stopped_at = Some(conversation.id.clone());
                        rate_limited = Some(retry_after);
                        break;
                    }
                    // Once per process, then at debug; the kind is distinct
                    // from the store-mark reads so neither consumes the
                    // other's warn.
                    if host.first_sweep_mark_failure(workspace, scope.name(), "history-walk-failed")
                    {
                        tracing::warn!(
                            target: "forge_tools::slack",
                            event_name = "slack_cursor_read_failed",
                            workspace,
                            conversation = %conversation.id,
                            %error,
                            "reading a conversation's history failed; skipping it this tick",
                        );
                    } else {
                        tracing::debug!(
                            target: "forge_tools::slack::budget",
                            event_name = "slack_cursor_read_failed",
                            workspace,
                            conversation = %conversation.id,
                            %error,
                            "reading a conversation's history still fails; skipping it this tick",
                        );
                    }
                    // Same as the window arm: prune on the way out, or a
                    // followed thread in a channel that can never be read
                    // never expires.
                    let _ = host.followed_threads(workspace, &conversation.id);
                    continue;
                }
            }
        };
        // What the window says about each parent's thread. A parent missing
        // from it has aged out, and only the thread's own walk reaches it.
        let latest_replies: HashMap<&str, &str> = window
            .iter()
            .filter_map(|message| Some((message.ts.as_str(), message.latest_reply.as_deref()?)))
            .collect();

        // A thread is tracked as soon as the window shows it has replies,
        // whoever wrote the parent. Anchoring on delivery alone would miss
        // every thread that had none when its parent went past: the parent is
        // read once, and the reply that arrives minutes later never brings it
        // back. Whether the user is IN the thread is a separate question,
        // asked of the replies the walk fetches. A baselined conversation
        // anchors nothing: its past is not news, and the threads it already
        // holds are walked below.
        if !baselined {
            for message in window.iter().filter(|message| is_thread_parent(message)) {
                let anchor = match message.latest_reply.as_deref() {
                    Some(latest) => just_below(latest),
                    None => message.ts.clone(),
                };
                // A new thread's seed never falls below the conversation cursor:
                // its newest reply can predate a new subscription. The walk filters
                // by ts alone, so a correction to a reply already behind that
                // cursor is not re-offered on the first follow.
                let since = match watermark.as_deref() {
                    Some(cursor) if is_newer(cursor, Some(anchor.as_str())) => cursor.to_owned(),
                    _ => anchor,
                };
                for subscription in subscriptions
                    .iter()
                    .filter(|subscription| owns_threads(subscription, conversation))
                {
                    host.follow_thread_anchored(
                        workspace,
                        &conversation.id,
                        &message.ts,
                        thread_anchor(subscription),
                        &since,
                    );
                }
            }
        }

        let mut seen: HashSet<String> = HashSet::new();
        let mut batch: Vec<SlackHistoryMessage> = history
            .into_iter()
            .filter(|message| {
                is_news(message, watermark.as_deref()) && seen.insert(message.ts.clone())
            })
            .collect();

        // Thread replies never appear in `conversations.history`, so a
        // parent that reports replies is the only way to reach them.
        let parents: Vec<String> = batch
            .iter()
            .filter(|message| is_thread_parent(message))
            .map(|message| message.ts.clone())
            .collect();
        // **A parent the batch could not read is anchored before the
        // watermark moves past it.** The window anchor above only reaches
        // parents in the newest 200 - a parent from the cursor walk is
        // outside it - so without a thread row of its own its replies are
        // lost for good once the conversation cursor advances. The row's
        // first walk reads the thread whole, so they arrive on the thread
        // clock instead.
        //
        // **The seed is the conversation's read position, not the newest
        // reply.** These are the replies the batch did NOT read, so
        // everything after the cursor is unread - including the user's own
        // earlier reply between the cursor and `latest_reply`, which seeding
        // at `latest_reply` skipped forever. The thread walk's durable
        // per-destination high-water absorbs anything the conversation block
        // already handed over.
        let anchor = |parent: &str| {
            let since = watermark.clone().unwrap_or_else(|| parent.to_owned());
            for subscription in
                subscriptions.iter().filter(|subscription| owns_threads(subscription, conversation))
            {
                host.follow_thread_anchored(
                    workspace,
                    &conversation.id,
                    parent,
                    thread_anchor(subscription),
                    &since,
                );
            }
        };
        // The parents whose replies this block read through, so their
        // newest delivered reply may be recorded as the owner's high-water.
        let mut read_whole: HashSet<String> = HashSet::new();
        // **Every correction each read-through thread holds**, per parent,
        // as `(reply ts, edit stamp)`. The edit watermark's advance proves
        // this SET per destination (#3230): the handed set alone cannot say
        // what a destination the batch did not reach missed.
        let mut thread_corrections: HashMap<String, Vec<(String, String)>> = HashMap::new();
        for (index, parent) in parents.iter().enumerate() {
            // The batch path's replies reads share the pass's allowance with
            // the followed-thread walk, but only up to its own limit: the
            // walk keeps a floor of the slice, so a busy channel's batch
            // cannot take the walk's turn and serve its head every pass. The
            // allowance is in CALLS, so a parent's remaining pages are passed
            // into the read rather than one unit charged per parent.
            let remaining = thread_walk.batch_limit.saturating_sub(thread_walk.spent);
            if remaining == 0 {
                // **Every parent the batch did not read is anchored**, not
                // only the one the slice stopped on: the ones behind it were
                // never reached, and the watermark is about to move past
                // them all.
                for parent in &parents[index..] {
                    anchor(parent);
                }
                calls.deferred = true;
                break;
            }
            let walk = match fetch_replies(
                api,
                workspace,
                &conversation.id,
                parent,
                None,
                remaining,
                None,
            )
            .await
            {
                Ok(walk) => {
                    calls.replies += walk.pages;
                    thread_walk.spent += walk.pages;
                    walk
                }
                // One conversation's failure is not the workspace's: the
                // sweep continues with the conversations after it.
                Err(failure) => {
                    // **A failed read still spent its pages** (see
                    // FetchFailure), and the failed attempt is itself a call:
                    // the batch's share of the slice must cover both, or an
                    // error episode reads every parent.
                    let spent = failure.pages + 1;
                    thread_walk.spent += spent;
                    calls.replies += spent;
                    let error = failure.error;
                    if let SlackError::RateLimited { retry_after, .. } = error {
                        stopped_at = Some(conversation.id.clone());
                        rate_limited = Some(retry_after);
                        break;
                    }
                    // Once per process, then at debug.
                    if host.first_sweep_mark_failure(
                        workspace,
                        scope.name(),
                        "batch-replies-read-failed",
                    ) {
                        tracing::warn!(
                            target: "forge_tools::slack",
                            event_name = "slack_batch_replies_read_failed",
                            workspace,
                            conversation = %conversation.id,
                            parent = %parent,
                            %error,
                            "reading a thread's replies failed; skipping them this tick",
                        );
                    } else {
                        tracing::debug!(
                            target: "forge_tools::slack::budget",
                            event_name = "slack_batch_replies_read_failed",
                            workspace,
                            conversation = %conversation.id,
                            parent = %parent,
                            %error,
                            "reading a thread's replies still fails; skipping them this tick",
                        );
                    }
                    anchor(parent);
                    continue;
                }
            };
            if walk.incomplete {
                // The slice ran out inside this thread: the partial read is
                // not handed over, and this parent and every one behind it
                // are anchored so the thread walk's first read delivers them.
                for parent in &parents[index..] {
                    anchor(parent);
                }
                calls.deferred = true;
                break;
            }
            let replies = walk.messages;
            // The same rule the walk applies, and the same DM bypass: a
            // channel thread the user is not in is not theirs to read, but
            // every DM-thread reply is, whoever started it.
            if !dm_class && !participating(&replies, &user_id) {
                continue;
            }
            // **The thread was read through**: this block carries every
            // reply the batch can reach, so recording its newest delivered
            // reply as the owner's high-water filters nothing still owed.
            read_whole.insert(parent.clone());
            thread_corrections.insert(
                parent.clone(),
                replies
                    .iter()
                    // The parent is not one of its own thread's corrections:
                    // the walk never hands it as a reply, and the block's
                    // handed set can never cover it.
                    .filter(|reply| reply.ts != parent.as_str())
                    .filter_map(|reply| {
                        reply.edited.as_ref().map(|edited| (reply.ts.clone(), edited.clone()))
                    })
                    .collect(),
            );
            for reply in replies {
                if is_news(&reply, watermark.as_deref()) && seen.insert(reply.ts.clone()) {
                    batch.push(reply);
                }
            }
        }

        // **A pass already stopping spends no author lookup.** A 429 in the
        // batch path means this conversation's block is not going out, and
        // resolving its authors would spend users.info on a pass that stops
        // before delivery.
        if stopped_at.is_some() {
            break;
        }
        // What each author in this conversation is called, the walk's
        // replies included; the map is per conversation.
        let mut names: HashMap<String, Option<String>> = HashMap::new();
        for message in &batch {
            match author_of(host, api, workspace, message, &mut names, &mut own, calls).await {
                Ok(_) => {}
                Err(SlackError::RateLimited { retry_after, .. }) => {
                    // The author resolution is a `users.info` call in the
                    // same pass; the conversation it was reading is where the
                    // pass stopped, and the next pass resumes there rather
                    // than at the head of the listing.
                    stopped_at = Some(conversation.id.clone());
                    rate_limited =
                        Some(rate_limited.map_or(retry_after, |held| held.max(retry_after)));
                    break;
                }
                Err(error) => return Err(error),
            }
        }
        if stopped_at.is_some() {
            break;
        }

        let label =
            conversation.name.clone().or_else(|| conversation.user.clone()).unwrap_or_default();
        walk_contexts.insert(
            conversation.id.clone(),
            WalkContext {
                latest_replies: latest_replies
                    .iter()
                    .map(|(parent, latest)| ((*parent).to_owned(), (*latest).to_owned()))
                    .collect(),
            },
        );
        // The ledger refuses an own post for the session that posted it
        // alone, so the read is per (ts, owner) rather than one set shared by
        // the block: a post one subscriber made still reaches the others.
        let own_post = |ts: &str, owner: &SlackThreadOwner| {
            host.own_post_by(workspace, &conversation.id, ts, owner)
        };
        // One block per subscription that wants this conversation's news:
        // an orchestrator and a thread watching one channel are two destinations,
        // and one shared block would starve whichever sorted second. No
        // subscription wants anything here means nothing is delivered at
        // all - never an empty block.
        let mut all_handed = true;
        // The thread watermark has to clear edits this batch hands over, or
        // the thread walk's next whole read offers the same correction again.
        let mut handed_edits: HandedEdits = HashMap::new();
        // The global `handed` set (declared before the pass) records which
        // (conversation, project, team_role, ts) pairs a block already
        // carried to a seat, so the thread walk does not hand the same
        // reply to the same seat twice.
        for subscription in &subscriptions {
            let wanted: Vec<&SlackHistoryMessage> = batch
                .iter()
                .filter(|message| {
                    matches(
                        subscription,
                        conversation,
                        &message.text,
                        &message.ts,
                        &user_id,
                        &own_post,
                    )
                })
                .collect();
            if wanted.is_empty() {
                continue;
            }
            let messages: Vec<SlackMessage> = wanted
                .iter()
                .map(|message| SlackMessage {
                    workspace: workspace.to_owned(),
                    conversation: conversation.id.clone(),
                    conversation_label: label.clone(),
                    ts: message.ts.clone(),
                    thread_ts: message.thread_ts.clone(),
                    user: message.user.clone(),
                    author: message
                        .user
                        .as_deref()
                        .and_then(|user| names.get(user).cloned().flatten()),
                    text: message.text.clone(),
                    parent_user_id: message.parent_user_id.clone(),
                    latest_reply: message.latest_reply.clone(),
                    edited: message.edited.clone(),
                    files: message.files.clone(),
                    deleted: false,
                    reaction: None,
                })
                .collect();
            // **A claim by another hand-off is not a delivery.** This call
            // may have dispatched part of the block; only the messages it
            // dispatched are this call's to record, and any held by another
            // in-flight hand-off hold the cursor.
            // The pass's matched subscription decides the class, snapshotted
            // here: a watch-mode flip after this point cannot change what the
            // block carried. **The block must also have read every thread it
            // carries a reply from.** A broadcast ("also send to channel")
            // reply arrives in history while its parent's replies may have
            // been deferred or skipped, so the block hands one reply of a
            // thread it did not read through; a claim stamped for that block
            // would sit above the replies the delivery never carried, and the
            // walk filters them out. A mixed block records no stamp: the cost
            // is a duplicate after a restart for the replies it did read
            // whole, never a loss.
            let every_reply_read =
                wanted.iter().all(|message| match message.thread_ts.as_deref() {
                    // A top-level message, or a parent, anchors its own thread.
                    None => true,
                    Some(parent) => parent == message.ts || read_whole.contains(parent),
                });
            // The witness/claim mapping the host applies is `class ==
            // EveryReply`; the two non-recording degradations are named
            // apart so the record shows *why* a block stamped nothing.
            let class = if !records_thread_high_water(subscription) {
                DeliveryClass::MentionsOnly
            } else if every_reply_read {
                DeliveryClass::EveryReply
            } else {
                DeliveryClass::MixedBlock
            };
            // **The outstanding corrections the block's read-through
            // threads owe**, carried on its claim so the shared edit
            // watermark settles at the prompt's start under the full
            // coverage proof. Only an every-reply block read its parents
            // through; a mixed block or a mention carries none.
            let corrections: Vec<SlackEditCorrection> = if class == DeliveryClass::EveryReply {
                thread_corrections
                    .iter()
                    .flat_map(|(parent_ts, corrections)| {
                        corrections.iter().map(|(reply_ts, edit_ts)| SlackEditCorrection {
                            workspace: workspace.to_owned(),
                            conversation: conversation.id.clone(),
                            parent_ts: parent_ts.clone(),
                            reply_ts: reply_ts.clone(),
                            edit_ts: edit_ts.clone(),
                        })
                    })
                    .collect()
            } else {
                Vec::new()
            };
            let delivery = host.deliver(
                &subscription.project,
                subscription.team_role.as_deref(),
                &messages,
                class,
                &corrections,
            );
            let (dispatched, held): (HashSet<&str>, HashSet<&str>) = match &delivery {
                SlackDelivery::Committed { dispatched } => {
                    (dispatched.iter().map(String::as_str).collect(), HashSet::new())
                }
                SlackDelivery::Held { dispatched, held } => (
                    dispatched.iter().map(String::as_str).collect(),
                    held.iter().map(String::as_str).collect(),
                ),
                SlackDelivery::Failed => (HashSet::new(), HashSet::new()),
            };
            let committed = matches!(delivery, SlackDelivery::Committed { .. });
            if !committed {
                all_handed = false;
            }
            if matches!(delivery, SlackDelivery::Failed) {
                continue;
            }
            delivered += 1;
            // A thread reply this block handed to the subscription's owner
            // is recorded as delivered for its thread too: the thread walk
            // seeds a first walk at the conversation cursor, and without
            // this it would re-offer replies this very block delivered to
            // the same seat once the in-memory delivery memory lapses.
            // **Per reply, not one stamp per thread**: the record has to
            // stop below a reply another hand-off holds, as the walk's own
            // does, and a held reply's parent must be known.
            let mut thread_delivered: HashMap<String, Vec<String>> = HashMap::new();
            let mut held_replies: HashMap<String, Vec<String>> = HashMap::new();
            for message in &wanted {
                // **A Committed or Held answer anchors every matched
                // reply.** An anchor says the subscription follows the
                // thread; it is not a record of the hand-off. A parked or
                // routed block holds its messages in flight and the sweep
                // re-offers them, but a reply to a parent outside the newest
                // history page has no other path into the walk - gating this
                // on `dispatched` (empty for every production answer) wrote
                // no row at all, and later replies were never delivered. A
                // Failed answer skips the anchor this pass; the sweep
                // re-runs the message (#3284, judge L1).
                if let Some(parent_ts) = followed_parent_of(message) {
                    host.follow_thread_anchored(
                        workspace,
                        &conversation.id,
                        &parent_ts,
                        thread_anchor(subscription),
                        &message.ts,
                    );
                }
                // A held message is not this call's to hand over or stamp;
                // it is kept only to cap its thread's high-water below it.
                if held.contains(message.ts.as_str()) {
                    if let Some(parent_ts) = followed_parent_of(message)
                        && message.ts != parent_ts
                        && records_thread_high_water(subscription)
                    {
                        held_replies.entry(parent_ts).or_default().push(message.ts.clone());
                    }
                    continue;
                }
                if !dispatched.contains(message.ts.as_str()) {
                    continue;
                }
                hand_over_message(
                    &conversation.id,
                    subscription,
                    message,
                    &mut handed,
                    &mut handed_edits,
                );
                if let Some(parent_ts) = followed_parent_of(message)
                    && message.ts != parent_ts
                    && records_thread_high_water(subscription)
                {
                    // A reply ts, not an edit stamp: the walk compares this
                    // against reply `ts`, so an edit above it would filter
                    // out a reply below. Only an all-replies subscription
                    // keeps a high-water: a mention-mode one would skip
                    // every non-mention reply below its mention.
                    thread_delivered.entry(parent_ts).or_default().push(message.ts.clone());
                }
            }
            for (parent_ts, delivered) in thread_delivered {
                // **Only a thread the block read through may be recorded.**
                // A reply carried from the history page alone leaves the
                // replies between the row's cursor and it undelivered, and
                // a high-water at the carried reply would filter them out
                // of every later walk. The batch's replies read fetches a
                // parent's replies whole, so that block carried everything
                // up to its newest reply.
                if !read_whole.contains(&parent_ts) {
                    continue;
                }
                // The batch is not the thread walk: bind to the row it
                // writes by reading its generation now. `Ok(None)` means no
                // row and nothing to protect - the walk owns that thread -
                // while a store error must not read as one.
                let generation =
                    match host.thread_generation(workspace, &conversation.id, &parent_ts) {
                        Ok(Some(generation)) => generation,
                        Ok(None) => continue,
                        Err(error) => {
                            if host.first_sweep_mark_failure(workspace, "thread-generation", "read")
                            {
                                tracing::warn!(
                                    target: "forge_tools::slack",
                                    event_name = "slack_thread_generation_read_failed",
                                    workspace,
                                    conversation = %conversation.id,
                                    parent = %parent_ts,
                                    %error,
                                    "reading a Slack thread row's generation failed; its delivery \
                                     high-water is not advanced",
                                );
                            } else {
                                tracing::debug!(
                                    target: "forge_tools::slack::budget",
                                    event_name = "slack_thread_generation_read_failed",
                                    workspace,
                                    conversation = %conversation.id,
                                    parent = %parent_ts,
                                    %error,
                                    "reading a Slack thread row's generation still fails",
                                );
                            }
                            continue;
                        }
                    };
                // **Read is not carried.** The block's news test admitted
                // every message above the conversation watermark (an edited
                // old parent included), so a reply it carried is only above
                // the row's cursor when that cursor is at or above the
                // watermark: the walk's owed set (ts > row cursor) is a
                // subset of the carried set (ts > watermark) only then.
                let cursor = match host.thread_watermark(workspace, &conversation.id, &parent_ts) {
                    Ok(cursor) => cursor,
                    Err(error) => {
                        if host.first_sweep_mark_failure(workspace, "thread-cursor", "read") {
                            tracing::warn!(
                                target: "forge_tools::slack",
                                event_name = "slack_thread_cursor_read_failed",
                                workspace,
                                conversation = %conversation.id,
                                parent = %parent_ts,
                                %error,
                                "reading a Slack thread cursor failed; its delivery high-water is \
                                 not advanced",
                            );
                        } else {
                            tracing::debug!(
                                target: "forge_tools::slack::budget",
                                event_name = "slack_thread_cursor_read_failed",
                                workspace,
                                conversation = %conversation.id,
                                parent = %parent_ts,
                                %error,
                                "reading a Slack thread cursor still fails; its delivery high-water \
                                 is not advanced",
                            );
                        }
                        continue;
                    }
                };
                if watermark.as_deref().is_some_and(|watermark| {
                    cursor.as_deref().is_none_or(|cursor| cursor < watermark)
                }) {
                    continue;
                }
                // **The record also stops below a reply another hand-off
                // holds** (the walk's own rule): that reply's outcome is
                // unknown, and a high-water above it would hide it from the
                // holder's retry.
                let held_floor = held_replies
                    .get(&parent_ts)
                    .and_then(|held| held.iter().map(String::as_str).min());
                let Some(newest) = delivered
                    .iter()
                    .map(String::as_str)
                    .filter(|ts| held_floor.is_none_or(|floor| *ts < floor))
                    .max()
                else {
                    continue;
                };
                host.set_thread_delivery(
                    workspace,
                    &conversation.id,
                    &parent_ts,
                    &SlackThreadOwner {
                        project: subscription.project.clone(),
                        team_role: subscription.team_role.clone(),
                    },
                    newest,
                    generation,
                );
            }
        }

        // Advanced last, and only over a batch that was handed off whole:
        // a cursor advanced past an undelivered message loses it, and the
        // wire's newest-first pages mean any advance jumps over everything
        // at and below the failure. Dedupe absorbs the re-delivery.
        //
        // **The per-destination edit proof below is the synchronous host's
        // path.** It needs this pass's own hand-over receipts
        // (`handed_edits`), which only a host that takes the messages on the
        // spot produces; the production host answers Committed or Held
        // without dispatching, so its `dispatched` is empty and this proof
        // is a no-op there. Production's deliveries settle their corrections
        // through the claim at the prompt's start (#3284).
        if all_handed {
            // **One listing for the block, not one per corrected parent.**
            // The rows are the same set for every parent, and the list is
            // already the pruning read; a corrected parent is looked up in
            // this snapshot.
            let thread_rows = host.followed_threads(workspace, &conversation.id);
            for (parent_ts, handed_to) in handed_edits {
                // **The shared mark moves only over a correction set every
                // in-scope destination holds.** The batch reaches
                // subscriptions; the thread walk also delivers to a row's
                // participants and to a DM class's subscribers, and its
                // per-destination filter reads this shared mark. The proof
                // below checks every correction this block handed, per
                // destination, not the oldest of the per-destination maxima:
                // that older rule let a destination that held one newer
                // correction keep an older one cleared below it (#3230).
                // A destination that lacks any correction holds the mark,
                // and the walk re-offers it.
                let Some(thread) = thread_rows.iter().find(|thread| thread.parent_ts == parent_ts)
                else {
                    // The row the hand-off anchored is not readable: the
                    // in-scope set cannot be proved covered, so the mark
                    // holds and the walk re-offers the correction.
                    continue;
                };
                let mut in_scope: Vec<SlackThreadOwner> = thread.owners.clone();
                for participant in &thread.participants {
                    if !in_scope.contains(participant) {
                        in_scope.push(participant.clone());
                    }
                }
                // **The class the WALK will use, not the listing's alone.**
                // The walk reads `listed_dm_class.or(stored)`, so a
                // conversation the directory does not name but whose row
                // stored `dm_class = true` is walked as a DM, and the
                // DirectMessages subscribers are destinations of its
                // threads. Deriving the class from the listing entry alone
                // left them out of the covered set, so the shared mark could
                // advance past a correction they never received.
                let walk_dm_class = listed
                    .contains(&conversation.id)
                    .then_some(conversation.is_im || conversation.is_mpim)
                    .or(thread.dm_class);
                if walk_dm_class == Some(true) {
                    for subscription in subscriptions.iter().filter(|subscription| {
                        matches!(subscription.target, SlackSubscriptionTarget::DirectMessages)
                    }) {
                        let owner = SlackThreadOwner {
                            project: subscription.project.clone(),
                            team_role: subscription.team_role.clone(),
                        };
                        if !in_scope.contains(&owner) {
                            in_scope.push(owner);
                        }
                    }
                }
                // **The proof is the correction set, not the newest stamp.**
                // Every correction the thread holds above the shared mark
                // must have reached every in-scope destination - handed by
                // this block, or the destination's own post - before the
                // mark may pass it. A destination handed a newer correction
                // but not an older one still has the older one cleared below
                // its newest stamp, and the shared mark is then the only
                // path back to it (#3230).
                let mark = host.thread_edit_watermark(workspace, &conversation.id, &parent_ts);
                let held_by_thread: &[(String, String)] =
                    thread_corrections.get(&parent_ts).map_or(&[], Vec::as_slice);
                let news: Vec<&(String, String)> = held_by_thread
                    .iter()
                    .filter(|(_, edited)| {
                        mark.as_deref().is_none_or(|mark| is_newer(edited, Some(mark)))
                    })
                    .collect();
                let Some(edited) = news.iter().map(|(_, edited)| edited.as_str()).max() else {
                    continue;
                };
                let mut covered = true;
                for destination in &in_scope {
                    let received = handed_to
                        .iter()
                        .find(|(owner, _)| owner == destination)
                        .map(|(_, corrections)| corrections);
                    for (reply_ts, stamp) in &news {
                        let handed = received
                            .and_then(|corrections| corrections.get(reply_ts))
                            .is_some_and(|got| got.as_str() >= stamp.as_str());
                        if !handed
                            && !host.own_post_by(workspace, &conversation.id, reply_ts, destination)
                        {
                            covered = false;
                            break;
                        }
                    }
                    if !covered {
                        break;
                    }
                }
                if !covered {
                    continue;
                }
                let generation = match host.thread_generation(
                    workspace,
                    &conversation.id,
                    &parent_ts,
                ) {
                    Ok(Some(generation)) => generation,
                    Ok(None) => continue,
                    Err(error) => {
                        if host.first_sweep_mark_failure(workspace, "thread-generation", "read") {
                            tracing::warn!(
                                target: "forge_tools::slack",
                                event_name = "slack_thread_generation_read_failed",
                                workspace,
                                conversation = %conversation.id,
                                parent = %parent_ts,
                                %error,
                                "reading a Slack thread row's generation failed; its edit stamp is \
                                 not advanced",
                            );
                        } else {
                            tracing::debug!(
                                target: "forge_tools::slack::budget",
                                event_name = "slack_thread_generation_read_failed",
                                workspace,
                                conversation = %conversation.id,
                                parent = %parent_ts,
                                %error,
                                "reading a Slack thread row's generation still fails; its edit \
                                 stamp is not advanced",
                            );
                        }
                        continue;
                    }
                };
                if mark.as_deref().is_none_or(|current| is_newer(edited, Some(current))) {
                    host.set_thread_edit_watermark(
                        workspace,
                        &conversation.id,
                        &parent_ts,
                        edited,
                        generation,
                    );
                }
            }
            // **An incomplete backlog holds the cursor.** What this pass
            // delivered is the newest of it; the pages the walk has not read
            // are older than that and sit BELOW any advance, so moving the
            // cursor now would skip them for good. The next pass resumes at
            // the saved page and finishes the backlog.
            //
            // **The completed advance takes the newest message READ.** A
            // resumed pass's batch holds only the pages it read, while the
            // newest of the backlog was delivered by an earlier pass and
            // sits in the window: advancing to the batch's own maximum would
            // land below it, and the next pass (or a restart) would re-read
            // and re-deliver everything above.
            if !baselined
                && !history_incomplete
                && let Some(newest) = window.iter().chain(batch.iter()).map(newest_stamp).max()
                && watermark.as_deref().is_none_or(|cursor| is_newer(newest, Some(cursor)))
            {
                host.set_watermark(workspace, &conversation.id, newest);
            }
        }

        // **An incomplete history backlog stops the pass here, and its page
        // cursor follows the hand-off's outcome.** A batch that reached
        // every destination advances to the page behind it; a failed one
        // clears the cursor, so the next pass re-reads the pages whose
        // messages did not arrive instead of resuming past them.
        if history_incomplete {
            let resume = if all_handed { history_resume_pending.as_deref() } else { None };
            if let Err(error) = host.set_history_resume(workspace, &conversation.id, resume)
                && host.first_sweep_mark_failure(workspace, scope.name(), "history-write")
            {
                tracing::debug!(
                    target: "forge_tools::slack::budget",
                    event_name = "slack_sweep_mark_failed",
                    workspace,
                    scope = scope.name(),
                    kind = "history-write",
                    conversation = %conversation.id,
                    %error,
                    "writing the history page cursor after the hand-off failed; the next pass \
                     restarts this conversation's backlog",
                );
            }
            stopped_at = Some(conversation.id.clone());
            calls.deferred = true;
            break;
        }
        if history_clear_pending
            && all_handed
            && let Err(error) = host.set_history_resume(workspace, &conversation.id, None)
            && host.first_sweep_mark_failure(workspace, scope.name(), "history-write")
        {
            tracing::debug!(
                target: "forge_tools::slack::budget",
                event_name = "slack_sweep_mark_failed",
                workspace,
                scope = scope.name(),
                kind = "history-write",
                conversation = %conversation.id,
                %error,
                "clearing a completed history page cursor failed; the next walk restarts at it",
            );
        }
    }

    // **The followed set is one global sorted walk, independent of the
    // conversation loop.** The walk used to run inside each conversation's
    // turn, so it began at whichever conversation the pass's window reads
    // had reached: a history slice that stopped the pass before a
    // conversation's turn meant that conversation's threads were never
    // walked at all, and its share of the replies slice went unspent while
    // the threads behind it starved. The list below is every in-scope
    // followed thread in `(conversation, parent)` order - the order the
    // resume mark compares in - sliced and resumed exactly as before.
    let mut followed_walk: Vec<WalkThread> = Vec::new();
    for conversation in &conversations {
        let holds_thread = followed.iter().any(|id| id == &conversation.id);
        if !(targets(&subscriptions, conversation) || holds_thread)
            || !in_scope(&subscriptions, conversation, scope, holds_thread)
        {
            continue;
        }
        // **A gone conversation's threads are not walked either.** Slack
        // answers `channel_not_found` for the conversation, so every
        // `conversations.replies` call here would spend its slice on the
        // same failure; the verdict is per conversation and covers both read
        // paths, and it is released by a fresh directory walk naming the
        // conversation or by a new watch for it. The list still runs so a
        // row idle past the window expires.
        if host.conversation_gone(workspace, &conversation.id) {
            let _ = host.followed_threads(workspace, &conversation.id);
            continue;
        }
        for thread in host.followed_threads(workspace, &conversation.id) {
            followed_walk.push(WalkThread {
                conversation: conversation.id.clone(),
                parent_ts: thread.parent_ts,
                generation: thread.generation,
                listed_dm_class: listed
                    .contains(&conversation.id)
                    .then_some(conversation.is_im || conversation.is_mpim),
                stored_dm_class: thread.dm_class,
                label: conversation
                    .name
                    .clone()
                    .or_else(|| conversation.user.clone())
                    .unwrap_or_default(),
                owners: thread.owners,
                participants: thread.participants,
                participating: thread.participating,
            });
        }
    }
    followed_walk.sort_by(|left, right| {
        (&left.conversation, &left.parent_ts).cmp(&(&right.conversation, &right.parent_ts))
    });
    let mut full_reads = 0usize;
    let mut names: HashMap<String, Option<String>> = HashMap::new();
    for walked in &followed_walk {
        if thread_walk.exhausted {
            break;
        }
        let conversation_id = walked.conversation.as_str();
        let parent_ts = walked.parent_ts.as_str();
        let key = (walked.conversation.clone(), walked.parent_ts.clone());
        if !thread_walk.started {
            // The last pass stopped mid-set: walk nothing until the set
            // reaches its mark, then continue after it. The comparison is
            // strictly-after rather than exact-match, so the marked thread -
            // already walked last pass - is not re-walked every pass, and a
            // marked thread that was pruned or left the scope does not wedge
            // the walk: the next thread takes its place.
            if thread_walk.resume.as_ref().is_some_and(|mark| thread_key_after(mark, &key)) {
                thread_walk.started = true;
            } else {
                continue;
            }
        }
        let cursor = match host.thread_watermark(workspace, conversation_id, parent_ts) {
            Ok(cursor) => cursor,
            Err(error) => {
                // **A failing store read must not walk the whole followed
                // set.** It spends no API call, so the record's counter
                // stays, but it spends the walk's slice: otherwise a store
                // that cannot answer walks every followed thread per pass.
                // The thread is marked complete-as-far-as-the-walk-is-
                // concerned, so the pass advances rather than retrying it
                // forever; the next cycle reaches it again.
                thread_walk.spent += 1;
                thread_walk.last = Some(key);
                // **The slice fires here, not at the loop's own check**: this
                // arm continues before that check, so without this a store
                // that cannot answer walks the whole followed set in one
                // pass. The exhausted flag is what ends the walk - the loop
                // checks it at its top.
                if thread_walk.spent >= thread_walk.budget {
                    thread_walk.exhausted = true;
                    calls.deferred = true;
                }
                // Once per process, then at debug; a kind of its own so the
                // store-mark reads do not consume this warn.
                if host.first_sweep_mark_failure(workspace, scope.name(), "thread-cursor-read") {
                    tracing::warn!(
                        target: "forge_tools::slack",
                        event_name = "slack_thread_cursor_read_failed",
                        workspace,
                        conversation = %conversation_id,
                        parent = %parent_ts,
                        %error,
                        "reading a thread cursor failed; skipping the thread this tick",
                    );
                } else {
                    tracing::debug!(
                        target: "forge_tools::slack::budget",
                        event_name = "slack_thread_cursor_read_failed",
                        workspace,
                        conversation = %conversation_id,
                        parent = %parent_ts,
                        %error,
                        "reading a thread cursor still fails; skipping the thread this tick",
                    );
                }
                continue;
            }
        };
        // A parent the window still shows says whether the thread moved at
        // all, and one that did not costs no call - **whether or not the
        // user is in it**. A parent the window has lost has to be fetched to
        // find out, and that is the cost the thread clock exists to bound.
        let first_walk = host.thread_first_walk(workspace, conversation_id, parent_ts);
        let now = std::time::Instant::now();
        // A first walk refused by the page cap keeps its mark, and the
        // attempt stamp is what stops it walking the whole thread again next
        // tick: without this gate a 200-page thread is re-walked every tick
        // and never leaves.
        if first_walk
            && host
                .thread_full_read_at(workspace, conversation_id, parent_ts)
                .is_some_and(|at| at + FULL_THREAD_READ_INTERVAL > now)
        {
            thread_walk.last = Some(key);
            continue;
        }
        // **Whole on the interval, tail otherwise.** An edit keeps its
        // reply's `ts`, so only a whole read finds one below the newest
        // reply; every other read starts below the cursor and pages through
        // only what is new.
        let full_due = !first_walk
            && full_reads < MAX_FULL_THREAD_READS_PER_SWEEP
            && host
                .thread_full_read_at(workspace, conversation_id, parent_ts)
                .is_none_or(|at| at + FULL_THREAD_READ_INTERVAL <= now);
        let whole_read = full_due || first_walk;
        let context = walk_contexts.get(conversation_id);
        // **A class the listing did not name is not "channel".** The listing
        // is a TTL cache, so a DM created since the last fill arrives here
        // synthesized with no class. A stored class answers when the cache
        // lacks the conversation, and a fresh listing verdict is written on
        // the row so a later cache gap cannot unlearn it.
        let dm_class = walked.listed_dm_class.or(walked.stored_dm_class);
        if let Some(listed) = walked.listed_dm_class
            && walked.stored_dm_class != Some(listed)
        {
            host.mark_thread_dm_class(workspace, conversation_id, parent_ts, listed);
        }
        let label =
            if walked.label.is_empty() { conversation_id.to_owned() } else { walked.label.clone() };
        if !full_due
            && let Some(context) = context
            && let Some(latest) = context.latest_replies.get(parent_ts)
            && cursor.as_deref().is_some_and(|cursor| latest.as_str() <= cursor)
        {
            calls.window_skips += 1;
            thread_walk.last = Some(key);
            continue;
        }
        // The slice is this pass's share of the replies allowance. A thread
        // past it waits for the next pass's turn, and the walk resumes here
        // rather than at the head of the set.
        if thread_walk.spent >= thread_walk.budget {
            thread_walk.exhausted = true;
            calls.deferred = true;
            break;
        }
        if whole_read {
            full_reads += 1;
            // **The interval stamp is written on completion**, where the read
            // is complete or an error arm backs it off - never before the
            // call, which would back a slice-cut whole read off for ten
            // minutes without ever finishing it.
        }
        let read_from: Option<String> =
            if full_due || first_walk { None } else { cursor.as_deref().map(just_below) };
        // **A thread wider than the slice resumes at its page.** The cursor
        // is per thread and persisted: without it the next pass re-reads the
        // same first page and the thread never completes.
        //
        // **The stored page belongs to the read mode that stored it.** A
        // cursor from a tail read is not a whole read's start page (that
        // read exists to re-judge the pages above it), and a whole read's
        // is not a tail read's lower bound.
        let read_mode = if whole_read { REPLY_MARK_WHOLE } else { REPLY_MARK_TAIL };
        let stored_reply_page = match host.reply_resume(workspace, conversation_id, parent_ts) {
            Ok(resume) => resume,
            Err(error) => {
                if host.first_sweep_mark_failure(workspace, scope.name(), "reply-read") {
                    tracing::debug!(
                        target: "forge_tools::slack::budget",
                        event_name = "slack_sweep_mark_failed",
                        workspace,
                        scope = scope.name(),
                        kind = "reply-read",
                        conversation = %conversation_id,
                        parent = %parent_ts,
                        %error,
                        "reading a reply page cursor failed; the walk starts at the thread's \
                         first page",
                    );
                }
                None
            }
        };
        let reply_page = stored_reply_page
            .as_deref()
            .and_then(parse_reply_mark)
            .filter(|(mode, _)| *mode == read_mode)
            .map(|(_, cursor)| cursor.to_owned());
        // The slice is in calls: the read gets what the walk has left, and
        // the pages it pages through are what it spends.
        let remaining = thread_walk.budget.saturating_sub(thread_walk.spent);
        let walk = match fetch_replies(
            api,
            workspace,
            conversation_id,
            parent_ts,
            read_from.as_deref(),
            remaining,
            reply_page.as_deref(),
        )
        .await
        {
            Ok(walk) => {
                calls.replies += walk.pages;
                thread_walk.spent += walk.pages;
                walk
            }
            // One thread's failure is not the workspace's: the walk continues
            // with the threads after it, and the cursor stays where it was.
            Err(failure) => {
                // **A failed read still spent its pages** (see
                // FetchFailure), and the failed attempt is itself a call, or
                // an error episode walks the whole followed set in one pass
                // and the slice never fires.
                let spent = failure.pages + 1;
                thread_walk.spent += spent;
                calls.replies += spent;
                let error = failure.error;
                // **The slice stops on its first 429.** The rest of the
                // slice would spend calls that answer 429 too, and the
                // thread the walk stopped on is the mark: the resumed pass
                // retries there.
                if let SlackError::RateLimited { retry_after, .. } = error {
                    if whole_read {
                        host.mark_thread_full_read(
                            workspace,
                            conversation_id,
                            parent_ts,
                            now,
                            walked.generation,
                        );
                    }
                    rate_limited =
                        Some(rate_limited.map_or(retry_after, |held| held.max(retry_after)));
                    thread_walk.exhausted = true;
                    calls.deferred = true;
                    break;
                }
                if whole_read {
                    host.mark_thread_full_read(
                        workspace,
                        conversation_id,
                        parent_ts,
                        now,
                        walked.generation,
                    );
                }
                // Once per process, then at debug. The kind is distinct
                // from the store-mark reads so neither consumes the other's
                // warn.
                if host.first_sweep_mark_failure(workspace, scope.name(), "thread-walk-read-failed")
                {
                    tracing::warn!(
                        target: "forge_tools::slack",
                        event_name = "slack_thread_walk_failed",
                        workspace,
                        conversation = %conversation_id,
                        parent = %parent_ts,
                        %error,
                        "walking a followed thread failed; skipping it this tick",
                    );
                } else {
                    tracing::debug!(
                        target: "forge_tools::slack::budget",
                        event_name = "slack_thread_walk_failed",
                        workspace,
                        conversation = %conversation_id,
                        parent = %parent_ts,
                        %error,
                        "walking a followed thread still fails; skipping it this tick",
                    );
                }
                // Completed as far as the walk is concerned: the cursor
                // holds, so nothing was lost, and the thread is retried when
                // the cycle wraps rather than blocking the walk.
                thread_walk.last = Some(key);
                continue;
            }
        };
        // **A partial read is still handed over.** The pages the slice cut
        // short hold the thread's newest replies; the page cursor names where
        // the rest begins. Persisting the cursor before the hand-off - or
        // breaking without handing this read's news over - skipped every
        // reply these pages carried once the delivery cursor moved past
        // them.
        let mut hold_cursor = false;
        let mut reply_resume_pending: Option<String> = None;
        if walk.incomplete {
            hold_cursor = true;
            reply_resume_pending =
                walk.resume.as_deref().map(|resume| reply_mark(read_mode, resume));
        }
        if !hold_cursor
            && stored_reply_page.is_some()
            && let Err(error) = host.set_reply_resume(
                workspace,
                conversation_id,
                parent_ts,
                None,
                walked.generation,
            )
            && host.first_sweep_mark_failure(workspace, scope.name(), "reply-write")
        {
            tracing::debug!(
                target: "forge_tools::slack::budget",
                event_name = "slack_sweep_mark_failed",
                workspace,
                scope = scope.name(),
                kind = "reply-write",
                conversation = %conversation_id,
                parent = %parent_ts,
                %error,
                "clearing a completed reply page cursor failed; the next walk restarts at it",
            );
        }
        // The whole read completed: the interval starts here, not at the
        // attempt.
        if whole_read && !hold_cursor {
            host.mark_thread_full_read(
                workspace,
                conversation_id,
                parent_ts,
                now,
                walked.generation,
            );
        }
        let replies = walk.messages;
        if first_walk && !hold_cursor {
            host.clear_thread_first_walk(workspace, conversation_id, parent_ts, walked.generation);
        }
        // **Participation is a fact about the USER, delivery is a rule
        // about the conversation.** A DM delivers every reply whoever
        // wrote it, but a DM thread the user never entered must not
        // persist `participating`: that flag exempts the row from the
        // idle prune, so every DM thread would become immortal and the
        // followed set would grow without bound. The DM rule stays a
        // branch on the delivery decision below.
        let participated = walked.participating || participating(&replies, &user_id);
        if participated && !walked.participating {
            host.mark_thread_participating(
                workspace,
                conversation_id,
                parent_ts,
                walked.generation,
            );
        }
        let delivers = dm_class == Some(true) || participated;
        // **An edit is judged against the edit watermark, never the reply
        // cursor.** The cheap tick moves the cursor to the newest reply,
        // so an edit below it would sit behind the cursor forever. A
        // first walk filters by `ts` alone: its seed is `latest_reply`,
        // which an edit does not move, so an edit-aware filter would hand
        // over corrections the previous row already had.
        let edit_mark = host.thread_edit_watermark(workspace, conversation_id, parent_ts);
        let news = |reply: &SlackHistoryMessage| {
            if first_walk {
                is_newer(&reply.ts, cursor.as_deref())
            } else if full_due {
                is_newer(&reply.ts, cursor.as_deref())
                    || reply.edited.as_deref().is_some_and(|edited| {
                        edit_mark.as_deref().is_none_or(|mark| is_newer(edited, Some(mark)))
                    })
            } else {
                is_news(reply, cursor.as_deref())
            }
        };
        // Everything this walk saw, whether or not it went anywhere:
        // their own reply is never delivered, and a thread they are not
        // in is not read again until it moves. Advancing over what was
        // read is what lets the window's `latest_reply` say a thread
        // has not moved and cost no call at all - held back only by a
        // failed hand-off.
        // **The cursor is the newest reply TS, never an edit stamp.**
        // The tail read sends this value as its `oldest`, so a cursor
        // sitting on an edit stamp above a newer reply would hide every
        // reply between the two; the edit watermark, not the cursor, is
        // what judges corrections.
        let newest_seen: Option<String> = replies
            .iter()
            .filter(|reply| reply.ts != parent_ts && news(reply))
            .map(|reply| reply.ts.clone())
            .max();
        // **The cursor never moves back.** A whole read can see only
        // replies at and below a cursor the cheap tick already advanced,
        // and an edit handed over there carries an older stamp.
        let next_cursor = match (cursor.clone(), newest_seen) {
            (Some(current), Some(newest)) if newest > current => Some(newest),
            (None, Some(newest)) => Some(newest),
            _ => None,
        };
        // **The class-unknown hold is one fact for both arms.** The class
        // only forces a hold while no listing has named the conversation;
        // past the listing's TTL a conversation the directory never names is
        // not a DM it would have carried, and the walk proceeds as a
        // channel. The wait is named once per thread, from a site both arms
        // reach, on the budget target the operator's per-pass read carries.
        let holding = if dm_class.is_none() {
            let age = host.unclassified_thread_age(workspace, conversation_id, parent_ts);
            if age.is_none() {
                tracing::debug!(
                    target: "forge_tools::slack::budget",
                    event_name = "slack_thread_unclassified",
                    workspace,
                    conversation = %conversation_id,
                    parent = %parent_ts,
                    hold_secs = CONVERSATION_TTL.as_secs(),
                    "a followed thread's conversation is absent from the listing; its cursor \
                     holds until a listing names the class or the listing TTL expires, when it \
                     advances as a channel",
                );
            }
            age.is_none_or(|age| age < CONVERSATION_TTL)
        } else {
            false
        };
        if !delivers {
            if hold_cursor && holding {
                // A partial read of a thread whose class no listing has
                // named is not handed over, and no cursor may move: a page
                // cursor would resume behind the undelivered replies once
                // the class arrives. **The hold is bounded**: a conversation
                // the directory has not named for a whole TTL is not a DM it
                // would have carried, so past that the page cursor persists
                // as a channel's would instead of re-reading this slice
                // forever.
                thread_walk.last = Some(key);
                continue;
            }
            if hold_cursor {
                // Nothing is delivered to a non-participating thread, so the
                // partial read's page cursor is safe to keep as it is; the
                // walk stops here and resumes the thread next pass.
                if let Err(error) = host.set_reply_resume(
                    workspace,
                    conversation_id,
                    parent_ts,
                    reply_resume_pending.as_deref(),
                    walked.generation,
                ) && host.first_sweep_mark_failure(workspace, scope.name(), "reply-write")
                {
                    tracing::debug!(
                        target: "forge_tools::slack::budget",
                        event_name = "slack_sweep_mark_failed",
                        workspace,
                        scope = scope.name(),
                        kind = "reply-write",
                        conversation = %conversation_id,
                        parent = %parent_ts,
                        %error,
                        "writing a reply page cursor failed; the next pass restarts this thread",
                    );
                }
                thread_walk.exhausted = true;
                calls.deferred = true;
                break;
            }
            // **The cursor advances once the class hold expires.** A cursor
            // frozen by a conversation the directory never names would
            // re-read the thread's pages every pass forever, waiting for a
            // class that never comes. Past the TTL the hold declares the DM
            // risk over, so the walk advances as a channel does.
            if !holding && let Some(newest) = next_cursor {
                let snapshot: Vec<SlackThreadOwner> =
                    walked.owners.iter().chain(walked.participants.iter()).cloned().collect();
                host.set_thread_watermark(
                    workspace,
                    conversation_id,
                    parent_ts,
                    &newest,
                    walked.generation,
                    &snapshot,
                );
            }
            thread_walk.last = Some(key);
            continue;
        }
        // What this thread has to say this tick, in the order the wire
        // sent it, so an owner is handed one block rather than one per
        // reply - the shape the conversation batch delivers.
        //
        // Its own dedupe set, never the conversation batch's: the two
        // paths deliver to different destination sets, and a reply the
        // channel block carried to a subscriber must still reach a
        // participant that holds no subscription. The workspace's
        // delivery memory absorbs a second hand-off to the same seat.
        let mut walk_seen: HashSet<String> = HashSet::new();
        let mut deliverable: Vec<(&SlackHistoryMessage, Option<String>)> = Vec::new();
        let mut thread_throttled = false;
        for reply in &replies {
            // Slack repeats the parent on every page of the walk.
            if reply.ts == parent_ts || !news(reply) || !walk_seen.insert(reply.ts.clone()) {
                continue;
            }
            // Replies never appear in history, so this walk is the one
            // path that sees a session's own answers to the threads it
            // anchors. The echo is refused per destination below - for
            // the session that posted it alone - so a shared thread reads
            // whole on every side, and the user's own replies, which carry no
            // ledger row, still arrive.
            // Resolved the same way the conversation batch's are: a
            // reply usually comes from someone who posted nothing in
            // the channel this tick, so the map may not hold them yet.
            match author_of(host, api, workspace, reply, &mut names, &mut own, calls).await {
                Ok(author) => deliverable.push((reply, author)),
                Err(SlackError::RateLimited { retry_after, .. }) => {
                    rate_limited =
                        Some(rate_limited.map_or(retry_after, |held| held.max(retry_after)));
                    thread_throttled = true;
                    break;
                }
                Err(error) => return Err(error),
            }
        }
        if thread_throttled {
            // The author lookup's 429 stops the slice the same way: the
            // thread the walk stopped on is the mark, and the rest of
            // the slice would answer 429 too.
            thread_walk.exhausted = true;
            calls.deferred = true;
            break;
        }
        // Delivery is owners ∪ participants, deduped: an owner is a seat
        // a delivered message anchored here and is pruned with its
        // subscriptions, a participant joined by posting and survives
        // them. Neither needs a subscription lookup - delivery routes by
        // the owner fields alone.
        let mut destinations: Vec<SlackThreadOwner> = Vec::new();
        for owner in walked.owners.iter().chain(walked.participants.iter()) {
            if !destinations.contains(owner) {
                destinations.push(owner.clone());
            }
        }
        // **A DM thread's destination can be a class subscriber that
        // owns no row.** The walk routes by owners ∪ participants, and a
        // DM row anchored by a mention's follow carries only the mention
        // owner - but a DirectMessages subscriber asked for every DM, so
        // it is a destination of every DM thread, row or no row.
        if dm_class == Some(true) {
            for subscription in subscriptions
                .iter()
                .filter(|sub| matches!(sub.target, SlackSubscriptionTarget::DirectMessages))
            {
                let owner = SlackThreadOwner {
                    project: subscription.project.clone(),
                    team_role: subscription.team_role.clone(),
                };
                if !destinations.contains(&owner) {
                    destinations.push(owner);
                }
            }
        }
        let mut walk_failed = false;
        for owner in &destinations {
            // **What this destination already received, durable with
            // the row.** The reply cursor is shared and holds when a
            // hand-off fails for another destination, so a revisit -
            // at a cycle length the in-memory delivery memory does not
            // cover - must skip what this owner was handed rather than
            // re-dispatch it.
            let delivered_through =
                host.thread_delivery(workspace, conversation_id, parent_ts, owner);
            let messages: Vec<SlackMessage> = deliverable
                .iter()
                // The echo is refused for the session that posted it and
                // delivered to every other participant: an agent
                // answering its own echo would answer itself, while the
                // thread's other seats must read what it said. A reply
                // this tick's channel block already carried to this seat
                // is skipped: the two paths' destination sets overlap.
                .filter(|(reply, _)| {
                    !handed.contains(&(
                            walked.conversation.clone(),
                            owner.project.clone(),
                            owner.team_role.clone(),
                            reply.ts.clone(),
                        )) && !host.own_post_by(workspace, conversation_id, &reply.ts, owner)
                            // The high-water names the newest reply ts this
                            // destination was handed. A correction below it
                            // still passes when the edit stamp is news: the
                            // high-water cannot stand for edits, whose stamps
                            // move without the reply's ts.
                            && (delivered_through
                                .as_deref()
                                .is_none_or(|seen| reply.ts.as_str() > seen)
                                || reply.edited.as_deref().is_some_and(|edited| {
                                    edit_mark
                                        .as_deref()
                                        .is_none_or(|mark| is_newer(edited, Some(mark)))
                                }))
                })
                .map(|(reply, author)| SlackMessage {
                    workspace: workspace.to_owned(),
                    conversation: walked.conversation.clone(),
                    conversation_label: label.clone(),
                    ts: reply.ts.clone(),
                    thread_ts: Some(walked.parent_ts.clone()),
                    user: reply.user.clone(),
                    author: author.clone(),
                    text: reply.text.clone(),
                    parent_user_id: reply.parent_user_id.clone(),
                    latest_reply: reply.latest_reply.clone(),
                    edited: reply.edited.clone(),
                    files: reply.files.clone(),
                    deleted: false,
                    reaction: None,
                })
                .collect();
            if messages.is_empty() {
                // Every reply this tick was the destination's own: an
                // empty hand-off is not a delivery, and not a failure.
                continue;
            }
            // The walk reads a thread whole, so its delivery is every-reply
            // whatever the row's anchoring subscription asked for.
            // The walk settles its thread's edits itself after the hand-off
            // (its whole read is the proof it holds), so the claim carries
            // none.
            let hand_off = host.deliver(
                &owner.project,
                owner.team_role.as_deref(),
                &messages,
                DeliveryClass::EveryReply,
                &[],
            );
            match &hand_off {
                SlackDelivery::Failed => {
                    // Whatever came back may hold replies newer than the
                    // block, so any advance would jump ABOVE the replies
                    // that did not reach every owner and never fetch them
                    // again. The cursor holds at its previous value; the
                    // delivery high-water absorbs the re-delivery for the
                    // owners that did receive it.
                    walk_failed = true;
                }
                SlackDelivery::Committed { dispatched }
                | SlackDelivery::Held { dispatched, .. } => {
                    // **A reply another hand-off holds caps the high-water
                    // below it.** This call cannot say that reply arrived,
                    // and a high-water above it would filter it out of every
                    // later walk if the holding hand-off failed with its own
                    // retry gone. The claim also holds the shared cursor.
                    let held_floor = if let SlackDelivery::Held { held, .. } = &hand_off {
                        walk_failed = true;
                        held.iter().map(String::as_str).min()
                    } else {
                        None
                    };
                    delivered += 1;
                    // **The high-water is the newest reply TS a synchronous
                    // host took here**, never an edit stamp and never a
                    // message another hand-off only claimed. A Held answer
                    // stamps nothing: the walk holds its cursor over it, and
                    // production's parked or routed delivery settles its
                    // high-water through the claim at the prompt's start.
                    // The filter compares this against a reply's `ts`;
                    // writing an edit stamp above that made the store read
                    // as "everything through the edit was delivered" and
                    // filtered out a reply below it.
                    let newest = dispatched
                        .iter()
                        .map(String::as_str)
                        .filter(|ts| held_floor.is_none_or(|floor| *ts < floor))
                        .max();
                    if let Some(newest) = newest {
                        host.set_thread_delivery(
                            workspace,
                            conversation_id,
                            parent_ts,
                            owner,
                            newest,
                            walked.generation,
                        );
                    }
                }
            }
        }
        // **A follower that landed mid-walk has not seen this block.** The
        // destination set was snapshotted before the fetch; the mention pump
        // and the thread probe add owners to this row from other tasks, and
        // an owner added after the snapshot has no high-water, so advancing
        // the shared cursor would put the replies above it forever. Re-read
        // the row and hold the cursor when the set grew; the next pass's
        // block reaches every owner, and the per-owner high-water absorbs
        // the re-delivery for the owners that already had it.
        let late_follower = !walk_failed
            && host
                .followed_threads(workspace, conversation_id)
                .into_iter()
                .find(|thread| thread.parent_ts == parent_ts)
                .is_some_and(|thread| {
                    thread
                        .owners
                        .iter()
                        .chain(thread.participants.iter())
                        .any(|owner| !destinations.contains(owner))
                });
        if !walk_failed {
            // **The edit watermark moves over what a synchronous host took,
            // and only after it did.** This is the walk's own all-dedupe
            // pass: every branch that delivered edits - the first walk, the
            // cheap tick and the whole read - clears what it handed over
            // here, so the next whole read does not offer the same
            // correction again once the delivery memory has lapsed.
            // Production's parked and routed deliveries settle through the
            // claim instead (its start), and a failed hand-off leaves this
            // mark alone, so the correction is still news when the cursor
            // cannot reach it.
            let delivered_edit =
                deliverable.iter().filter_map(|(reply, _)| reply.edited.as_deref()).max();
            if let Some(edited) = delivered_edit
                && edit_mark.as_deref().is_none_or(|mark| is_newer(edited, Some(mark)))
            {
                host.set_thread_edit_watermark(
                    workspace,
                    conversation_id,
                    parent_ts,
                    edited,
                    walked.generation,
                );
            }
            // The shared cursor advances once the class hold expires, for
            // the same reason the non-delivering arm does: the idle prune
            // reads this cursor as the thread's last activity, and a frozen
            // one ages a live participating row out.
            if !hold_cursor
                && !late_follower
                && !holding
                && let Some(newest) = next_cursor
            {
                host.set_thread_watermark(
                    workspace,
                    conversation_id,
                    parent_ts,
                    &newest,
                    walked.generation,
                    &destinations,
                );
            }
            if !hold_cursor {
                // The thread is complete for this pass: the resume starts
                // after it, so a later pass does not spend its floor on it
                // again until the cycle wraps.
                thread_walk.last = Some(key);
            }
        }
        if hold_cursor {
            // **The page cursor follows the hand-off's outcome.** A partial
            // read whose news reached every destination advances to the
            // page behind it; a failed one - or one whose destination set
            // grew mid-read, or whose class is still held inside the
            // listing's TTL, so a DM subscriber may still be owed it -
            // clears the cursor, and the retry re-reads the pages behind
            // it. **The class hold is bounded here too**: past the TTL the
            // page persists as a channel's would, so a participating thread
            // in a conversation the directory never names still progresses
            // and the walk reaches the threads behind it. Either way the
            // delivery cursor above held, and the walk stops here.
            let position = if walk_failed || late_follower || holding {
                None
            } else {
                reply_resume_pending.as_deref()
            };
            if let Err(error) = host.set_reply_resume(
                workspace,
                conversation_id,
                parent_ts,
                position,
                walked.generation,
            ) && host.first_sweep_mark_failure(workspace, scope.name(), "reply-write")
            {
                tracing::debug!(
                    target: "forge_tools::slack::budget",
                    event_name = "slack_sweep_mark_failed",
                    workspace,
                    scope = scope.name(),
                    kind = "reply-write",
                    conversation = %conversation_id,
                    parent = %parent_ts,
                    %error,
                    "writing a reply page cursor failed; the next pass restarts this thread",
                );
            }
            thread_walk.exhausted = true;
            calls.deferred = true;
            break;
        }
    }

    // **A mark the walk cannot reach is bounded.** The at-or-after resume
    // moves past a vanished key, so a mark that never starts across passes
    // means the pass keeps stopping before the walk (a throttle every tick,
    // a batch eating the slice). Left alone it would be silent and durable;
    // after [`THREAD_RESUME_STALL_PASSES`] the sweep says so once and clears
    // the mark, and the next pass starts at the head. The count is in
    // memory, so a restart gives the persisted mark a fresh run.
    let mut thread_mark_cleared = false;
    if stored_thread_mark.is_some() && !thread_mark_read_failed {
        if thread_walk.started {
            host.reset_thread_walk_stalled(workspace, scope.name());
        } else {
            let stalled = host.note_thread_walk_stalled(workspace, scope.name());
            if stalled >= THREAD_RESUME_STALL_PASSES {
                tracing::warn!(
                    target: "forge_tools::slack",
                    event_name = "slack_thread_resume_reset",
                    workspace,
                    scope = scope.name(),
                    passes = stalled,
                    resume = ?stored_thread_mark,
                    "the followed-thread walk has not reached its resume mark; clearing it so the \
                     walk restarts at the head",
                );
                host.reset_thread_walk_stalled(workspace, scope.name());
                thread_mark_cleared = true;
            }
        }
    } else if !thread_mark_read_failed {
        // No mark is a walk that finished the set: the next cycle starts at
        // the head, and there is no stall to count toward.
        host.reset_thread_walk_stalled(workspace, scope.name());
    }

    // The thread walk's slice either reached the end of the followed set -
    // clear the mark, so the next pass starts at the head - or ran out
    // mid-set, and the next pass resumes at the last thread walked. **A
    // mark the walk did not get to keeps its value** when the pass stopped
    // early (a throttle, the history slice): a stop before the walk is not
    // the walk finishing, and clearing it would serve the head again. A
    // pass that examined the whole set and never reached the mark has
    // nothing after it left to serve, so the mark clears there.
    // **Only a slice that ran out leaves a mark.** A pass that stopped
    // early (a conversation throttle or the history slice) after the walk
    // had already completed the set has nothing behind the mark to serve:
    // writing the set's last thread there made the next pass find no key
    // after it and tripped the stall guard for a walk that was finished.
    let thread_mark = if thread_mark_cleared {
        None
    } else if thread_walk.exhausted {
        thread_walk
            .last
            .as_ref()
            .or(thread_walk.resume.as_ref())
            .map(|(conversation, parent_ts)| thread_mark_key(conversation, parent_ts))
    } else if !thread_walk.started && stopped_at.is_some() {
        // **A pass that stopped before the walk reached its mark keeps the
        // mark.** Clearing it here (as a finished walk does) meant the mark
        // never advanced past the stopping point, and the threads behind it
        // starved. The stored mark stays as it was, and the stall guard
        // still bounds a mark that is never reached.
        thread_walk
            .resume
            .as_ref()
            .map(|(conversation, parent_ts)| thread_mark_key(conversation, parent_ts))
    } else {
        None
    };
    // **A failed read skips the write, and an unchanged value is no write
    // at all.** The mark a failed read could not see is not known to be the
    // one this pass would store, and a quiet pass that rewrote the same
    // value would pay an fsync per mark per tick for nothing.
    if !thread_mark_read_failed
        && thread_mark.as_deref() != stored_thread_mark.as_deref()
        && let Err(error) = host.set_thread_resume(workspace, scope.name(), thread_mark.as_deref())
        && host.first_sweep_mark_failure(workspace, scope.name(), "thread-write")
    {
        tracing::debug!(
            target: "forge_tools::slack::budget",
            event_name = "slack_sweep_mark_failed",
            workspace,
            scope = scope.name(),
            kind = "thread-write",
            %error,
            "writing the followed-thread marker failed; the next pass resumes from its old mark",
        );
    }
    // **The conversation mark names where the pass stopped** - a throttle or
    // the history slice - or clears on a pass that reached the end, so the
    // next starts at the head of the listing. The arms above all leave here,
    // so no one of them can return without carrying its place.
    if !conversation_mark_read_failed
        && stopped_at.as_deref() != stored_conversation_mark.as_deref()
        && let Err(error) = host.set_sweep_resume(workspace, scope.name(), stopped_at.as_deref())
        && host.first_sweep_mark_failure(workspace, scope.name(), "conversation-write")
    {
        tracing::debug!(
            target: "forge_tools::slack::budget",
            event_name = "slack_sweep_mark_failed",
            workspace,
            scope = scope.name(),
            kind = "conversation-write",
            %error,
            "writing the sweep marker failed; the next pass starts at the old mark",
        );
    }

    Ok(SweepOutcome { delivered, rate_limited })
}

/// The watermark key for a workspace's whole mention stream. One cursor,
/// not one per conversation: both sides share this constant so a typo
/// cannot silently reset it and re-deliver everything.
pub const MENTION_CURSOR: &str = "__mentions__";

/// How often the mention stream is swept. Its own clock rather than the
/// conversation tick's: one search covers the workspace, so at 15 s it
/// costs 4 calls a minute against Tier 2's 20+, and a fast conversation
/// clock cannot spend its allowance.
pub(crate) const MENTION_POLL_SECONDS: u64 = 15;

/// How far behind the mention cursor a sweep re-reads. Slack's search index
/// lags, so a hit indexed after a newer one has already advanced the cursor
/// fails the cursor test forever; the overlap gives the older hit a window
/// to arrive in. The window is measured from the cursor, not wall time, so a
/// hit inside it is offered on every pass until the cursor moves past; the
/// durable per-workspace seen set is what absorbs a hit already handed over
/// (the in-memory delivery memory alone re-dispatched it once the memory
/// lapsed, and again after every restart).
pub(crate) const MENTION_OVERLAP: Duration = Duration::from_secs(300);

/// The watermark `ts` before which a mention sweep ignores hits: the cursor
/// moved back by [`MENTION_OVERLAP`], the seconds arithmetic done on the
/// string Slack sent so the fraction survives.
fn mention_floor(cursor: &str) -> String {
    let (seconds, micros) = cursor.split_once('.').unwrap_or((cursor, "0"));
    let seconds: u64 = seconds.parse().unwrap_or(0);
    // **The borrow keeps the cursor's width.** The floor is compared as a
    // string, so a test fixture's four-digit `1000` must not floor to the
    // three-digit `700`: a ten-digit hit starts with a digit above `7` and
    // would sort BELOW the floor and be dropped. A real Slack ts is ten
    // seconds wide, so its floor keeps that width either way.
    let width = seconds.to_string().len();
    format!("{:0width$}.{micros}", seconds.saturating_sub(MENTION_OVERLAP.as_secs()), width = width)
}

/// Mentions fetched per search. The workspace's newest, since the query is
/// timestamp-sorted.
const MENTION_SEARCH_COUNT: u32 = 20;

/// A cursor Slack hands back unchanged must not spin the mention walk
/// forever, the same guard the other walks carry.
const MAX_SEARCH_PAGES: usize = 200;

/// Write the mention hits this pass handed over in ONE store write, and
/// clear the pass's buffer. Called on every exit path - a pass that hands
/// three hits and then throttles must not lose them - so a hit already
/// delivered is never re-offered. The durable set is rewritten per write,
/// so a write per hit would pay a commit per mention.
fn flush_mention_deliveries(
    host: &dyn SlackHost,
    workspace: &str,
    hits: &mut Vec<(String, String)>,
) {
    if hits.is_empty() {
        return;
    }
    host.mark_mentions_delivered(workspace, hits);
    hits.clear();
}

/// Sweep the workspace's mention stream. Returns at once when no
/// `Mentions` target exists, so a workspace with only conversation
/// subscriptions never spends a search call on every tick.
pub(crate) async fn sweep_mentions(
    host: &dyn SlackHost,
    api: &dyn SlackApi,
    workspace: &str,
) -> Result<SweepOutcome, SlackError> {
    // A workspace with no mention target spends no search call, so it has no
    // budget record to make either: the early return comes before the
    // report, or every workspace would emit one every mention clock tick
    // with nothing to say.
    if !host
        .subscriptions(workspace)
        .iter()
        .any(|sub| matches!(sub.target, SlackSubscriptionTarget::Mentions))
    {
        return Ok(SweepOutcome { delivered: 0, ..Default::default() });
    }
    let mut calls = SweepCalls::default();
    let outcome = sweep_mentions_pass(host, api, workspace, &mut calls).await;
    let rate_limited = outcome.as_ref().ok().and_then(|outcome| outcome.rate_limited);
    calls.report_mentions(workspace, rate_limited);
    outcome
}

/// The mention pass's body, so the wrapper reports what every path spent -
/// the early returns included - through one record.
async fn sweep_mentions_pass(
    host: &dyn SlackHost,
    api: &dyn SlackApi,
    workspace: &str,
    calls: &mut SweepCalls,
) -> Result<SweepOutcome, SlackError> {
    let subscriptions = host.subscriptions(workspace);
    // Every Mentions target gets the hit: an orchestrator and a thread each asking
    // to be told are two owners, and find-first would starve whichever
    // sorted second. Same-owner re-delivery is absorbed by the
    // destination dedupe.
    let mention_subscriptions: Vec<&SlackSubscription> = subscriptions
        .iter()
        .filter(|s| matches!(s.target, SlackSubscriptionTarget::Mentions))
        .collect();
    if mention_subscriptions.is_empty() {
        return Ok(SweepOutcome { delivered: 0, ..Default::default() });
    }
    // The query is the authenticated user's own mention token, so without
    // their id there is nothing to search for. Fail quiet-but-visible
    // rather than sweeping half-blind.
    let Some(user_id) = host.user_id(workspace).filter(|id| !id.is_empty()) else {
        tracing::warn!(
            target: "forge_tools::slack",
            event_name = "slack_mention_sweep_without_user_id",
            workspace,
            "slack user id unresolved; the mention sweep is skipped this tick",
        );
        return Ok(SweepOutcome { delivered: 0, ..Default::default() });
    };

    let mut own = OwnIdentity { id: &user_id, name: None, asked: false };

    let watermark = match host.watermark(workspace, MENTION_CURSOR) {
        Ok(watermark) => watermark,
        Err(error) => {
            tracing::warn!(
                target: "forge_tools::slack",
                event_name = "slack_mention_cursor_read_failed",
                workspace,
                %error,
                "reading the mention cursor failed; skipping the mention sweep this tick",
            );
            return Ok(SweepOutcome { delivered: 0, ..Default::default() });
        }
    };
    // The overlap: a hit Slack's index lags past the cursor still compares
    // newer than this floor, so it is offered rather than dropped forever.
    // The hits an earlier sweep already handed over inside it are skipped
    // against the durable seen set, not the in-memory delivery memory: the
    // floor is derived from the cursor, so a hit sits inside it on every
    // pass until the cursor moves the overlap's width past it, and the
    // memory is empty after a restart - either would re-dispatch it.
    let floor = watermark.as_deref().map(mention_floor);
    let already_delivered = host.mention_delivered(workspace);
    // The pass's handed-over hits, written to the durable set in one txn:
    // the set is rewritten per write, so a write per hit pays a commit per
    // mention.
    let mut delivered_hits: Vec<(String, String)> = Vec::new();
    let query = format!("<@{user_id}>");

    // Follow the search cursor while the page comes back full: a page
    // holds the NEWEST hits, so advancing the cursor past a full page
    // would silently discard everything older on it. Catch-up costs extra
    // calls only while a backlog exists, which is exactly when it matters.
    let mut delivered = 0;
    let mut newest: Option<String> = None;
    let mut cursor: Option<String> = None;
    let mut pages = 0;
    loop {
        calls.search += 1;
        let page = match api.search_messages(&query, MENTION_SEARCH_COUNT, cursor.as_deref()).await
        {
            Ok(page) => page,
            Err(SlackError::RateLimited { retry_after, .. }) => {
                // The cursor stays where it was: advancing it here would
                // drop the older undelivered pages behind it. Re-delivery
                // is the cheap failure.
                flush_mention_deliveries(host, workspace, &mut delivered_hits);
                return Ok(SweepOutcome { delivered, rate_limited: Some(retry_after) });
            }
            Err(error) => {
                flush_mention_deliveries(host, workspace, &mut delivered_hits);
                return Err(error);
            }
        };
        pages += 1;

        for hit in &page.matches {
            // The cursor test first, against the overlapped floor: a stale
            // hit costs no ledger read.
            if !is_newer(&hit.ts, floor.as_deref()) {
                continue;
            }
            // A hit this workspace already handed over is not re-dispatched,
            // however many passes the overlap keeps offering it and however
            // recently the process restarted.
            if already_delivered.contains(&(hit.conversation_id.clone(), hit.ts.clone())) {
                continue;
            }
            // A post in flight in this conversation can already be in the
            // index with its ts not yet ledgered: the same window the
            // conversation sweep skips. Hits arrive newest-first, so a
            // newer hit already delivered this sweep would move the cursor
            // above this one and lose it for good - hold the cursor where
            // it was, the way a failed delivery does, and let the next
            // tick re-offer the newer hits (the destination's own memory
            // absorbs them). The check is by id and by the name the search
            // hit carries, for a stamp keyed under an unresolved address.
            let in_flight = host.post_in_flight(workspace, &hit.conversation_id).or_else(|| {
                hit.conversation_name
                    .as_deref()
                    .and_then(|name| host.post_in_flight(workspace, name))
            });
            if let Some(age) = in_flight {
                tracing::debug!(
                    target: "forge_tools::slack",
                    event_name = "slack_post_in_flight",
                    workspace,
                    conversation = %hit.conversation_id,
                    age_ms = age.as_millis(),
                    "a post is in flight in this conversation; holding the mention cursor",
                );
                flush_mention_deliveries(host, workspace, &mut delivered_hits);
                return Ok(SweepOutcome { delivered, ..Default::default() });
            }
            // The query is the literal mention token, so it matches the
            // agent's own posts that quote one. The ledger is what refuses
            // those: the hit is refused outright, as it was before thread
            // participation existed. A message the user wrote mentioning themselves
            // is not in the ledger, so it is still delivered. A
            // search hit sends the handle alongside the id, so the mention
            // path needs no lookup at all - except for the user's own
            // posts, where that handle can be the Slack app's name.
            //
            // Refused here rather than per destination: the auto-subscribe
            // and thread-follow below are the reasons a mention pulls a seat
            // into a conversation, and forge's own words must not do that -
            // that is the alert loop #2877 was filed about.
            if host.own_post_any(workspace, &hit.conversation_id, &hit.ts) {
                continue;
            }
            let author = if hit.user.as_deref() == Some(own.id) {
                match own_name(host, api, workspace, &mut own, calls).await {
                    Ok(name) => {
                        name.or_else(|| hit.username.clone().filter(|name| !name.is_empty()))
                    }
                    Err(SlackError::RateLimited { retry_after, .. }) => {
                        flush_mention_deliveries(host, workspace, &mut delivered_hits);
                        return Ok(SweepOutcome { delivered, rate_limited: Some(retry_after) });
                    }
                    Err(error) => {
                        flush_mention_deliveries(host, workspace, &mut delivered_hits);
                        return Err(error);
                    }
                }
            } else {
                hit.username.clone().filter(|name| !name.is_empty())
            };
            let message = SlackMessage {
                workspace: workspace.to_owned(),
                conversation: hit.conversation_id.clone(),
                conversation_label: hit
                    .conversation_name
                    .clone()
                    .unwrap_or_else(|| hit.conversation_id.clone()),
                ts: hit.ts.clone(),
                thread_ts: hit.thread_ts.clone(),
                user: hit.user.clone(),
                author,
                text: hit.text.clone(),
                // A search hit carries neither: only a conversation read
                // reports the reply markers.
                parent_user_id: None,
                latest_reply: None,
                edited: None,
                files: hit.files.clone(),
                deleted: false,
                reaction: None,
            };
            let mut all_handed = true;
            for subscription in &mention_subscriptions {
                // A hit claimed by another hand-off still in flight is not
                // handed yet: the mention cursor holds until its outcome is
                // known.
                if !matches!(
                    host.deliver(
                        &subscription.project,
                        subscription.team_role.as_deref(),
                        std::slice::from_ref(&message),
                        DeliveryClass::MentionsOnly,
                        &[],
                    ),
                    SlackDelivery::Committed { .. }
                ) {
                    all_handed = false;
                }
            }
            if !all_handed {
                // Hits arrive newest-first, so a failed delivery means
                // everything behind it is undelivered too: hold the
                // cursor where it was, skip the auto-subscribe, and let
                // the next tick retry the whole window.
                flush_mention_deliveries(host, workspace, &mut delivered_hits);
                return Ok(SweepOutcome { delivered, ..Default::default() });
            }
            // The maintainer's ask: a mention pulls the agent into the conversation, so
            // the reply back and forth does not need another subscription.
            host.auto_subscribe(workspace, &message);
            // A mention inside a thread anchors that thread the same way,
            // once per owner that received it: the back and forth
            // continues under the parent, not the channel.
            for subscription in &mention_subscriptions {
                if let Some(parent_ts) = hit.thread_ts.clone() {
                    host.follow_thread_anchored(
                        workspace,
                        &hit.conversation_id,
                        &parent_ts,
                        subscribed_anchor(subscription, ThreadAnchorClass::Probe),
                        &hit.ts,
                    );
                }
            }
            delivered += 1;
            delivered_hits.push((hit.conversation_id.clone(), hit.ts.clone()));
            if newest.as_deref().is_none_or(|current| hit.ts.as_str() > current) {
                newest = Some(hit.ts.clone());
            }
        }

        // **The overlap floor stops the walk.** Hits come newest-first, so a
        // page whose oldest hit is at or below the floor means every page
        // behind it is too: paging on would walk the workspace's whole
        // mention history - up to MAX_SEARCH_PAGES calls against Tier 2's
        // 20+ - for hits the floor already refuses.
        if let Some(floor) = floor.as_deref()
            && let Some(oldest) = page.matches.last()
            && !is_newer(&oldest.ts, Some(floor))
        {
            break;
        }
        match page.next_cursor {
            Some(next) if pages < MAX_SEARCH_PAGES => cursor = Some(next),
            Some(_) => {
                tracing::warn!(
                    target: "forge_tools::slack",
                    event_name = "slack_mention_search_cursor_stuck",
                    workspace,
                    pages,
                    "search.messages kept handing back a cursor; stopping the mention walk",
                );
                break;
            }
            None => break,
        }
    }

    // **The cursor never moves back.** The overlap offers hits behind it,
    // and a sweep whose only news is one of those must leave the read
    // position where it was.
    if let Some(newest) = newest
        && watermark.as_deref().is_none_or(|current| is_newer(&newest, Some(current)))
    {
        host.set_watermark(workspace, MENTION_CURSOR, &newest);
    }
    flush_mention_deliveries(host, workspace, &mut delivered_hits);

    Ok(SweepOutcome { delivered, ..Default::default() })
}

/// How often the threads probe runs. It is the polling approximation of
/// push: one `search.messages` for the threads the user started in channels
/// forge does not watch, on its own clock so it never competes with the
/// mention sweep's Tier 2 allowance.
pub(crate) const THREAD_PROBE_SECONDS: u64 = 60;

/// **The polling approximation of push for a thread the user started in an
/// unwatched channel.** No window read reaches it, and no mention names him,
/// so the only polling signal is a `from:@me is:thread` search: each hit's
/// parent is followed for the sessions that asked to be told, and the thread
/// walk delivers the replies after the user's own message.
///
/// **The newest page only.** The probe is for a story's creation, not a
/// backlog: a thread it is for was just started, so it sorts at the top of
/// the search. Paging to the end would re-read every own-thread hit every
/// minute and spend the search tier; a burst of more than one page of
/// own-thread hits in a minute is the one creation the probe can miss, and
/// that is polling's limit rather than a cursor's.
///
/// The hit -> follow -> delivery path is measured against the fake. The
/// live half - whether Slack's search index returns a thread started in a
/// channel the user is in but forge does not watch - is not measured here:
/// this project carries no `[[slack]]` token, so the doc-level query shape
/// is the audit's cited search page, and a token on a scratch config is
/// what would settle it.
async fn probe_threads(
    host: &dyn SlackHost,
    api: &dyn SlackApi,
    workspace: &str,
) -> Result<SweepOutcome, SlackError> {
    // A probe with no destination is a search call for nothing: the mention
    // targets are the sessions that asked to be told, and none means no one
    // to hand a thread to.
    let mentions_subscriptions: Vec<SlackSubscription> = host
        .subscriptions(workspace)
        .into_iter()
        .filter(|subscription| matches!(subscription.target, SlackSubscriptionTarget::Mentions))
        .collect();
    let anchors: Vec<ThreadOwnerAnchor> = mentions_subscriptions
        .iter()
        .map(|subscription| subscribed_anchor(subscription, ThreadAnchorClass::Probe))
        .collect();
    if anchors.is_empty() {
        return Ok(SweepOutcome { delivered: 0, ..Default::default() });
    }
    let user_id = host.user_id(workspace).unwrap_or_default();
    if user_id.is_empty() {
        tracing::warn!(
            target: "forge_tools::slack",
            event_name = "slack_thread_probe_without_user_id",
            workspace,
            "slack user id unresolved; the threads probe is skipped this tick",
        );
        return Ok(SweepOutcome { delivered: 0, ..Default::default() });
    }
    // **The wrapper reports every path.** The body's early returns - a 429
    // on `auth.test`, a failed search - still spent calls, and a probe that
    // dropped its budget record on the failure arms left the meter blind to
    // exactly the episode it exists to explain.
    let mut calls = SweepCalls::default();
    let outcome = probe_threads_pass(host, api, workspace, &anchors, &mut calls).await;
    let rate_limited = outcome.as_ref().ok().and_then(|outcome| outcome.rate_limited);
    calls.report_probe(workspace, rate_limited);
    outcome
}

async fn probe_threads_pass(
    host: &dyn SlackHost,
    api: &dyn SlackApi,
    workspace: &str,
    anchors: &[ThreadOwnerAnchor],
    calls: &mut SweepCalls,
) -> Result<SweepOutcome, SlackError> {
    // `from:` takes the handle, not the id, and `auth.test` is the one call
    // that answers it. The attempt is charged before the call: a 429 or a
    // transport failure spent it too.
    calls.auth_test += 1;
    let handle = match api.auth_test().await {
        Ok(auth) => auth.user,
        Err(SlackError::RateLimited { retry_after, .. }) => {
            return Ok(SweepOutcome { delivered: 0, rate_limited: Some(retry_after) });
        }
        Err(error) => return Err(error),
    };
    let query = format!("from:@{handle} is:thread");

    calls.search += 1;
    let page = match api.search_messages(&query, MENTION_SEARCH_COUNT, None).await {
        Ok(page) => page,
        Err(SlackError::RateLimited { retry_after, .. }) => {
            return Ok(SweepOutcome { delivered: 0, rate_limited: Some(retry_after) });
        }
        Err(error) => return Err(error),
    };

    for hit in &page.matches {
        // The probe's own posts are the user's words only because forge
        // posts as him; a hit ledgered there must not put the thread back
        // on the walk it came from.
        if host.own_post_any(workspace, &hit.conversation_id, &hit.ts) {
            continue;
        }
        let Some(parent_ts) = hit.thread_ts.clone() else {
            // `is:thread` should only return thread rows; a hit with no
            // parent names no thread to follow.
            continue;
        };
        for anchor in anchors {
            host.follow_thread_anchored(
                workspace,
                &hit.conversation_id,
                &parent_ts,
                anchor.clone(),
                &hit.ts,
            );
        }
        calls.followed += 1;
    }

    Ok(SweepOutcome { delivered: calls.followed, ..Default::default() })
}

/// The wait before the next sweep: never shorter than the configured
/// interval, and at least the clamped Retry-After when one was reported.
pub(crate) fn next_interval(configured: Duration, rate_limited: Option<Duration>) -> Duration {
    rate_limited.map_or(configured, |delay| configured.max(delay.min(RETRY_CAP)))
}

/// Reports throttling once per episode: warn on entry, debug inside it,
/// info when the first clean pass ends it.
#[derive(Default)]
struct ThrottleEpisode {
    active: bool,
}

impl ThrottleEpisode {
    fn note_pass(
        &mut self,
        workspace: &str,
        sweep: &'static str,
        configured: Duration,
        rate_limited: Option<Duration>,
    ) {
        match (rate_limited, self.active) {
            (Some(delay), false) => {
                self.active = true;
                tracing::warn!(
                    target: "forge_tools::slack::throttle",
                    workspace = %workspace,
                    sweep = %sweep,
                    event_name = "slack_sweep_throttled",
                    retry_after_secs = delay.as_secs(),
                    configured_secs = configured.as_secs(),
                    "slack throttled the sweep",
                );
            }
            (Some(delay), true) => {
                tracing::debug!(
                    target: "forge_tools::slack::throttle",
                    workspace = %workspace,
                    sweep = %sweep,
                    event_name = "slack_sweep_throttled",
                    retry_after_secs = delay.as_secs(),
                    configured_secs = configured.as_secs(),
                    "slack sweep still throttled",
                );
            }
            (None, true) => {
                self.active = false;
                tracing::info!(
                    target: "forge_tools::slack::throttle",
                    workspace = %workspace,
                    sweep = %sweep,
                    event_name = "slack_sweep_recovered",
                    "slack sweep recovered from throttling",
                );
            }
            (None, false) => {}
        }
    }
}

/// The pump's throttle reporter, for another crate's log-filter test.
#[cfg(feature = "testing")]
pub mod testing {
    use super::ThrottleEpisode;
    use std::time::Duration;

    /// Reports two throttled passes, so the second is the demoted per-pass
    /// record under the pump's own target and event name.
    pub fn emit_a_repeated_throttle_pass() {
        let mut episode = ThrottleEpisode::default();
        let throttled = Some(Duration::from_secs(7));
        let configured = Duration::from_secs(30);
        episode.note_pass("acme", "conversation", configured, throttled);
        episode.note_pass("acme", "conversation", configured, throttled);
    }

    /// Emits the refused-follow record through its production site, so
    /// another crate's log-filter test can read it under the defaults.
    pub fn emit_a_refused_follow() {
        super::subsystem::log_stale_anchor_follow(
            "acme",
            "C1",
            "100.0",
            uuid::Uuid::new_v4(),
            super::ThreadAnchorClass::AllWatch,
        );
    }

    /// Emits one sweep budget record, so another crate's log-filter test can
    /// read the per-method counts under the default directives.
    pub fn emit_a_sweep_budget() {
        let calls = super::SweepCalls {
            conversations: 1,
            history: 9,
            replies: 24,
            search: 0,
            auth_test: 0,
            users_info: 0,
            conversation_info: 2,
            window_skips: 3,
            deferred: true,
            replies_share_per_min: 36,
            thread_slice_budget: 18,
            history_slice_budget: 18,
            conversation_resume: Some("C1".to_owned()),
            thread_resume: Some("C1\u{0}400.0".to_owned()),
            followed: 0,
        };
        calls.report("acme", super::SweepScope::Conversations, None);
    }
}

/// The four clocks one workspace's pump runs on: the configured
/// conversation and DM intervals, and the two fixed ones - the mention
/// sweep's and the threads probe's. Built in one place so the production
/// wiring cannot hand a task another clock's interval.
pub(crate) struct PumpClocks {
    pub poll: Duration,
    pub dm: Duration,
    pub mention: Duration,
    pub probe: Duration,
}

/// The clocks a pump runs on. The mention sweep and the probe have their own
/// constants: the mention clock is [`MENTION_POLL_SECONDS`], not the
/// conversation tick, and passing `poll_seconds` for it spends the search
/// tier at the conversation rate.
pub(crate) fn pump_clocks(poll: Duration, dm: Duration) -> PumpClocks {
    PumpClocks {
        poll,
        dm,
        mention: Duration::from_secs(MENTION_POLL_SECONDS),
        probe: Duration::from_secs(THREAD_PROBE_SECONDS),
    }
}

/// Sweep one workspace forever, until `shutdown` fires. The first sweep is
/// delayed by the interval so a boot with many workspaces does not burst.
pub async fn run_workspace_pump(
    host: Arc<dyn SlackHost>,
    workspace: String,
    poll_seconds: u64,
    dm_poll_seconds: u64,
    generation: u64,
    shutdown: oneshot::Receiver<()>,
) {
    let mut shutdown = socket::Shutdown::new(shutdown);
    let clocks =
        pump_clocks(Duration::from_secs(poll_seconds), Duration::from_secs(dm_poll_seconds));
    let interval = clocks.poll;
    let dm_interval = clocks.dm;
    let Ok(client) = host.client(&workspace, REQUEST_TIMEOUT) else {
        tracing::warn!(
            target: "forge_tools::slack",
            event_name = "slack_pump_without_client",
            workspace = %workspace,
            "no client for this workspace; its pump stays down",
        );
        return;
    };

    // The DM class runs on its own task, not on this loop's tick: one pass is
    // a sequential call per DM, so on a large inbox it would otherwise hold
    // the conversation targets and the mention stream for the whole walk.
    // Each interval pump runs under a supervisor: a task that dies is
    // restarted with bounded backoff instead of silently stopping its clock.
    let (dm_shutdown_tx, dm_shutdown_rx) = oneshot::channel();
    let dm_host = Arc::clone(&host);
    let dm_client = Arc::clone(&client);
    let dm_workspace = workspace.clone();
    let dm_pump = tokio::spawn(supervise_interval_pump(
        "dm",
        workspace.clone(),
        dm_shutdown_rx,
        move |shutdown| {
            Box::pin(run_dm_pump(
                Arc::clone(&dm_host),
                Arc::clone(&dm_client),
                dm_workspace.clone(),
                dm_interval,
                generation,
                shutdown,
            ))
        },
    ));

    // The mention stream runs on its own task and its own 15 s clock: one
    // search covers the workspace, so at that cadence it spends 4 calls a
    // minute against Tier 2's 20+, and the conversation clock's allowance
    // stays its own.
    let (mention_shutdown_tx, mention_shutdown_rx) = oneshot::channel();
    let mention_host = Arc::clone(&host);
    let mention_client = Arc::clone(&client);
    let mention_workspace = workspace.clone();
    let mention_interval = clocks.mention;
    let mention_pump = tokio::spawn(supervise_interval_pump(
        "mention",
        workspace.clone(),
        mention_shutdown_rx,
        move |shutdown| {
            Box::pin(run_mention_pump(
                Arc::clone(&mention_host),
                Arc::clone(&mention_client),
                mention_workspace.clone(),
                mention_interval,
                generation,
                shutdown,
            ))
        },
    ));
    // The threads probe is the polling approximation of push: a thread Ved
    // starts in a channel forge does not watch is only reachable by a search
    // for his own threads, on its own 60 s clock beside the mention sweep.
    let (probe_shutdown_tx, probe_shutdown_rx) = oneshot::channel();
    let probe_host = Arc::clone(&host);
    let probe_client = Arc::clone(&client);
    let probe_workspace = workspace.clone();
    let probe_interval = clocks.probe;
    let thread_probe = tokio::spawn(supervise_interval_pump(
        "probe",
        workspace.clone(),
        probe_shutdown_rx,
        move |shutdown| {
            Box::pin(run_thread_probe(
                Arc::clone(&probe_host),
                Arc::clone(&probe_client),
                probe_workspace.clone(),
                probe_interval,
                generation,
                shutdown,
            ))
        },
    ));
    // The Socket Mode receive path runs beside the sweep when the entry
    // names an app token: events arrive as they happen, and the sweep stays
    // the backfill for everything a disconnect or a failed handling misses.
    let socket_pump = match host.socket_api(&workspace, REQUEST_TIMEOUT) {
        Ok(Some(socket)) => {
            let (socket_shutdown_tx, socket_shutdown_rx) = oneshot::channel();
            let pump = tokio::spawn(supervise_socket_pump(
                Arc::clone(&host),
                Arc::clone(&client),
                socket,
                workspace.clone(),
                socket_shutdown_rx,
            ));
            Some((socket_shutdown_tx, pump))
        }
        Ok(None) => None,
        Err(error) => {
            tracing::warn!(
                target: "forge_tools::slack::socket",
                event_name = "slack_socket_without_client",
                workspace = %workspace,
                %error,
                "no Socket Mode client for this workspace; delivery stays on the sweep",
            );
            None
        }
    };

    let mut throttle = ThrottleEpisode::default();
    let mut wait = interval;
    loop {
        tokio::select! {
            () = &mut shutdown => break,
            () = tokio::time::sleep(wait) => {}
        }
        wait = interval;
        match sweep_scope(
            host.as_ref(),
            client.as_ref(),
            &workspace,
            SweepScope::Conversations,
            poll_seconds,
        )
        .await
        {
            Ok(outcome) => {
                // **The glyph is the pass's own outcome.** One gone
                // conversation is recorded per conversation and skipped on
                // later passes; it must not hold every other conversation's
                // delivery down.
                host.set_connected_if_current(&workspace, generation, true);
                tracing::debug!(
                    target: "forge_tools::slack",
                    workspace = %workspace,
                    delivered = outcome.delivered,
                    "slack sweep finished",
                );
                // A throttled sweep otherwise reads as messages arriving
                // late from a connected row.
                throttle.note_pass(&workspace, "conversation", interval, outcome.rate_limited);
                wait = next_interval(interval, outcome.rate_limited);
            }
            Err(error) => {
                host.set_connected_if_current(&workspace, generation, false);
                tracing::warn!(
                    target: "forge_tools::slack",
                    event_name = "slack_sweep_failed",
                    workspace = %workspace,
                    %error,
                    "slack sweep failed",
                );
            }
        }
    }
    // Dropping the senders is what stops the tasks: each supervisor selects
    // on its receiver, so the pump's own exit reaches all of them.
    drop(dm_shutdown_tx);
    drop(mention_shutdown_tx);
    drop(probe_shutdown_tx);
    let _ = dm_pump.await;
    let _ = mention_pump.await;
    let _ = thread_probe.await;
    if let Some((socket_shutdown_tx, socket_pump)) = socket_pump {
        drop(socket_shutdown_tx);
        let _ = socket_pump.await;
    }
    // **No liveness write here.** The stop that signalled this pump already
    // wrote "disconnected" under the pump lock and removed the entry, so
    // every write this instance could still attempt is refused by the
    // registry's generation check. A pump that dies on its own (a panic of
    // this task) leaves the last written value standing; the next start
    // reaps the finished entry and its first pass rewrites the glyph.
}

/// Run the socket pump under a supervisor. The pump's own loop survives a
/// disconnect, so a task that dies got there by panicking; restarting it
/// keeps push alive instead of leaving the sweep to report a healthy
/// connector while events stop arriving.
async fn supervise_socket_pump(
    host: Arc<dyn SlackHost>,
    client: Arc<dyn SlackApi>,
    socket: Arc<dyn SocketApi>,
    workspace: String,
    shutdown: oneshot::Receiver<()>,
) {
    let mut shutdown = socket::Shutdown::new(shutdown);
    // **The rate-limit window outlives every connection this supervisor
    // starts**, so a 429 discovered by one connection is still waited out by
    // the next.
    let window = RateLimitWindow::new();
    let mut backoff = crate::slack::socket::SOCKET_BACKOFF_START;
    loop {
        let started = std::time::Instant::now();
        let (child_tx, child_rx) = oneshot::channel();
        let mut pump = tokio::spawn(crate::slack::socket::run_socket_pump(
            Arc::clone(&host),
            Arc::clone(&client),
            Arc::clone(&socket),
            workspace.clone(),
            window.clone(),
            child_rx,
        ));
        tokio::select! {
            () = &mut shutdown => {
                let _ = child_tx.send(());
                let _ = (&mut pump).await;
                return;
            }
            died = &mut pump => {
                // A normal return is the pump's own shutdown, which only
                // this task fires; anything else is a panic.
                let error = match died {
                    Ok(()) => return,
                    Err(error) => error,
                };
                let healthy =
                    started.elapsed() >= crate::slack::socket::SOCKET_HEALTHY_UPTIME;
                let next = crate::slack::socket::next_socket_backoff(
                    backoff,
                    healthy,
                    crate::slack::socket::socket_entropy(),
                );
                let delay = window.floor(next);
                tracing::warn!(
                    target: "forge_tools::slack::socket",
                    event_name = "slack_socket_supervisor_restart",
                    workspace = %workspace,
                    %error,
                    retry_secs = delay.as_secs(),
                    "the socket task died; restarting it",
                );
                if !crate::slack::socket::sleep_backoff(&mut shutdown, delay).await {
                    return;
                }
                backoff = next;
            }
        }
    }
}

/// Supervise one interval pump (the DM class, the mention search, the thread
/// probe): a task that dies is restarted with bounded backoff, so one crash
/// does not stop its clock while the others keep running.
async fn supervise_interval_pump<F>(
    name: &'static str,
    workspace: String,
    shutdown: oneshot::Receiver<()>,
    mut run: F,
) where
    F: FnMut(oneshot::Receiver<()>) -> futures::future::BoxFuture<'static, ()>,
{
    let mut shutdown = socket::Shutdown::new(shutdown);
    let mut backoff = crate::slack::socket::SOCKET_BACKOFF_START;
    loop {
        let started = std::time::Instant::now();
        let (child_tx, child_rx) = oneshot::channel();
        let mut task = tokio::spawn(run(child_rx));
        tokio::select! {
            () = &mut shutdown => {
                let _ = child_tx.send(());
                let _ = (&mut task).await;
                return;
            }
            died = &mut task => {
                let error = match died {
                    Ok(()) => return,
                    Err(error) => error,
                };
                let healthy =
                    started.elapsed() >= crate::slack::socket::SOCKET_HEALTHY_UPTIME;
                let next = crate::slack::socket::next_socket_backoff(
                    backoff,
                    healthy,
                    crate::slack::socket::socket_entropy(),
                );
                tracing::warn!(
                    target: "forge_tools::slack",
                    event_name = "slack_pump_restart",
                    workspace = %workspace,
                    pump = name,
                    %error,
                    retry_secs = next.as_secs(),
                    "a Slack pump task died; restarting it",
                );
                if !crate::slack::socket::sleep_backoff(&mut shutdown, next).await {
                    return;
                }
                backoff = next;
            }
        }
    }
}

/// Sweep the DM class on its own task and its own clock, until `shutdown`
/// fires. The first pass runs at once - a restart has a gap to catch up on -
/// and every one after it waits the interval.
async fn run_dm_pump(
    host: Arc<dyn SlackHost>,
    client: Arc<dyn SlackApi>,
    workspace: String,
    interval: Duration,
    generation: u64,
    shutdown: oneshot::Receiver<()>,
) {
    let mut shutdown = socket::Shutdown::new(shutdown);
    let mut throttle = ThrottleEpisode::default();
    let mut wait = Duration::ZERO;
    loop {
        tokio::select! {
            () = &mut shutdown => break,
            () = tokio::time::sleep(wait) => {}
        }
        match sweep_scope(
            host.as_ref(),
            client.as_ref(),
            &workspace,
            SweepScope::DirectMessages,
            interval.as_secs(),
        )
        .await
        {
            Ok(outcome) => {
                tracing::debug!(
                    target: "forge_tools::slack",
                    workspace = %workspace,
                    delivered = outcome.delivered,
                    "slack DM sweep finished",
                );
                throttle.note_pass(&workspace, "dm", interval, outcome.rate_limited);
                wait = next_interval(interval, outcome.rate_limited);
            }
            Err(error) => {
                // The glyph goes down but never up from here: the
                // conversation pass owns raising it, and a DM-only row is not
                // its to declare healthy.
                host.set_connected_if_current(&workspace, generation, false);
                tracing::warn!(
                    target: "forge_tools::slack",
                    event_name = "slack_dm_sweep_failed",
                    workspace = %workspace,
                    %error,
                    "slack DM sweep failed",
                );
                wait = interval;
            }
        }
    }
}

/// Sweep the workspace's mention stream on its own task and its own clock,
/// until `shutdown` fires. The first pass runs at once - a restart has a gap
/// to catch up on - and every one after it waits the interval. One search
/// covers the workspace, so this costs the same whether one channel is
/// watched or fifty.
async fn run_mention_pump(
    host: Arc<dyn SlackHost>,
    client: Arc<dyn SlackApi>,
    workspace: String,
    interval: Duration,
    generation: u64,
    shutdown: oneshot::Receiver<()>,
) {
    let mut shutdown = socket::Shutdown::new(shutdown);
    let mut throttle = ThrottleEpisode::default();
    let mut wait = Duration::ZERO;
    loop {
        tokio::select! {
            () = &mut shutdown => break,
            () = tokio::time::sleep(wait) => {}
        }
        match sweep_mentions(host.as_ref(), client.as_ref(), &workspace).await {
            Ok(outcome) => {
                tracing::debug!(
                    target: "forge_tools::slack",
                    workspace = %workspace,
                    delivered = outcome.delivered,
                    "slack mention sweep finished",
                );
                throttle.note_pass(&workspace, "mentions", interval, outcome.rate_limited);
                wait = next_interval(interval, outcome.rate_limited);
            }
            Err(error) => {
                // The conversation pass owns raising the glyph, so a mention
                // stream failing every tick (a token without search scope,
                // say) only lowers it when someone subscribes to mentions -
                // which is the condition the row is for.
                if host
                    .subscriptions(&workspace)
                    .iter()
                    .any(|sub| matches!(sub.target, SlackSubscriptionTarget::Mentions))
                {
                    host.set_connected_if_current(&workspace, generation, false);
                }
                tracing::warn!(
                    target: "forge_tools::slack",
                    event_name = "slack_mention_sweep_failed",
                    workspace = %workspace,
                    %error,
                    "slack mention sweep failed",
                );
                wait = interval;
            }
        }
    }
}

/// Sweep the threads probe on its own task and its own clock, until
/// `shutdown` fires. The first pass runs at once - a restart has a gap to
/// catch up on - and every one after it waits the interval.
async fn run_thread_probe(
    host: Arc<dyn SlackHost>,
    api: Arc<dyn SlackApi>,
    workspace: String,
    interval: Duration,
    generation: u64,
    shutdown: oneshot::Receiver<()>,
) {
    let mut shutdown = socket::Shutdown::new(shutdown);
    let mut throttle = ThrottleEpisode::default();
    let mut wait = Duration::ZERO;
    loop {
        tokio::select! {
            () = &mut shutdown => break,
            () = tokio::time::sleep(wait) => {}
        }
        match probe_threads(host.as_ref(), api.as_ref(), &workspace).await {
            Ok(outcome) => {
                tracing::debug!(
                    target: "forge_tools::slack",
                    workspace = %workspace,
                    followed = outcome.delivered,
                    "slack threads probe finished",
                );
                throttle.note_pass(&workspace, "threads", interval, outcome.rate_limited);
                wait = next_interval(interval, outcome.rate_limited);
            }
            Err(error) => {
                // The conversation pass owns raising the glyph, so a probe
                // failing every tick only lowers it when someone subscribes
                // to mentions - which is the condition the row is for.
                if host
                    .subscriptions(&workspace)
                    .iter()
                    .any(|sub| matches!(sub.target, SlackSubscriptionTarget::Mentions))
                {
                    host.set_connected_if_current(&workspace, generation, false);
                }
                tracing::warn!(
                    target: "forge_tools::slack",
                    event_name = "slack_threads_probe_failed",
                    workspace = %workspace,
                    %error,
                    "slack threads probe failed",
                );
                wait = interval;
            }
        }
    }
}

/// What `chat.postMessage` answers with. `channel` is the conversation the
/// message actually landed in: a request addressed by a user id or a
/// channel name does not spell the id the sweep reads it under.
#[derive(Debug, Clone, Deserialize)]
pub struct PostedMessage {
    #[serde(default)]
    pub channel: Option<String>,
    pub ts: String,
}

/// `auth.test` - who the token belongs to.
#[derive(Debug, Clone, Deserialize)]
pub struct AuthTest {
    pub team: String,
    pub user: String,
    pub team_id: String,
    pub user_id: String,
    pub url: String,
}

/// `types` must be passed explicitly or Slack returns public channels
/// only, and `limit` must be passed or the call gets a stricter cap.
const CONVERSATION_TYPES: &str = "public_channel,private_channel,im,mpim";

/// A cursor Slack hands back unchanged must not spin the walk forever:
/// at 200 per page this is far past any real workspace, and the failure
/// mode is an endless request loop against a rate-limited API.
const MAX_CONVERSATION_PAGES: usize = 200;

/// One page of `users.conversations` as Slack sends it.
#[derive(Debug, Deserialize)]
struct RawConversationsPage {
    channels: Vec<SlackConversation>,
    #[serde(default)]
    response_metadata: Metadata,
}

#[derive(Debug, Default, Deserialize)]
struct Metadata {
    #[serde(default)]
    next_cursor: String,
}

/// One page with the cursor normalised: Slack sends an empty string on
/// the last page, which would otherwise read as a cursor to page from.
#[derive(Debug)]
struct ConversationsPage {
    conversations: Vec<SlackConversation>,
    next_cursor: Option<String>,
}

/// Split out of the async path so the paging rules are testable without HTTP.
fn decode_conversations_page(body: &str) -> Result<ConversationsPage, SlackError> {
    let raw: RawConversationsPage = decode_envelope("users.conversations", body)?;
    Ok(page_from_raw(raw))
}

fn page_from_raw(raw: RawConversationsPage) -> ConversationsPage {
    let cursor = (!raw.response_metadata.next_cursor.is_empty())
        .then_some(raw.response_metadata.next_cursor);
    ConversationsPage { conversations: raw.channels, next_cursor: cursor }
}

/// One conversation off `conversations.info`, whose payload nests it under
/// `channel`.
fn decode_conversation_info(body: &str) -> Result<SlackConversation, SlackError> {
    #[derive(serde::Deserialize)]
    struct RawConversationInfo {
        channel: SlackConversation,
    }
    let raw: RawConversationInfo = decode_envelope("conversations.info", body)?;
    Ok(raw.channel)
}

/// One message off `conversations.history` or `conversations.replies`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlackHistoryMessage {
    pub ts: String,
    pub user: Option<String>,
    pub text: String,
    /// `None` on a message with no thread at all. Equal to `ts` on a
    /// thread's parent, and the parent's `ts` on a reply.
    pub thread_ts: Option<String>,
    /// Non-zero on a parent whose thread has replies.
    pub reply_count: u32,
    /// A bot's own display name, which rides the message: free where a
    /// human's id has to be looked up.
    pub bot_name: Option<String>,
    /// Set on a reply, carrying the parent's author, and absent on a
    /// parent. This, not `thread_ts`, is what marks a reply: a parent
    /// carries `thread_ts` too.
    pub parent_user_id: Option<String>,
    /// A parent's newest reply `ts`. Absent on a message with no replies.
    pub latest_reply: Option<String>,
    /// The `ts` of the message's newest edit, absent on one never edited.
    /// This is the whole of what an edit looks like on this read path:
    /// `conversations.history` sends the message it always was, with the
    /// new text and this object. `message_changed` and `message_deleted`
    /// are Events API shapes the sweep never sees, and a deleted message
    /// is simply absent from history - so deletion has no frame here to
    /// decide on. A thread reply's correction below the cursor is reached
    /// by the thread's periodic whole read, which judges it against the
    /// edit watermark rather than the cursor; a top-level edit behind the
    /// newest page is outside the one-page window the sweep reads, and
    /// reaching it would take a read that walks back to its `ts` range (see
    /// [`SlackApi::history`]).
    pub edited: Option<String>,
    /// Files shared on the message, ids and all.
    pub files: Vec<SlackFile>,
}

/// One page of a conversation's messages. Both `conversations.history` and
/// `conversations.replies` answer with this shape.
#[derive(Debug)]
pub struct MessagePage {
    pub messages: Vec<SlackHistoryMessage>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawMessagePage {
    #[serde(default)]
    messages: Vec<RawWireMessage>,
    #[serde(default)]
    response_metadata: Metadata,
}

#[derive(Debug, Deserialize)]
struct RawWireMessage {
    ts: String,
    #[serde(default)]
    user: Option<String>,
    #[serde(default)]
    text: String,
    #[serde(default)]
    thread_ts: Option<String>,
    #[serde(default)]
    reply_count: u32,
    #[serde(default)]
    bot_profile: Option<BotProfile>,
    #[serde(default)]
    parent_user_id: Option<String>,
    #[serde(default)]
    latest_reply: Option<String>,
    #[serde(default)]
    edited: Option<RawEdited>,
    #[serde(default)]
    files: Vec<SlackFile>,
}

/// The wire's `edited` object. Only the edit's own `ts` is decision-bearing:
/// whose edit it was changes nothing the sweep decides.
#[derive(Debug, Deserialize)]
struct RawEdited {
    #[serde(default)]
    ts: Option<String>,
}

/// A bot message's own profile. `name` is the app's name, which is the
/// only display name a bot message carries.
#[derive(Debug, Deserialize)]
struct BotProfile {
    #[serde(default)]
    name: Option<String>,
}

/// Split out of the async path so the decode is testable without HTTP.
fn decode_message_page(method: &str, body: &str) -> Result<MessagePage, SlackError> {
    let raw: RawMessagePage = decode_envelope(method, body)?;
    let cursor = (!raw.response_metadata.next_cursor.is_empty())
        .then_some(raw.response_metadata.next_cursor);
    let messages = raw
        .messages
        .into_iter()
        .map(|message| SlackHistoryMessage {
            ts: message.ts,
            user: message.user,
            text: message.text,
            thread_ts: message.thread_ts,
            reply_count: message.reply_count,
            bot_name: message.bot_profile.and_then(|profile| profile.name),
            parent_user_id: message.parent_user_id,
            latest_reply: message.latest_reply,
            edited: message.edited.and_then(|edited| edited.ts),
            files: message.files,
        })
        .collect();
    Ok(MessagePage { messages, next_cursor: cursor })
}

/// The params `conversations.history` is called with. Slack calls the newest
/// bound `latest`, and both bounds are exclusive.
fn history_params(
    channel: &str,
    oldest: Option<&str>,
    newest: Option<&str>,
    limit: u32,
    cursor: Option<&str>,
) -> Vec<(&'static str, String)> {
    let mut params = vec![("channel", channel.to_owned()), ("limit", limit.to_string())];
    if let Some(oldest) = oldest {
        params.push(("oldest", oldest.to_owned()));
    }
    if let Some(newest) = newest {
        params.push(("latest", newest.to_owned()));
    }
    if let Some(cursor) = cursor {
        params.push(("cursor", cursor.to_owned()));
    }
    params
}

/// Slack's page ceiling for `users.list`.
const USER_PAGE_LIMIT: u32 = 200;

/// A cursor Slack hands back unchanged must not spin the user walk forever:
/// at 200 per page this is far past any real workspace, and the failure mode
/// is an endless request loop against a rate-limited API.
const MAX_USER_PAGES: usize = 100;

/// One page of `users.list`, with Slack's empty last-page cursor normalised
/// the way the conversations page is.
#[derive(Debug)]
struct UsersPage {
    members: Vec<SlackUser>,
    next_cursor: Option<String>,
}

/// Split out of the async path so the decode is testable without HTTP.
fn decode_users_page(body: &str) -> Result<UsersPage, SlackError> {
    #[derive(Deserialize)]
    struct RawUsersPage {
        #[serde(default)]
        members: Vec<SlackUser>,
        #[serde(default)]
        response_metadata: Metadata,
    }
    let raw: RawUsersPage = decode_envelope("users.list", body)?;
    let cursor = (!raw.response_metadata.next_cursor.is_empty())
        .then_some(raw.response_metadata.next_cursor);
    Ok(UsersPage { members: raw.members, next_cursor: cursor })
}

/// One page of `users.list`. The walk is split from the HTTP client so its
/// page cap is reachable from a double that never stops handing back a
/// cursor.
#[async_trait::async_trait]
trait UsersPages: Send + Sync {
    async fn users_page(&self, cursor: Option<&str>) -> Result<UsersPage, SlackError>;
}

#[async_trait::async_trait]
impl UsersPages for SlackClient {
    async fn users_page(&self, cursor: Option<&str>) -> Result<UsersPage, SlackError> {
        let mut params = vec![("limit", USER_PAGE_LIMIT.to_string())];
        if let Some(cursor) = cursor {
            params.push(("cursor", cursor.to_owned()));
        }
        let body = self.call_text("users.list", &params).await?;
        decode_users_page(&body)
    }
}

/// Every member in the workspace, following the cursor. A cursor that never
/// ends returns what was read, the way the history and reply walks do,
/// rather than failing the whole lookup.
async fn walk_users(pages: &dyn UsersPages) -> Result<Vec<SlackUser>, SlackError> {
    let mut out = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..MAX_USER_PAGES {
        let page = pages.users_page(cursor.as_deref()).await?;
        out.extend(page.members);
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => return Ok(out),
        }
    }
    tracing::warn!(
        target: "forge_tools::slack",
        event_name = "slack_users_list_cursor_stuck",
        pages = MAX_USER_PAGES,
        users = out.len(),
        "users.list kept handing back a cursor; stopping the walk",
    );
    Ok(out)
}

/// The API's ceiling for one search page.
const SEARCH_COUNT_CAP: u32 = 100;

/// The params `search.messages` is always called with. `sort=timestamp`
/// because the default is relevance, which during the probe ranked a
/// 22-hour-old match above a 2.6-hour-old one.
fn search_params(query: &str, count: u32) -> Vec<(&'static str, String)> {
    vec![
        ("query", query.to_owned()),
        ("sort", "timestamp".to_owned()),
        ("count", count.min(SEARCH_COUNT_CAP).to_string()),
    ]
}

/// One page of `search.messages`, newest first.
#[derive(Debug, Default)]
pub struct SearchPage {
    pub matches: Vec<SlackSearchMatch>,
    pub next_cursor: Option<String>,
}

/// Split out of the async path so the decode is testable without HTTP.
fn decode_search(body: &str) -> Result<SearchPage, SlackError> {
    #[derive(Default, Deserialize)]
    struct SearchMessages {
        #[serde(default)]
        matches: Vec<RawMatch>,
        #[serde(default)]
        next_cursor: String,
    }
    #[derive(Default, Deserialize)]
    struct SearchPayload {
        #[serde(default)]
        messages: SearchMessages,
    }
    #[derive(Deserialize)]
    struct RawMatch {
        ts: String,
        #[serde(default)]
        text: String,
        channel: RawChannel,
        #[serde(default)]
        username: Option<String>,
        /// The author's id, which the delivered block carries - `username`
        /// is only a handle.
        #[serde(default)]
        user: Option<String>,
        #[serde(default)]
        thread_ts: Option<String>,
        #[serde(default)]
        files: Vec<SlackFile>,
    }
    #[derive(Deserialize)]
    struct RawChannel {
        id: String,
        #[serde(default)]
        name: Option<String>,
    }

    let payload: SearchPayload = decode_envelope("search.messages", body)?;
    let next_cursor =
        (!payload.messages.next_cursor.is_empty()).then_some(payload.messages.next_cursor);
    let matches = payload
        .messages
        .matches
        .into_iter()
        .map(|hit| SlackSearchMatch {
            ts: hit.ts,
            text: hit.text,
            conversation_id: hit.channel.id,
            conversation_name: hit.channel.name,
            username: hit.username,
            user: hit.user,
            thread_ts: hit.thread_ts,
            files: hit.files,
        })
        .collect();
    Ok(SearchPage { matches, next_cursor })
}

/// Split out of the async path so the decode is testable without HTTP.
fn decode_user(body: &str) -> Result<SlackUser, SlackError> {
    #[derive(Deserialize)]
    struct Wrapper {
        user: SlackUser,
    }
    let wrapper: Wrapper = decode_envelope("users.info", body)?;
    Ok(wrapper.user)
}

/// Split out of the async path so the decode is testable without HTTP.
fn decode_file(body: &str) -> Result<SlackFile, SlackError> {
    #[derive(Deserialize)]
    struct Wrapper {
        file: SlackFile,
    }
    let wrapper: Wrapper = decode_envelope("files.info", body)?;
    Ok(wrapper.file)
}

/// Split out of the async path so the decode is testable without HTTP.
fn decode_pins(body: &str) -> Result<Vec<SlackPin>, SlackError> {
    #[derive(Deserialize)]
    struct Wrapper {
        #[serde(default)]
        items: Vec<SlackPin>,
    }
    let wrapper: Wrapper = decode_envelope("pins.list", body)?;
    Ok(wrapper.items)
}

/// Split out of the async path so the decode is testable without HTTP.
fn decode_bookmarks(body: &str) -> Result<Vec<SlackBookmark>, SlackError> {
    #[derive(Deserialize)]
    struct Wrapper {
        #[serde(default)]
        bookmarks: Vec<SlackBookmark>,
    }
    let wrapper: Wrapper = decode_envelope("bookmarks.list", body)?;
    Ok(wrapper.bookmarks)
}

impl SlackClient {
    pub fn new(http: reqwest::Client, token: String) -> Self {
        Self { http, token }
    }

    /// POST one Web API method. Slack is uniform here, so one helper
    /// covers every call the connector makes.
    pub async fn call<T: DeserializeOwned>(
        &self,
        method: &str,
        params: &[(&str, String)],
    ) -> Result<T, SlackError> {
        let body = self.call_text(method, params).await?;
        decode_envelope(method, &body)
    }

    /// POST one Web API method and hand back the body undecoded, for the
    /// callers whose decode needs the raw text rather than one envelope.
    async fn call_text(
        &self,
        method: &str,
        params: &[(&str, String)],
    ) -> Result<String, SlackError> {
        let url = format!("{API_ROOT}/{method}");
        let response = self
            .http
            .post(&url)
            .bearer_auth(&self.token)
            .header(reqwest::header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(encode_form(params))
            // Per request, not on the client: a file body's transfer is
            // not a Web API call and keeps its own behaviour.
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await
            .map_err(|err| SlackError::Transport {
                method: method.to_owned(),
                detail: err.to_string(),
            })?;

        let status = response.status();
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            return Err(SlackError::RateLimited {
                method: method.to_owned(),
                retry_after: retry_delay(retry_after_of(&response)),
            });
        }

        let body = response.text().await.map_err(|err| SlackError::Transport {
            method: method.to_owned(),
            detail: err.to_string(),
        })?;
        if !status.is_success() {
            return Err(status_failure(method, status, &body));
        }
        Ok(body)
    }

    /// Who this token belongs to. The first thing to prove on a new workspace.
    pub async fn auth_test(&self) -> Result<AuthTest, SlackError> {
        self.call("auth.test", &[]).await
    }

    /// One page of a conversation's history. Each bound is omitted entirely
    /// when absent: Slack treats an empty `oldest` differently from an
    /// absent one.
    pub async fn history(
        &self,
        channel: &str,
        oldest: Option<&str>,
        newest: Option<&str>,
        limit: u32,
        cursor: Option<&str>,
    ) -> Result<MessagePage, SlackError> {
        let params = history_params(channel, oldest, newest, limit, cursor);
        let body = self.call_text("conversations.history", &params).await?;
        decode_message_page("conversations.history", &body)
    }

    /// One page of a thread's replies. Slack repeats the parent on every
    /// page, so the caller dedupes by `ts`.
    pub async fn replies(
        &self,
        channel: &str,
        ts: &str,
        oldest: Option<&str>,
        limit: u32,
        cursor: Option<&str>,
    ) -> Result<MessagePage, SlackError> {
        let mut params = vec![
            ("channel", channel.to_owned()),
            ("ts", ts.to_owned()),
            ("limit", limit.to_string()),
        ];
        if let Some(oldest) = oldest {
            params.push(("oldest", oldest.to_owned()));
        }
        if let Some(cursor) = cursor {
            params.push(("cursor", cursor.to_owned()));
        }
        let body = self.call_text("conversations.replies", &params).await?;
        decode_message_page("conversations.replies", &body)
    }

    /// Post one message, as a root or into an existing thread. Returns the
    /// posted message's `ts`.
    pub async fn post_message(
        &self,
        channel: &str,
        text: &str,
        thread_ts: Option<&str>,
    ) -> Result<PostedMessage, SlackError> {
        let mut params = vec![("channel", channel.to_owned()), ("text", text.to_owned())];
        if let Some(thread_ts) = thread_ts {
            params.push(("thread_ts", thread_ts.to_owned()));
        }
        self.call("chat.postMessage", &params).await
    }

    /// Replace the text of one of the user's own messages. Slack drops
    /// existing blocks when `text` is sent without them, which is what
    /// this connector wants: one text body, no stale block.
    pub async fn update_message(
        &self,
        channel: &str,
        ts: &str,
        text: &str,
    ) -> Result<(), SlackError> {
        let params =
            vec![("channel", channel.to_owned()), ("ts", ts.to_owned()), ("text", text.to_owned())];
        let _: serde_json::Value = self.call("chat.update", &params).await?;
        Ok(())
    }

    /// Delete one of the user's own messages.
    pub async fn delete_message(&self, channel: &str, ts: &str) -> Result<(), SlackError> {
        let params = vec![("channel", channel.to_owned()), ("ts", ts.to_owned())];
        let _: serde_json::Value = self.call("chat.delete", &params).await?;
        Ok(())
    }

    /// Add or remove one reaction. `reactions.remove` requires being the
    /// original reaction's author.
    pub async fn set_reaction(
        &self,
        channel: &str,
        ts: &str,
        name: &str,
        add: bool,
    ) -> Result<(), SlackError> {
        let method = if add { "reactions.add" } else { "reactions.remove" };
        let params = vec![
            ("channel", channel.to_owned()),
            ("timestamp", ts.to_owned()),
            ("name", name.to_owned()),
        ];
        let _: serde_json::Value = self.call(method, &params).await?;
        Ok(())
    }

    /// GET an absolute URL with the bearer attached. Slack's private file
    /// URLs answer 403 without it, and byte-identically with it.
    pub async fn get_bytes(&self, url: &str) -> Result<Vec<u8>, SlackError> {
        let response = self.http.get(url).bearer_auth(&self.token).send().await.map_err(|err| {
            SlackError::Transport { method: "download".to_owned(), detail: err.to_string() }
        })?;
        if response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
            return Err(SlackError::RateLimited {
                method: "download".to_owned(),
                retry_after: retry_delay(retry_after_of(&response)),
            });
        }
        let status = response.status();
        let bytes = response.bytes().await.map_err(|err| SlackError::Transport {
            method: "download".to_owned(),
            detail: err.to_string(),
        })?;
        if !status.is_success() {
            // A non-success body is an error page, never a file: treating
            // it as bytes would write an HTML 403 to disk as the file.
            return Err(SlackError::Transport {
                method: "download".to_owned(),
                detail: format!("HTTP {status}"),
            });
        }
        Ok(bytes.to_vec())
    }

    /// POST raw bytes to an absolute URL. Deliberately no bearer: the
    /// upload URL is pre-signed, and it is not the Web API host.
    pub async fn post_bytes(&self, url: &str, body: Vec<u8>) -> Result<(), SlackError> {
        let response = self.http.post(url).body(body).send().await.map_err(|err| {
            SlackError::Transport { method: "upload".to_owned(), detail: err.to_string() }
        })?;
        let status = response.status();
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            return Err(SlackError::RateLimited {
                method: "upload".to_owned(),
                retry_after: retry_delay(retry_after_of(&response)),
            });
        }
        if !status.is_success() {
            return Err(SlackError::Transport {
                method: "upload".to_owned(),
                detail: format!("HTTP {status}"),
            });
        }
        Ok(())
    }

    /// `files.info` for one file id.
    pub async fn file_info(&self, id: &str) -> Result<SlackFile, SlackError> {
        let params = vec![("file", id.to_owned())];
        let body = self.call_text("files.info", &params).await?;
        decode_file(&body)
    }

    /// `files.getUploadURLExternal`: the pre-signed URL to POST the bytes
    /// to, plus the file id the completion call needs.
    pub async fn get_upload_url(
        &self,
        name: &str,
        length: usize,
    ) -> Result<(String, String), SlackError> {
        #[derive(Deserialize)]
        struct UploadTarget {
            upload_url: String,
            file_id: String,
        }
        let params = vec![("filename", name.to_owned()), ("length", length.to_string())];
        let target: UploadTarget = self.call("files.getUploadURLExternal", &params).await?;
        Ok((target.upload_url, target.file_id))
    }

    /// `files.completeUploadExternal`. It can be called once only, and the
    /// file is discarded if it never is.
    pub async fn complete_upload(
        &self,
        file_id: &str,
        channel: &str,
        thread_ts: Option<&str>,
    ) -> Result<Vec<SlackFile>, SlackError> {
        #[derive(Deserialize)]
        struct Uploaded {
            #[serde(default)]
            files: Vec<SlackFile>,
        }
        let files = serde_json::json!([{ "id": file_id }]).to_string();
        let mut params = vec![("files", files), ("channel_id", channel.to_owned())];
        if let Some(thread_ts) = thread_ts {
            params.push(("thread_ts", thread_ts.to_owned()));
        }
        let uploaded: Uploaded = self.call("files.completeUploadExternal", &params).await?;
        Ok(uploaded.files)
    }

    /// `search.messages`. Matches text; it cannot find every message that
    /// mentions a user, which is what the mention subscription is for.
    pub async fn search_messages(
        &self,
        query: &str,
        count: u32,
        cursor: Option<&str>,
    ) -> Result<SearchPage, SlackError> {
        let mut params = search_params(query, count);
        if let Some(cursor) = cursor {
            params.push(("cursor", cursor.to_owned()));
        }
        let body = self.call_text("search.messages", &params).await?;
        decode_search(&body)
    }

    /// `users.info` for one user id.
    pub async fn user_info(&self, user: &str) -> Result<SlackUser, SlackError> {
        let params = vec![("user", user.to_owned())];
        let body = self.call_text("users.info", &params).await?;
        decode_user(&body)
    }

    /// Every member in the workspace, following the cursor. Slack has no
    /// server-side name search, so a resolver reads the directory and
    /// matches locally.
    pub async fn list_users(&self) -> Result<Vec<SlackUser>, SlackError> {
        walk_users(self).await
    }

    /// `pins.list` for one conversation.
    pub async fn pins(&self, channel: &str) -> Result<Vec<SlackPin>, SlackError> {
        let params = vec![("channel", channel.to_owned())];
        let body = self.call_text("pins.list", &params).await?;
        decode_pins(&body)
    }

    /// `bookmarks.list` for one conversation. The param is `channel_id`
    /// here against `channel` on pins.list.
    pub async fn bookmarks(&self, channel: &str) -> Result<Vec<SlackBookmark>, SlackError> {
        let params = vec![("channel_id", channel.to_owned())];
        let body = self.call_text("bookmarks.list", &params).await?;
        decode_bookmarks(&body)
    }

    /// `conversations.info` for one conversation: what a classless event
    /// needs when the listing cache does not name its conversation.
    pub async fn conversation_info(&self, channel: &str) -> Result<SlackConversation, SlackError> {
        let params = vec![("channel", channel.to_owned())];
        let body = self.call_text("conversations.info", &params).await?;
        decode_conversation_info(&body)
    }

    /// Every conversation the token's user is a member of, paging to the end,
    /// with the pages the walk spent.
    pub async fn list_conversations(&self) -> Result<(Vec<SlackConversation>, usize), SlackError> {
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        let mut pages = 0;
        loop {
            let mut params =
                vec![("types", CONVERSATION_TYPES.to_owned()), ("limit", "200".to_owned())];
            if let Some(cursor) = &cursor {
                params.push(("cursor", cursor.clone()));
            }
            let body = self.call_text("users.conversations", &params).await?;
            let page = decode_conversations_page(&body)?;
            out.extend(page.conversations);
            pages += 1;
            match page.next_cursor {
                // The page cap is a hard end on this read: the method is the
                // trait default and the live-test fallback, and the sweep's
                // bounded walk (with its resumable cursor and its
                // workspace-named cap line) is the path a pass takes.
                Some(_) if pages >= MAX_CONVERSATION_PAGES => return Ok((out, pages)),
                Some(next) => cursor = Some(next),
                None => return Ok((out, pages)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use forge_primitives::slack::{
        DEFAULT_DM_POLL_SECONDS, DEFAULT_POLL_SECONDS, MIN_DM_POLL_SECONDS, MIN_POLL_SECONDS,
        SlackFileShares, SlackThreadRecord,
    };
    use std::collections::HashMap;

    /// Runs one future under a capturing subscriber and answers its output
    /// beside the log. The guard spans the await: a current-thread test
    /// stays on its thread, so the dispatcher holds for every poll.
    async fn captured<F: std::future::Future>(future: F) -> (F::Output, String) {
        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .finish();
        let dispatcher = tracing::Dispatch::new(subscriber);
        let guard = tracing::dispatcher::set_default(&dispatcher);
        let output = future.await;
        drop(guard);
        let log = String::from_utf8(capture.0.lock().expect("lock").clone()).expect("utf-8");
        (output, log)
    }

    /// Pinned against literals, not against `RETRY_FALLBACK` / `RETRY_CAP`:
    /// asserting the output equals the constant the function itself applies
    /// holds for any value, so it cannot catch a changed cap.
    #[test]
    fn retry_delay_honours_the_header_and_floors_absurd_values() {
        assert_eq!(retry_delay(Some(7)), Duration::from_secs(7), "an honest header is honoured");
        assert_eq!(retry_delay(None), Duration::from_secs(5), "a missing header falls back");
        // A hostile or broken header must not park the pump for an hour.
        assert_eq!(
            retry_delay(Some(100_000)),
            Duration::from_secs(60),
            "an absurd header is capped"
        );
        // `Retry-After: 0` is legal, and retrying immediately is the one
        // thing the header asked us not to do.
        assert_eq!(retry_delay(Some(0)), Duration::from_secs(1), "a zero header still waits");
    }

    #[test]
    fn a_gateway_failure_reports_the_status_and_a_bounded_body_prefix() {
        let mut body = "bad gateway from the edge".to_owned();
        body.push_str(&"x".repeat(1000));
        let err = status_failure("users.conversations", reqwest::StatusCode::BAD_GATEWAY, &body);
        match err {
            SlackError::Transport { method, detail } => {
                assert!(detail.contains("502"), "the status is named, got: {detail}");
                assert!(detail.contains("bad gateway"), "the body prefix is carried: {detail}");
                assert!(detail.len() < 300, "the body is bounded, got {} chars", detail.len());
                assert_eq!(method, "users.conversations");
            }
            other => panic!("wrong variant: {other:?}"),
        }
    }

    #[test]
    fn an_ok_false_envelope_is_an_api_error_not_a_decode_error() {
        let body = r#"{"ok":false,"error":"missing_scope","needed":"search:read.public"}"#;
        let err = decode_envelope::<serde_json::Value>("conversations.history", body)
            .expect_err("ok:false must be an error");
        match err {
            SlackError::Api { method, error, needed } => {
                assert_eq!(method, "conversations.history");
                assert_eq!(error, "missing_scope");
                assert_eq!(needed.as_deref(), Some("search:read.public"));
            }
            other => panic!("wrong variant: {other:?}"),
        }
    }

    /// `auth.test` is where forge learns the token's own user id. The id,
    /// not the handle: the mention sweep queries it and the thread walk
    /// reads participation from it, so a handle-only probe would silently
    /// stop both.
    #[test]
    fn auth_test_yields_the_tokens_own_user_id() {
        let body = r#"{"ok":true,"team":"acme","user":"alex","team_id":"T1","user_id":"U123","url":"https://x.slack.com/"}"#;
        let auth: AuthTest = decode_envelope("auth.test", body).expect("decodes");
        assert_eq!(auth.user_id, "U123", "the id is what the filters compare");
    }

    #[test]
    fn an_ok_true_envelope_decodes_its_payload() {
        let body = r#"{"ok":true,"team":"Acme","user":"alex","team_id":"T1","user_id":"U1","url":"https://x.slack.com/"}"#;
        let got: AuthTest = decode_envelope("auth.test", body).expect("decodes");
        assert_eq!(got.team_id, "T1", "the flattened payload carries team_id");
        assert_eq!(got.user, "alex", "the flattened payload carries user");
    }

    /// **A walk that outlives its budget stops at a page cursor instead of
    /// failing or restarting (#3209).** The budget is derived from the page
    /// cap; a directory wider than one pass's allowance resumes where it
    /// stopped and the next pass carries on from there.
    #[tokio::test(start_paused = true)]
    async fn a_directory_walk_past_its_budget_resumes_at_its_cursor() {
        let walk = walk_directory(None, Duration::ZERO, |cursor| async move {
            Ok(match cursor.as_deref() {
                None => (vec![conversation_channel("C1", "one")], Some("p2".to_owned())),
                Some("p2") => (vec![conversation_channel("C2", "two")], Some("p3".to_owned())),
                _ => (vec![conversation_channel("C3", "three")], None),
            })
        })
        .await
        .expect("the walk stops at its budget");
        assert_eq!(walk.conversations.len(), 1, "one page was walked");
        assert_eq!(walk.pages, 1, "and charged");
        assert_eq!(walk.resume.as_deref(), Some("p2"), "the next pass resumes at the cursor");
    }

    /// A whole directory inside the budget comes back complete, with no
    /// resume cursor.
    #[tokio::test(start_paused = true)]
    async fn a_directory_walk_inside_its_budget_completes() {
        let walk = walk_directory(None, Duration::from_secs(60), |cursor| async move {
            Ok(if cursor.is_none() {
                (vec![conversation_channel("C1", "one")], Some("p2".to_owned()))
            } else {
                (vec![conversation_channel("C2", "two")], None)
            })
        })
        .await
        .expect("the walk completes");
        assert_eq!(walk.conversations.len(), 2, "both pages are kept");
        assert_eq!(walk.pages, 2, "both are charged");
        assert_eq!(walk.resume, None, "a complete walk leaves nothing to resume");
    }

    /// **The budget is a duration, not a page count.** A slow page that
    /// spends it stops the walk at the cursor, and every page that ran is
    /// kept and charged.
    #[tokio::test(start_paused = true)]
    async fn a_slow_directory_page_spends_the_walks_budget() {
        let walk = walk_directory(None, Duration::from_secs(100), |cursor| async move {
            tokio::time::sleep(Duration::from_secs(60)).await;
            Ok(if cursor.is_none() {
                (vec![conversation_channel("C1", "one")], Some("p2".to_owned()))
            } else {
                (vec![conversation_channel("C2", "two")], Some("p3".to_owned()))
            })
        })
        .await
        .expect("the walk stops after the page that spent it");
        assert_eq!(walk.pages, 2, "the slow second page still counts");
        assert_eq!(walk.conversations.len(), 2, "and its conversations are kept");
        assert_eq!(walk.resume.as_deref(), Some("p3"), "the rest resumes next pass");
    }

    /// **A repeated cursor is not a position.** A server that hands back a
    /// cursor the walk already used cannot advance, so the walk stops with
    /// nothing to resume (the next pass starts from the head) and names the
    /// stop, instead of walking the same pages forever.
    #[tokio::test(start_paused = true)]
    async fn a_repeated_cursor_stops_the_walk() {
        let walk = walk_directory(None, Duration::from_secs(60), |_cursor| async move {
            Ok((vec![conversation_channel("C1", "one")], Some("same".to_owned())))
        })
        .await
        .expect("the walk stops");
        assert_eq!(walk.pages, 2, "the repeated second cursor ends it");
        assert_eq!(walk.resume, None, "and there is nothing to resume");
        assert_eq!(walk.stop, WalkStop::Stuck, "the stop reason is the repeat");
    }

    /// **The page cap resumes the rest of the directory.** A fresh cursor at
    /// the cap is a position, not a stuck server: the walk hands it back so
    /// a directory wider than the cap is read across passes.
    #[tokio::test(start_paused = true)]
    async fn a_walk_at_the_page_cap_resumes_at_its_cursor() {
        let page = std::sync::atomic::AtomicUsize::new(0);
        let walk = walk_directory(None, Duration::MAX, |_cursor| {
            let page = &page;
            async move {
                let next = page.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                Ok((vec![conversation_channel("C1", "one")], Some(format!("c{next}"))))
            }
        })
        .await
        .expect("the walk stops at the cap");
        assert_eq!(walk.pages, MAX_CONVERSATION_PAGES, "the cap ends this slice");
        assert_eq!(walk.stop, WalkStop::PageCap, "as a resumable stop");
        assert_eq!(walk.resume.as_deref(), Some("c200"), "and the cursor resumes the rest");
    }

    /// **An unrepresentable budget is no deadline, not a panic.** A caller
    /// passing `Duration::MAX` gets the whole walk, where a plain
    /// `Instant + Duration` panics on the overflow.
    #[tokio::test(start_paused = true)]
    async fn a_max_budget_walks_without_a_deadline() {
        let walk = walk_directory(None, Duration::MAX, |cursor| async move {
            Ok(if cursor.is_none() {
                (vec![conversation_channel("C1", "one")], Some("p2".to_owned()))
            } else {
                (vec![conversation_channel("C2", "two")], None)
            })
        })
        .await
        .expect("the walk completes");
        assert_eq!(walk.pages, 2, "both pages are walked");
        assert_eq!(walk.resume, None, "and the walk is complete");
    }

    /// `conversations.info` nests the conversation under `channel`: the
    /// real envelope is decoded, and a DM's class and partner are what the
    /// classless-event lookup reads.
    #[test]
    fn conversations_info_decodes_the_nested_channel_envelope() {
        let body = r#"{
          "ok": true,
          "channel": {
            "id": "D1",
            "name": "directmessage",
            "is_channel": false,
            "is_private": true,
            "is_im": true,
            "is_mpim": false,
            "is_archived": false,
            "user": "U9"
          }
        }"#;
        let found = decode_conversation_info(body).expect("the real envelope decodes");
        assert_eq!(found.id, "D1");
        assert!(found.is_im, "the DM class is what the lookup exists for");
        assert!(found.is_private);
        assert_eq!(found.user.as_deref(), Some("U9"), "a DM keeps its partner");
    }

    /// **A directory walk that dies mid-walk keeps its pages and resumes at
    /// the failed page's cursor.** Dropping them would re-walk every
    /// completed page, uncounted, on the next pass.
    #[tokio::test(start_paused = true)]
    async fn a_directory_walk_error_keeps_its_pages_and_resumes_at_its_cursor() {
        let walk = walk_directory(None, Duration::from_secs(60), |cursor| async move {
            match cursor.as_deref() {
                None => Ok((vec![conversation_channel("C1", "one")], Some("p2".to_owned()))),
                _ => Err(SlackError::Transport {
                    method: "users.conversations".to_owned(),
                    detail: "the connection reset".to_owned(),
                }),
            }
        })
        .await
        .err()
        .expect("the failed page is an error");

        assert_eq!(walk.conversations.len(), 1, "the completed page is kept");
        assert_eq!(walk.pages, 1, "and charged");
        assert_eq!(walk.resume.as_deref(), Some("p2"), "the failed page's cursor resumes the walk");
        assert!(walk.attempted, "the failed attempt is charged by the caller");
    }

    #[test]
    fn list_conversations_decodes_mixed_types_and_keeps_the_cursor() {
        let body = r#"{
          "ok": true,
          "channels": [
            {"id":"C1","name":"general","is_channel":true},
            {"id":"D1","is_im":true,"user":"U9"},
            {"id":"G1","name":"secret","is_private":true}
          ],
          "response_metadata": {"next_cursor": "abc123"}
        }"#;
        let page = decode_conversations_page(body).expect("decodes");
        assert_eq!(page.conversations.len(), 3, "every channel in the page is kept");
        assert_eq!(page.conversations[1].user.as_deref(), Some("U9"), "a DM keeps its partner");
        assert_eq!(page.next_cursor.as_deref(), Some("abc123"), "a non-empty cursor pages on");

        let empty = decode_conversations_page(
            r#"{"ok":true,"channels":[],"response_metadata":{"next_cursor":""}}"#,
        )
        .expect("an empty cursor means the last page");
        assert_eq!(empty.next_cursor, None, "an empty cursor ends the walk");
    }

    #[test]
    fn purpose_and_topic_decode_and_a_dm_omits_them() {
        let page = decode_conversations_page(
            r#"{"ok":true,"channels":[{"id":"C1","name":"general","is_channel":true,
                "purpose":{"value":"Deploy chatter","creator":"U1","last_set":1700000000},
                "topic":{"value":"release coordination"}}]}"#,
        )
        .expect("decodes");
        let channel = &page.conversations[0];
        assert_eq!(
            channel.purpose.as_ref().expect("a channel carries its purpose").value,
            "Deploy chatter",
        );
        assert_eq!(
            channel.topic.as_ref().expect("a channel carries its topic").value,
            "release coordination",
            "only the value is read; the metadata stays behind",
        );

        let dm = decode_conversations_page(r#"{"ok":true,"channels":[{"id":"D1","is_im":true}]}"#)
            .expect("decodes");
        assert!(
            dm.conversations[0].purpose.is_none() && dm.conversations[0].topic.is_none(),
            "a DM carries neither object",
        );
    }

    #[test]
    fn pins_list_decodes_the_pinned_rows() {
        let body = r#"{"ok":true,"items":[
            {"type":"message","created":1700000000,"created_by":"U1",
             "message":{"type":"message","ts":"1700000000.000100","user":"U2",
                        "text":"the pinned text"}}]}"#;
        let pins = decode_pins(body).expect("decodes");
        assert_eq!(pins.len(), 1, "one row per pinned message");
        let message = pins[0].message.as_ref().expect("a pin carries its message");
        assert_eq!(message.ts, "1700000000.000100", "the ts survives verbatim");
        assert_eq!(message.text, "the pinned text");
        assert_eq!(message.user.as_deref(), Some("U2"));
        assert_eq!(pins[0].created_by.as_deref(), Some("U1"), "who pinned it comes along");
    }

    #[test]
    fn bookmarks_list_decodes_the_saved_links() {
        let body = r#"{"ok":true,"bookmarks":[
            {"id":"Bk1","type":"link","channel_id":"C1","title":"Runbook",
             "link":"https://example.com","date_created":1700000000}]}"#;
        let bookmarks = decode_bookmarks(body).expect("decodes");
        assert_eq!(bookmarks.len(), 1);
        assert_eq!(bookmarks[0].id, "Bk1");
        assert_eq!(bookmarks[0].title.as_deref(), Some("Runbook"));
        assert_eq!(bookmarks[0].link.as_deref(), Some("https://example.com"));
    }

    /// The input class a message body actually contains, and the class a
    /// hand-rolled encoder silently splits a parameter on.
    #[test]
    fn encode_form_escapes_what_a_message_body_carries() {
        let encoded = encode_form(&[("text", "a&b=c+d\ncafé".to_owned())]);
        assert_eq!(encoded, "text=a%26b%3Dc%2Bd%0Acaf%C3%A9");
        assert_eq!(
            encode_form(&[("text", "two words".to_owned())]),
            "text=two+words",
            "a space is a form `+`, not %20"
        );
    }

    #[test]
    fn encode_form_keeps_an_empty_value_and_emits_nothing_for_no_params() {
        assert_eq!(encode_form(&[]), "", "no params is an empty body");
        assert_eq!(
            encode_form(&[("cursor", String::new())]),
            "cursor=",
            "an empty value still emits its name"
        );
    }

    fn sub_for(target: SlackSubscriptionTarget) -> SlackSubscription {
        SlackSubscription {
            id: uuid::Uuid::new_v4(),
            workspace: "acme".to_owned(),
            project: "forge".to_owned(),
            team_role: None,
            target,
            created_at: std::time::SystemTime::UNIX_EPOCH,
        }
    }

    fn conversation_channel(id: &str, name: &str) -> SlackConversation {
        SlackConversation {
            id: id.to_owned(),
            name: Some(name.to_owned()),
            is_channel: true,
            is_private: false,
            is_im: false,
            is_mpim: false,
            is_archived: false,
            user: None,
            purpose: None,
            topic: None,
        }
    }

    fn conversation_im(id: &str, user: &str) -> SlackConversation {
        SlackConversation {
            id: id.to_owned(),
            name: None,
            is_channel: false,
            is_private: false,
            is_im: true,
            is_mpim: false,
            is_archived: false,
            user: Some(user.to_owned()),
            purpose: None,
            topic: None,
        }
    }

    #[test]
    fn a_mention_is_the_literal_token_and_nothing_looser() {
        assert!(mentions("hey <@U123> look", "U123"));
        assert!(!mentions("hey U123 look", "U123"), "a bare id is not a mention");
        assert!(!mentions("hey <@U1234> look", "U123"), "a longer id must not match");
        assert!(mentions("<@U123>", "U123"), "a mention with no surrounding text still counts");
    }

    /// A message forge did not post: nothing in the outbound ledger.
    fn not_ours(_ts: &str, _owner: &SlackThreadOwner) -> bool {
        false
    }

    /// A message forge posted: every ts is in the outbound ledger.
    fn ours(_ts: &str, _owner: &SlackThreadOwner) -> bool {
        true
    }

    /// A ledgered post is refused for the session that posted it alone. A
    /// second session watching the same conversation still receives it, so a
    /// shared channel reads whole on both sides.
    #[test]
    fn a_ledgered_post_is_refused_for_its_poster_and_wanted_by_another_session() {
        let poster = thread_owner("forge", Some("tester"));
        let channel = conversation_channel("C1", "general");
        let own_post =
            |ts: &str, owner: &SlackThreadOwner| ts == "1700000000.000100" && owner == &poster;

        let poster_sub = vec![sub_conversation_owned_by("acme", "forge", Some("tester"), "C1")];
        assert!(
            !wants(
                &poster_sub,
                &channel,
                "the agent's own words",
                "1700000000.000100",
                "U1",
                &own_post,
            ),
            "the session that posted it must not answer its own echo",
        );

        let orchestrator_sub = vec![sub_conversation_owned_by("acme", "forge", None, "C1")];
        assert!(
            wants(
                &orchestrator_sub,
                &channel,
                "the agent's own words",
                "1700000000.000100",
                "U1",
                &own_post,
            ),
            "the orchestrator watching the same conversation still receives it",
        );
    }

    #[test]
    fn a_dm_subscription_wants_every_dm() {
        let subs = vec![sub_for(SlackSubscriptionTarget::DirectMessages)];
        let dm = conversation_im("D1", "U9");
        assert!(wants(&subs, &dm, "anything", "100.1", "U1", &not_ours));
    }

    #[test]
    fn a_mentions_only_channel_filters_on_the_token() {
        let subs = vec![sub_for(SlackSubscriptionTarget::Conversation {
            id: "C1".to_owned(),
            name: None,
            mode: SlackWatchMode::MentionsOnly,
        })];
        let channel = conversation_channel("C1", "general");
        assert!(!wants(&subs, &channel, "no mention here", "100.1", "U1", &not_ours));
        assert!(wants(&subs, &channel, "ping <@U1>", "100.1", "U1", &not_ours));
    }

    /// forge posts as the user, so refusing by author refuses the messages
    /// they type themselves - the bug this test reproduces. Only a ts in the
    /// outbound ledger is forge's own post.
    #[test]
    fn a_self_authored_message_with_an_unledgered_ts_is_delivered() {
        let subs = vec![sub_for(SlackSubscriptionTarget::Conversation {
            id: "C1".to_owned(),
            name: None,
            mode: SlackWatchMode::All,
        })];
        let channel = conversation_channel("C1", "general");
        assert!(
            wants(&subs, &channel, "what I typed", "1700000000.000100", "U1", &not_ours),
            "a thread the user talks in must not read one-sided",
        );
    }

    /// The agent must never answer itself: forge's own post carries the ts
    /// it recorded at send time, so the ledger is what refuses it.
    #[test]
    fn a_ledgered_ts_is_refused_however_it_is_authored() {
        let subs = vec![sub_for(SlackSubscriptionTarget::Conversation {
            id: "C1".to_owned(),
            name: None,
            mode: SlackWatchMode::All,
        })];
        let channel = conversation_channel("C1", "general");
        assert!(
            !wants(&subs, &channel, "the agent's own words", "1700000000.000100", "U1", &ours),
            "a post forge made comes back to it unless the ledger refuses it",
        );
    }

    /// A mention target sweeps by search rather than by conversation, so
    /// the per-conversation path must never claim it - claiming it would
    /// deliver the same mention twice.
    #[test]
    fn a_mention_target_is_not_a_conversation_target() {
        let subs = vec![sub_for(SlackSubscriptionTarget::Mentions)];
        let channel = conversation_channel("C1", "general");
        assert!(!wants(&subs, &channel, "no mention here", "100.1", "U1", &not_ours));
        assert!(!wants(&subs, &channel, "a mention <@U1>", "100.1", "U1", &not_ours));
    }

    #[test]
    fn an_unsubscribed_conversation_is_never_wanted() {
        let subs = vec![sub_for(SlackSubscriptionTarget::Conversation {
            id: "C1".to_owned(),
            name: None,
            mode: SlackWatchMode::All,
        })];
        assert!(!wants(
            &subs,
            &conversation_channel("C2", "other"),
            "hi",
            "100.1",
            "U1",
            &not_ours
        ));
    }

    #[test]
    fn a_history_page_decodes_its_messages_and_the_cursor() {
        let body = r#"{
          "ok": true,
          "messages": [
            {"ts":"100.000001","user":"U9","text":"hello","thread_ts":"100.000001","reply_count":3},
            {"ts":"200.000002","user":"U8","text":"plain"}
          ],
          "response_metadata": {"next_cursor": "cur1"}
        }"#;
        let page = decode_message_page("conversations.history", body).expect("decodes");
        assert_eq!(page.messages.len(), 2, "every message in the page is kept");
        assert_eq!(page.messages[0].ts, "100.000001", "the ts survives as the string Slack sent");
        assert_eq!(page.messages[0].reply_count, 3, "the reply count drives thread following");
        assert_eq!(page.messages[0].thread_ts.as_deref(), Some("100.000001"));
        assert_eq!(page.messages[1].thread_ts, None, "a top-level message has no thread");
        assert_eq!(page.next_cursor.as_deref(), Some("cur1"));

        let last = decode_message_page(
            "conversations.history",
            r#"{"ok":true,"messages":[],"response_metadata":{"next_cursor":""}}"#,
        )
        .expect("an empty cursor means the last page");
        assert_eq!(last.next_cursor, None);
    }

    /// An edit arrives as the message it always was, with the new text and
    /// an `edited` object (Slack's message shape; `message_changed` is an
    /// Events API subtype this sweep never sees). The decode must keep the
    /// edit's own ts, or nothing downstream can tell a corrected message
    /// apart from its original.
    #[test]
    fn an_edited_message_decodes_the_edit_ts() {
        let body = r#"{
          "ok": true,
          "messages": [
            {"ts":"100.000001","user":"U9","text":"the correction",
             "edited":{"user":"U9","ts":"1790186900.123456"}},
            {"ts":"90.000001","user":"U9","text":"untouched"}
          ]
        }"#;
        let page = decode_message_page("conversations.history", body).expect("decodes");
        assert_eq!(
            page.messages[0].edited.as_deref(),
            Some("1790186900.123456"),
            "the edit's own ts is what says the text changed after sending",
        );
        assert_eq!(page.messages[1].edited, None, "an untouched message carries no edit");
    }

    /// `search.messages` carries the author's id beside the handle, and the
    /// mention sweep tells their own post from the app's name by that id. A
    /// decode that dropped it would silently put `Forge` back on their words.
    #[test]
    fn search_decodes_the_user_id_beside_the_username() {
        let body = r#"{
          "ok": true,
          "messages": {
            "matches": [
              {"ts":"200.1","text":"ping <@U1>","channel":{"id":"C1","name":"general"},
               "username":"Forge","user":"U1"}
            ],
            "next_cursor": ""
          }
        }"#;
        let page = decode_search(body).expect("decodes");
        let hit = &page.matches[0];
        assert_eq!(hit.user.as_deref(), Some("U1"), "the id is what the own-id rule reads");
        assert_eq!(hit.username.as_deref(), Some("Forge"), "and the app's handle rides along");
    }

    /// Slack calls the newest bound `latest`, and a bound that was not asked
    /// for must be absent rather than empty.
    #[test]
    fn history_params_carry_each_bound_only_when_it_is_asked_for() {
        let bounded = history_params("C1", Some("100.0"), Some("200.0"), 50, Some("cur"));
        assert_eq!(
            bounded,
            vec![
                ("channel", "C1".to_owned()),
                ("limit", "50".to_owned()),
                ("oldest", "100.0".to_owned()),
                ("latest", "200.0".to_owned()),
                ("cursor", "cur".to_owned()),
            ],
            "the newest bound travels as `latest`",
        );

        let bare = history_params("C1", None, None, 50, None);
        assert!(
            !bare.iter().any(|(key, _)| *key == "oldest" || *key == "latest"),
            "an absent bound is omitted entirely: {bare:?}",
        );
    }

    /// The draft's tag list is the user ids its text mentions, once each and
    /// in order; a channel reference or a link is not a person.
    #[test]
    fn the_ids_a_draft_tags_are_its_user_mentions_once_each() {
        assert_eq!(
            mention_ids("thanks <@U2>, <@U3|carol> and <@U2> again"),
            vec!["U2", "U3"],
            "a labelled mention is its id, and a repeated tag is one person",
        );
        assert!(
            mention_ids("<#C1> <https://example.com|the doc> <@> <@123>").is_empty(),
            "a channel, a link, an empty mention and a non-user token tag nobody",
        );
    }

    /// A quoted parent reads as prose: a mention is the name the tag lookup
    /// resolved (its id when it could not), a link its label or address, and
    /// bold loses its stars. Literal asterisks stay literal.
    #[test]
    fn a_quoted_excerpt_flattens_its_slack_markup() {
        let names = HashMap::from([("U2".to_owned(), "bob".to_owned())]);
        assert_eq!(
            flatten_mrkdwn("<@U2> and <@U2|carol> and <@U9>", &names, 80),
            "@bob and @bob and U9",
            "a named mention draws its name; an unnamed one keeps its id",
        );
        assert_eq!(
            flatten_mrkdwn(
                "<https://example.com/docs|the docs> and <https://example.com>",
                &names,
                80,
            ),
            "the docs and https://example.com",
            "a titled link draws its label, and a bare link its address",
        );
        assert_eq!(
            flatten_mrkdwn("<https://example.com|>", &names, 80),
            "https://example.com",
            "an empty label draws the address",
        );
        assert_eq!(
            flatten_mrkdwn("*<https://example.com|the docs>* and *green*", &names, 80),
            "the docs and green",
            "a link inside bold flattens too, and bold loses its stars",
        );
        assert_eq!(
            flatten_mrkdwn("src/*.rs and tests/*.rs", &names, 80),
            "src/*.rs and tests/*.rs",
            "a glob keeps its stars rather than reading as bold",
        );
        assert_eq!(
            flatten_mrkdwn("2 * 3 * 4 and **bold**", &names, 80),
            "2 * 3 * 4 and **bold**",
            "a spaced star and a doubled marker are literals, not bold",
        );
        assert_eq!(
            flatten_mrkdwn("a < b, and <#C1|general> with <!here>", &names, 80),
            "a < b, and <#C1|general> with <!here>",
            "a channel reference, a broadcast and a literal bracket keep their own text",
        );
        assert_eq!(
            flatten_mrkdwn("<!here|*x*>", &names, 80),
            "<!here|*x*>",
            "a labelled broadcast is left whole, markup and all",
        );
        assert_eq!(
            flatten_mrkdwn("<@|broken> and <@123>", &names, 80),
            "<@|broken> and <@123>",
            "an unrecognised mention keeps its brackets",
        );
    }

    /// The bound counts characters on the flattened text, so a long parent is
    /// cut as prose at a word boundary and never mid-glyph.
    #[test]
    fn an_excerpt_is_bounded_after_flattening() {
        let names = HashMap::from([("U2".to_owned(), "bob".to_owned())]);
        let parent = "*<https://example.com|the staging deploy>* is <@U2> and every check is \
                      green while the p99 is still high and the canary holds at one percent";
        let flat = flatten_mrkdwn(parent, &names, 80);
        let excerpt = one_line_excerpt(&flat, 80);
        assert!(excerpt.ends_with("..."), "the line is cut: {excerpt:?}");
        assert!(excerpt.chars().count() <= 83, "the bound holds after flattening: {excerpt:?}");
        assert!(
            !excerpt.contains('<') && !excerpt.contains('*'),
            "no markup survives the flattening: {excerpt:?}",
        );
        let kept = excerpt.strip_suffix("...").expect("the mark is there");
        assert!(
            flat.starts_with(kept) && !kept.ends_with(' '),
            "the cut is the flattened opening at a word boundary: {excerpt:?}",
        );

        // Glyphs count as characters, not bytes: a multibyte run is cut at
        // the same place a Latin one would be.
        let multibyte = format!("*{}*", "ééé ".repeat(30).trim_end());
        let flat = flatten_mrkdwn(&multibyte, &names, 80);
        let excerpt = one_line_excerpt(&flat, 80);
        assert!(excerpt.ends_with("..."), "the glyph run is cut: {excerpt:?}");
        assert!(
            excerpt.chars().count() <= 83,
            "the char bound holds on multibyte text: {excerpt:?}"
        );
        let kept = excerpt.strip_suffix("...").expect("the mark is there");
        assert!(
            flat.starts_with(kept) && !kept.ends_with(' '),
            "the cut lands on a word boundary in multibyte text: {excerpt:?}",
        );
        assert!(
            kept.chars().count() >= 76,
            "the cut keeps the character budget rather than a byte count: {excerpt:?}",
        );
        assert!(!excerpt.contains('*'), "the bold markers are gone: {excerpt:?}");
    }

    /// The early stop counts characters, not bytes: a multibyte span inside
    /// the budget still lets the prose after it through.
    #[test]
    fn the_early_stop_counts_characters_not_bytes() {
        let names: HashMap<String, String> = HashMap::new();
        let bold = format!("*{}* and more words", "é".repeat(50));
        assert!(
            flatten_mrkdwn(&bold, &names, 80).ends_with(" and more words"),
            "a multibyte bold span that fits the budget does not end the walk",
        );
        let link = format!("<https://example.com|{}> and more words", "é".repeat(50));
        assert!(
            flatten_mrkdwn(&link, &names, 80).ends_with(" and more words"),
            "a multibyte link label that fits the budget does not end the walk",
        );
    }

    /// The card gets one line: the parent's whitespace collapses, and a long
    /// parent stops at a word rather than mid-word.
    #[test]
    fn an_excerpt_is_one_line_cut_at_a_word_boundary() {
        assert_eq!(one_line_excerpt("the deploy\n is   green", 80), "the deploy is green");
        let long = "the canary is holding at 1% and every check is green but the p99 is still high";
        let cut = one_line_excerpt(long, 40);
        assert!(cut.ends_with("..."), "the cut is marked: {cut:?}");
        assert!(cut.chars().count() <= 43, "the cut keeps the bound: {cut:?}");
        let kept = cut.strip_suffix("...").expect("the mark is there");
        assert!(!kept.ends_with(' '), "no trailing space before the mark: {cut:?}");
        assert!(long.starts_with(kept), "the excerpt is the parent's opening words: {cut:?}");
        assert_eq!(
            one_line_excerpt("abcdefghij", 4),
            "abcd...",
            "a word with no boundary is cut at the bound",
        );
        assert_eq!(
            one_line_excerpt("one two three four five six", 20),
            "one two three four...",
            "the cut lands on the word boundary inside the bound",
        );
    }

    /// The first message `conversations.replies` returns for a thread's ts is
    /// the parent, which is what a draft's card names.
    #[tokio::test]
    async fn a_thread_parent_is_the_first_message_of_the_replies_read() {
        let fake = Arc::new(FakeHost::default());
        FakeHost::set_api_self(&fake);
        fake.seed_replies(
            "C1",
            "100.0",
            vec![
                history_message("100.0", "U2", "the parent"),
                history_message("200.0", "U3", "a reply"),
            ],
        );
        let api = Arc::clone(&fake) as Arc<dyn SlackApi>;

        let parent = thread_parent(api.as_ref(), "C1", "100.0")
            .await
            .expect("the read lands")
            .expect("the thread has a parent");
        assert_eq!(parent.ts, "100.0", "the parent is the message the thread starts at");
        assert_eq!(parent.text, "the parent");
        assert_eq!(parent.user.as_deref(), Some("U2"), "the author id rides the parent");
        assert_eq!(
            *fake.replies_limits.lock().expect("lock"),
            vec![1],
            "the card needs the parent alone, so the read asks for one message",
        );
    }

    /// A failed thread read is surfaced rather than turned into a blank
    /// thread: the card names it "a thread", never an invented name.
    #[tokio::test]
    async fn a_thread_parent_read_that_fails_is_not_a_guess() {
        let fake = Arc::new(FakeHost::default());
        FakeHost::set_api_self(&fake);
        fake.rate_limit_replies_at(0);
        let api = Arc::clone(&fake) as Arc<dyn SlackApi>;
        assert!(
            thread_parent(api.as_ref(), "C1", "100.0").await.is_err(),
            "the caller decides what a failed read draws; the connector does not guess",
        );
    }

    /// A name the host already resolved costs no call.
    #[tokio::test]
    async fn a_cached_user_name_answers_without_a_lookup() {
        let fake = Arc::new(FakeHost::default());
        FakeHost::set_api_self(&fake);
        fake.set_user_name("acme", "U2", "bob");
        let api = Arc::clone(&fake) as Arc<dyn SlackApi>;

        let name = user_display_name(fake.as_ref(), api.as_ref(), "acme", "U2").await;
        assert_eq!(name.as_deref(), Some("bob"));
        assert_eq!(*fake.user_info_calls.lock().expect("lock"), 0, "the cache is the point");
        assert_eq!(
            *fake.cache_workspaces.lock().expect("lock"),
            vec!["acme".to_owned(), "acme".to_owned()],
            "the seeding write and the read both name the draft's workspace",
        );
    }

    /// A miss asks once, hands the name back, and remembers it.
    #[tokio::test]
    async fn a_user_lookup_names_the_person_and_is_remembered() {
        let fake = Arc::new(FakeHost::default());
        FakeHost::set_api_self(&fake);
        fake.seed_user_name("U2", "bob");
        let api = Arc::clone(&fake) as Arc<dyn SlackApi>;

        assert_eq!(
            user_display_name(fake.as_ref(), api.as_ref(), "acme", "U2").await.as_deref(),
            Some("bob"),
        );
        assert_eq!(
            user_display_name(fake.as_ref(), api.as_ref(), "acme", "U2").await.as_deref(),
            Some("bob"),
        );
        assert_eq!(*fake.user_info_calls.lock().expect("lock"), 1, "a resolved name is cached");
    }

    /// A failed lookup leaves the person unnamed and remembers nothing: the
    /// card draws the id, and the next draft asks again rather than pinning
    /// the miss forever.
    #[tokio::test]
    async fn a_failed_user_lookup_is_none_and_remembers_nothing() {
        let fake = Arc::new(FakeHost::default());
        FakeHost::set_api_self(&fake);
        fake.fail_user_info_transiently();
        let api = Arc::clone(&fake) as Arc<dyn SlackApi>;

        assert_eq!(user_display_name(fake.as_ref(), api.as_ref(), "acme", "U2").await, None);
        assert!(
            fake.resolved_names().is_empty(),
            "a failure is not a name to remember: {:?}",
            fake.resolved_names(),
        );
    }

    /// Slack answering `user_not_found` is settled: the miss is remembered as
    /// no name, so a second draft does not spend another call on it.
    #[tokio::test]
    async fn a_settled_miss_is_remembered_as_no_name() {
        let fake = Arc::new(FakeHost::default());
        FakeHost::set_api_self(&fake);
        let api = Arc::clone(&fake) as Arc<dyn SlackApi>;

        assert_eq!(user_display_name(fake.as_ref(), api.as_ref(), "acme", "U404").await, None);
        assert_eq!(user_display_name(fake.as_ref(), api.as_ref(), "acme", "U404").await, None);
        assert_eq!(*fake.user_info_calls.lock().expect("lock"), 1, "a settled miss costs one call");
        assert_eq!(
            fake.resolved_names().get("U404").map(String::as_str),
            Some(""),
            "the empty name is the record that the miss is settled",
        );
    }

    /// The decoder keeps the repeat: Slack returns the parent on every page
    /// of `conversations.replies`, and deduping is the sweep's job.
    #[test]
    fn a_replies_page_keeps_the_repeated_parent_for_the_caller_to_dedupe() {
        let body = r#"{
          "ok": true,
          "messages": [
            {"ts":"100.0","user":"U9","text":"root"},
            {"ts":"200.1","user":"U8","text":"reply one"},
            {"ts":"100.0","user":"U9","text":"root"},
            {"ts":"300.2","user":"U8","text":"reply two"}
          ]
        }"#;
        let page = decode_message_page("conversations.replies", body).expect("decodes");
        assert_eq!(page.messages.len(), 4, "the decoder does not dedupe");
        assert_eq!(
            page.messages.iter().filter(|m| m.ts == "100.0").count(),
            2,
            "the parent arrives twice and the caller is the one that folds it",
        );
    }

    /// Measured against live Slack 2026-09-23 and captured in the two
    /// fixtures: a parent carries `thread_ts` equal to its own `ts`,
    /// `reply_count > 0` and `latest_reply`; a reply carries
    /// `parent_user_id` and a `thread_ts` that differs from its `ts`. So a
    /// present `thread_ts` does NOT mean "this is a reply".
    #[test]
    fn a_parent_carries_its_latest_reply_and_a_reply_does_not() {
        let page = decode_message_page(
            "conversations.history",
            include_str!("../fixtures/slack_parent.json"),
        )
        .expect("the captured parent decodes");
        let parent = &page.messages[0];
        assert_eq!(
            parent.latest_reply.as_deref(),
            Some("1790186555.957249"),
            "a parent names its newest reply",
        );
        assert_eq!(parent.parent_user_id, None, "a parent carries no parent_user_id");
        assert_eq!(
            parent.thread_ts.as_deref(),
            Some(parent.ts.as_str()),
            "a real parent's thread_ts is its own ts, never None",
        );
        assert_eq!(parent.reply_count, 2, "and it reports how many replies it has");

        let replies = decode_message_page(
            "conversations.replies",
            include_str!("../fixtures/slack_reply.json"),
        )
        .expect("the captured thread decodes");
        let reply = &replies.messages[1];
        assert!(reply.parent_user_id.is_some(), "parent_user_id is what marks a reply");
        assert_eq!(reply.latest_reply, None, "a reply names no newest reply");
        assert_ne!(
            reply.thread_ts.as_deref(),
            Some(reply.ts.as_str()),
            "a reply's thread_ts is the parent's, not its own",
        );
    }

    /// How a test observes the pump's directory warm: entered when the warm
    /// starts, cancelled when its parked future is dropped.
    #[derive(Clone, Default)]
    struct WarmHook {
        entered: Arc<std::sync::atomic::AtomicBool>,
        cancelled: Arc<std::sync::atomic::AtomicBool>,
    }

    /// Drives both ports from seeded responses, so a sweep runs with no
    /// workspace and no network. One type implements both traits because
    /// the sweep's two arguments are the same double in every test.
    #[derive(Default)]
    struct FakeHost {
        subscriptions: std::sync::Mutex<Vec<SlackSubscription>>,
        user_id_slot: std::sync::Mutex<Option<String>>,
        /// The fake's own API trait object, set post-construction so the
        /// pump's `client()` drives the seeded double instead of a live
        /// client.
        api_self: std::sync::Mutex<Option<Arc<dyn SlackApi>>>,
        /// The Socket Mode double the pump's `socket_api()` hands back.
        /// `None` keeps a workspace polling-only, which is what every sweep
        /// test wants; a pump-level socket test sets one.
        socket_self: std::sync::Mutex<Option<Arc<dyn SocketApi>>>,
        /// Blocks `users.info` until the test releases it, so a test can
        /// observe what the socket read loop does while handling waits.
        users_info_gate: std::sync::Mutex<Option<Arc<tokio::sync::Semaphore>>>,
        rate_limited: Option<Duration>,
        conversations: std::sync::Mutex<Vec<SlackConversation>>,
        history: std::sync::Mutex<HashMap<String, Vec<Vec<SlackHistoryMessage>>>>,
        /// Seeded failures: channel -> the error history returns.
        history_errors: std::sync::Mutex<HashMap<String, SlackError>>,
        /// A seeded non-429 failure per channel's `conversations.replies`:
        /// the error episode the budget must charge like any other call.
        replies_errors: std::sync::Mutex<HashMap<String, SlackError>>,
        /// The 0-based `conversations.history` call that answers a non-429
        /// error, so a test can fail a page mid-walk (or only the cursor
        /// walk) while the window read lands.
        history_fail_at: std::sync::Mutex<Option<usize>>,
        /// Fails every per-thread cursor read, so the walk's store-read arm
        /// can be driven: a store that cannot answer must not walk the whole
        /// followed set.
        fail_thread_watermark_reads: std::sync::atomic::AtomicBool,
        /// Per channel, the next this many `conversations.history` calls
        /// answer 429 with a 1 s Retry-After. Keyed per channel so each
        /// pump's episode does not depend on how the two interleave.
        history_rate_limited_calls: std::sync::Mutex<HashMap<String, usize>>,
        /// The 0-based `conversations.history` call that answers 429, so a
        /// test can throttle the cursor walk while the window read lands.
        history_rate_limit_at: std::sync::Mutex<Option<usize>>,
        /// The next this many `search.messages` calls answer 429 with a 1 s
        /// Retry-After, so the mention sweep's episode is driven too.
        search_rate_limited_calls: std::sync::Mutex<usize>,
        /// Each `search.messages` query, in call order, so a test can tell
        /// the mention sweep's `<@U1>` from the threads probe's `from:`.
        search_queries: std::sync::Mutex<Vec<String>>,
        /// Display names the fake's `users.info` answers with, and how many
        /// times it was asked - a lookup is a call.
        user_names: std::sync::Mutex<HashMap<String, String>>,
        user_info_calls: std::sync::Mutex<usize>,
        /// How many `auth.test` calls the sweep made, so a test can assert
        /// the identity is asked once rather than once per message.
        auth_test_calls: std::sync::Mutex<usize>,
        /// Set to make `auth.test` fail with a transient error, the shape a
        /// later sweep sees when the call blips.
        auth_test_transient: std::sync::Mutex<bool>,
        /// Set to make `auth.test` answer 429 instead.
        auth_test_rate_limited: std::sync::Mutex<Option<Duration>>,
        /// Set to make `users.info` answer 429 instead.
        user_info_rate_limited: std::sync::Mutex<Option<Duration>>,
        /// A delay `users.info` answers after, so a test can pin the event
        /// path's own author-lookup bound.
        user_info_delay: std::sync::Mutex<Option<Duration>>,
        /// Set to make `users.info` fail with a transient error instead of
        /// settling anything about the user.
        user_info_transient: std::sync::Mutex<bool>,
        /// How many `conversations.replies` calls were made, so a test can
        /// assert a thread that has not moved costs none.
        replies_calls: std::sync::Mutex<usize>,
        /// The 0-based `conversations.replies` call that answers 429.
        replies_rate_limit_at: std::sync::Mutex<Option<usize>>,
        /// The `limit` each `conversations.replies` call carried.
        replies_limits: std::sync::Mutex<Vec<u32>>,
        /// The workspace every user-name cache call carried, so a test can
        /// prove the cache is keyed per workspace.
        cache_workspaces: std::sync::Mutex<Vec<String>>,
        /// How many `conversations.history` calls were made, so a test can
        /// assert which clock read a conversation and how often.
        history_calls: std::sync::Mutex<usize>,
        /// What the host has already resolved, the cache the port keeps.
        resolved_names: std::sync::Mutex<HashMap<String, String>>,
        /// Authors whose failed lookup has already been reported.
        reported_failures: std::sync::Mutex<HashSet<String>>,
        replies: std::sync::Mutex<HashMap<String, Vec<Vec<SlackHistoryMessage>>>>,
        watermarks: std::sync::Mutex<HashMap<String, String>>,
        /// Conversations recorded gone (a `channel_not_found` the directory
        /// has not cleared), keyed `workspace/conversation`.
        gone_conversations: std::sync::Mutex<HashSet<String>>,
        connected: std::sync::Mutex<Option<bool>>,
        delivered: std::sync::Mutex<Vec<SlackMessage>>,
        /// The in-memory delivery memory production keeps destination-side,
        /// keyed `(project, role, conversation, ts, edited)`. A restart
        /// clears it while the durable records survive, so a test can prove
        /// a re-run is absorbed by the durable set rather than this cache.
        delivered_memory: std::sync::Mutex<HashSet<subsystem::SlackDeliveryKey>>,
        /// The owner of each successful delivery, index-aligned with
        /// `delivered`.
        delivered_owners: std::sync::Mutex<Vec<SlackThreadOwner>>,
        /// The watch class of each delivery, in order, so a test can pin
        /// which paths are whole-thread carriers and which carry one
        /// message.
        delivery_classes: std::sync::Mutex<Vec<DeliveryClass>>,
        /// The outstanding edit corrections each delivery carried, in
        /// delivery order, so a test can pin what the claim is given.
        delivery_corrections: std::sync::Mutex<Vec<Vec<SlackEditCorrection>>>,
        /// Each batch handed over, in delivery order, so a test can see how
        /// the sweep grouped a conversation's news.
        batches: std::sync::Mutex<Vec<Vec<SlackMessage>>>,
        search: std::sync::Mutex<Vec<Vec<SlackSearchMatch>>>,
        search_calls: std::sync::Mutex<usize>,
        auto_subscribed: std::sync::Mutex<Vec<String>>,
        deliver_failures: std::sync::Mutex<std::collections::HashSet<usize>>,
        deliver_attempts: std::sync::Mutex<usize>,
        /// Followed threads keyed `workspace/conversation/parent`.
        threads: std::sync::Mutex<HashMap<String, SlackThreadRecord>>,
        /// Whole-read stamps, first-walk marks and edit watermarks, keyed the
        /// same way.
        thread_full_reads: std::sync::Mutex<HashMap<String, std::time::Instant>>,
        thread_first_walks: std::sync::Mutex<HashSet<String>>,
        thread_edit_watermarks: std::sync::Mutex<HashMap<String, String>>,
        /// The `oldest` each `conversations.replies` call carried, so a test
        /// can tell a whole read from the cheap tick.
        replies_oldest: std::sync::Mutex<Vec<Option<String>>>,
        /// The parent each `conversations.replies` call named, so a test can
        /// see which thread the slice walked and in what order.
        replies_parents: std::sync::Mutex<Vec<String>>,
        /// The channel each `conversations.history` call named, so a test
        /// can see where a rotated pass started.
        history_order: std::sync::Mutex<Vec<String>>,
        /// The per-scope resume marks, keyed `workspace/scope/kind`, and
        /// whether the last thread slice reached the end of the set.
        sweep_marks: std::sync::Mutex<HashMap<String, String>>,
        /// `(workspace, scope, kind)` whose failed mark read or write has
        /// already been reported, the once-per-process line.
        sweep_mark_failures: std::sync::Mutex<HashSet<String>>,
        /// Consecutive passes each scope's thread walk spent without
        /// reaching its resume mark.
        thread_walk_stalls: std::sync::Mutex<HashMap<String, usize>>,
        /// Per-destination reply high-waters, keyed
        /// `workspace/conversation/parent/project/role`.
        thread_deliveries: std::sync::Mutex<HashMap<String, String>>,
        /// Mention hits already handed over, `(conversation, ts)`.
        mention_delivered: std::sync::Mutex<HashSet<(String, String)>>,
        /// How many batched mention writes landed, so a test can pin one
        /// write per pass rather than one per hit.
        mention_writes: std::sync::atomic::AtomicUsize,
        /// History page cursors a budget-stopped walk left, keyed
        /// `workspace/conversation`.
        history_resumes: std::sync::Mutex<HashMap<String, String>>,
        /// Reply page cursors, keyed `workspace/conversation/parent`.
        reply_resumes: std::sync::Mutex<HashMap<String, String>>,
        /// Set to make every mark read and write answer an error, the shape
        /// a store that cannot open takes.
        fail_sweep_marks: std::sync::atomic::AtomicBool,
        /// How many mark writes landed, so a test can prove a quiet pass
        /// writes none.
        sweep_mark_writes: std::sync::atomic::AtomicUsize,
        /// The directory walk the fake's host hands out, with when it was
        /// taken: the shared-listing TTL the real host keeps.
        conversations_cache: std::sync::Mutex<Option<(std::time::Instant, Vec<SlackConversation>)>>,
        /// The classes the fake's bounded event lookups learned, keyed
        /// `workspace/conversation`.
        conversation_classes: std::sync::Mutex<HashMap<String, SlackConversation>>,
        /// When each conversation's class lookup last failed, keyed
        /// `workspace/conversation`: the negative cache the real host keeps.
        class_lookup_failures: std::sync::Mutex<HashMap<String, std::time::Instant>>,
        /// How many `conversations.info` lookups the fake was asked for.
        conversation_info_calls: std::sync::atomic::AtomicUsize,
        /// A delay `conversations.info` answers after, so a test can pin the
        /// lookup's own bound.
        conversation_info_delay: std::sync::Mutex<Option<Duration>>,
        /// A 429 `conversations.info` answers with, so a test can prove the
        /// throttle reaches the pump's window.
        conversation_info_rate_limited: std::sync::Mutex<Option<Duration>>,
        /// When set, `list_conversations_cached` parks forever, telling the
        /// test it was entered and whether its future was dropped: how the
        /// pump's warm is observed being cancelled.
        warm_hook: std::sync::Mutex<Option<WarmHook>>,
        /// How many `users.conversations` walks the fake made, so a test can
        /// assert both scopes and the tool path share one.
        list_calls: std::sync::atomic::AtomicUsize,
        /// The outbound ledger, keyed `workspace/conversation/ts`. The value
        /// is the session that posted it; `None` is an ownerless row, which
        /// refuses every session.
        own_posts: std::sync::Mutex<HashMap<String, Option<SlackThreadOwner>>>,
        /// Conversations with a post in flight, keyed
        /// `workspace/address`.
        inflight: std::sync::Mutex<HashSet<String>>,
        /// Whether `followed_threads` applies the idle clock the real host
        /// applies. Off by default: fixtures seed epoch-era cursors to force
        /// a walk, and a clock would erase them.
        idle_prune: std::sync::atomic::AtomicBool,
        /// Row generations the fake hands a newly followed thread, so a
        /// sweep passing a constant generation fails here as it would in
        /// production.
        next_generation: std::sync::atomic::AtomicU64,
        /// An owner added to one thread the next time `deliver` runs, so a
        /// test can land a follow in the middle of a walk.
        follow_on_deliver: std::sync::Mutex<Option<(String, SlackThreadOwner)>>,
        /// When the fake first saw each thread's conversation unclassified,
        /// keyed `workspace/conversation/parent`.
        unclassified: std::sync::Mutex<HashMap<String, std::time::Instant>>,
        /// Fails the thread-generation read, so the batch path's error arm
        /// can be pinned.
        fail_thread_generation: std::sync::atomic::AtomicBool,
        /// Reports the whole block held from the next deliveries, so the
        /// walk's claimed-elsewhere hold can be pinned.
        delivery_held: std::sync::atomic::AtomicBool,
        /// Reports `Held` for the one message at this ts while dispatching
        /// the rest: the shape of a block another hand-off partially holds.
        /// One named reply rather than a floor, because the claim it models
        /// can sit anywhere in the block, below a reply this call dispatched.
        held_ts: std::sync::Mutex<Option<String>>,
    }

    fn conversation_for(id: &str) -> SlackConversation {
        let is_im = id.starts_with('D');
        SlackConversation {
            id: id.to_owned(),
            name: (!is_im).then(|| id.to_lowercase()),
            is_channel: !is_im,
            is_private: false,
            is_im,
            is_mpim: false,
            is_archived: false,
            user: is_im.then(|| "U9".to_owned()),
            purpose: None,
            topic: None,
        }
    }

    impl FakeHost {
        /// Fixture helper: stamp a full read regardless of generation. The
        /// host method is generation-guarded for the walk.
        fn mark_thread_full_read(
            &self,
            workspace: &str,
            conversation: &str,
            parent_ts: &str,
            at: std::time::Instant,
        ) {
            self.thread_full_reads
                .lock()
                .expect("lock")
                .insert(format!("{workspace}/{conversation}/{parent_ts}"), at);
        }

        /// Fixture helper: clear a first-walk mark regardless of generation.
        fn clear_thread_first_walk(&self, workspace: &str, conversation: &str, parent_ts: &str) {
            self.thread_first_walks
                .lock()
                .expect("lock")
                .remove(&format!("{workspace}/{conversation}/{parent_ts}"));
        }

        /// Fixture helper: mark a row participating regardless of
        /// generation. The host method is generation-guarded for the walk.
        fn mark_thread_participating(&self, workspace: &str, conversation: &str, parent_ts: &str) {
            let mut threads = self.threads.lock().expect("lock");
            if let Some(record) =
                threads.get_mut(&format!("{workspace}/{conversation}/{parent_ts}"))
            {
                record.participating = true;
            }
        }

        /// Move a row's cursor regardless of generation, for a test that
        /// simulates a cursor a previous pass already advanced. The
        /// production write is generation-guarded.
        fn advance_thread_cursor(
            &self,
            workspace: &str,
            conversation: &str,
            parent_ts: &str,
            ts: &str,
        ) {
            let mut threads = self.threads.lock().expect("lock");
            if let Some(record) =
                threads.get_mut(&format!("{workspace}/{conversation}/{parent_ts}"))
            {
                record.cursor = ts.to_owned();
            }
        }

        fn with_subscriptions(subscriptions: Vec<SlackSubscription>) -> Self {
            Self {
                subscriptions: std::sync::Mutex::new(subscriptions),
                user_id_slot: std::sync::Mutex::new(Some("U1".to_owned())),
                ..Self::default()
            }
        }

        /// Expose the fake's own API impl for the pump's `client()`. Must
        /// be called on the Arc before a pump test runs.
        fn set_api_self(me: &Arc<Self>) {
            *me.api_self.lock().expect("lock") = Some(Arc::clone(me) as Arc<dyn SlackApi>);
        }

        /// Hand the pump a Socket Mode double, so the workspace's entry
        /// looks like it names an app token.
        fn set_socket_api(&self, socket: Arc<dyn SocketApi>) {
            *self.socket_self.lock().expect("lock") = Some(socket);
        }

        /// Gate `users.info` behind the returned semaphore: each call waits
        /// for a permit the test adds.
        fn gate_users_info(&self) -> Arc<tokio::sync::Semaphore> {
            let gate = Arc::new(tokio::sync::Semaphore::new(0));
            *self.users_info_gate.lock().expect("lock") = Some(Arc::clone(&gate));
            gate
        }

        fn seed_history(&self, channel: &str, messages: Vec<SlackHistoryMessage>) {
            self.seed_history_pages(channel, vec![messages]);
        }

        /// Seed history WITHOUT registering the conversation in the
        /// membership list, the shape of a channel the token's user is
        /// not a member of.
        fn seed_history_unlisted(&self, channel: &str, messages: Vec<SlackHistoryMessage>) {
            self.history.lock().expect("lock").insert(channel.to_owned(), vec![messages]);
        }

        /// Seed several pages. The fake serves them in order, handing back
        /// the next index as the cursor, so a paging walk is exercised.
        fn seed_history_pages(&self, channel: &str, pages: Vec<Vec<SlackHistoryMessage>>) {
            {
                let mut conversations = self.conversations.lock().expect("lock");
                if !conversations.iter().any(|c| c.id == channel) {
                    conversations.push(conversation_for(channel));
                }
            }
            self.history.lock().expect("lock").insert(channel.to_owned(), pages);
        }

        fn seed_replies(&self, channel: &str, parent: &str, messages: Vec<SlackHistoryMessage>) {
            self.seed_replies_pages(channel, parent, vec![messages]);
        }

        /// Seed several reply pages. The fake serves them in order,
        /// handing back the next index as the cursor, and repeats the parent
        /// on each the way Slack does.
        fn seed_replies_pages(
            &self,
            channel: &str,
            parent: &str,
            pages: Vec<Vec<SlackHistoryMessage>>,
        ) {
            self.replies.lock().expect("lock").insert(format!("{channel}/{parent}"), pages);
        }

        /// Make history for `channel` fail with a seeded error.
        fn fail_history_with(&self, channel: &str, error: SlackError) {
            self.history_errors.lock().expect("lock").insert(channel.to_owned(), error);
        }

        /// Make every replies read in `channel` fail with a seeded non-429
        /// error.
        fn fail_replies_with(&self, channel: &str, error: SlackError) {
            self.replies_errors.lock().expect("lock").insert(channel.to_owned(), error);
        }

        /// Make exactly the 0-based `call`th `conversations.history` call
        /// answer a non-429 error.
        fn fail_history_call_at(&self, call: usize) {
            *self.history_fail_at.lock().expect("lock") = Some(call);
        }

        /// Fail every per-thread cursor read.
        fn fail_thread_watermark_reads(&self) {
            self.fail_thread_watermark_reads.store(true, std::sync::atomic::Ordering::SeqCst);
        }

        /// Resolve the user id late, or leave it unresolved with `None` -
        /// the shape of a boot whose auth probe has not come back yet.
        fn set_user_id(&self, id: Option<String>) {
            *self.user_id_slot.lock().expect("lock") = id;
        }

        fn fail_with_rate_limit(&mut self, retry_after: Duration) {
            self.rate_limited = Some(retry_after);
        }

        /// Throttle the channel's next `calls` history reads, then answer
        /// normally.
        fn rate_limit_history_calls(&self, channel: &str, calls: usize) {
            self.history_rate_limited_calls.lock().expect("lock").insert(channel.to_owned(), calls);
        }

        /// Make the nth (0-based) `conversations.history` call answer 429, so
        /// a test can throttle the cursor walk while the window read lands.
        fn rate_limit_history_at(&self, call: usize) {
            *self.history_rate_limit_at.lock().expect("lock") = Some(call);
        }

        /// Throttle the next `calls` mention searches, then answer normally.
        fn rate_limit_search_calls(&self, calls: usize) {
            *self.search_rate_limited_calls.lock().expect("lock") = calls;
        }

        /// Make the nth (0-based) `conversations.replies` call answer 429.
        fn rate_limit_replies_at(&self, call: usize) {
            *self.replies_rate_limit_at.lock().expect("lock") = Some(call);
        }

        fn delivered(&self) -> Vec<SlackMessage> {
            self.delivered.lock().expect("lock").clone()
        }

        /// How many `conversations.info` lookups the fake answered.
        fn conversation_info_calls(&self) -> usize {
            self.conversation_info_calls.load(std::sync::atomic::Ordering::SeqCst)
        }

        /// Make `conversations.info` hold this long before answering, so a
        /// test can pin the lookup's own bound.
        fn set_conversation_info_delay(&self, delay: Option<Duration>) {
            *self.conversation_info_delay.lock().expect("lock") = delay;
        }

        /// Make `conversations.info` answer 429 with this retry-after, so a
        /// test can prove the throttle reaches the pump's window.
        fn set_conversation_info_rate_limited(&self, retry_after: Option<Duration>) {
            *self.conversation_info_rate_limited.lock().expect("lock") = retry_after;
        }

        /// Age every negative class-lookup entry out of its window, the
        /// shape a retry after the TTL takes.
        fn expire_class_lookup_failures(&self) {
            self.class_lookup_failures.lock().expect("lock").clear();
        }

        /// Park the directory warm forever and hand back its entered and
        /// cancelled flags, so a test can watch the real pump cancel it.
        fn set_warm_hook(
            &self,
        ) -> (Arc<std::sync::atomic::AtomicBool>, Arc<std::sync::atomic::AtomicBool>) {
            let hook = WarmHook::default();
            *self.warm_hook.lock().expect("lock") = Some(hook.clone());
            (hook.entered, hook.cancelled)
        }

        fn batches(&self) -> Vec<Vec<SlackMessage>> {
            self.batches.lock().expect("lock").clone()
        }

        fn seed_user_name(&self, user: &str, name: &str) {
            self.user_names.lock().expect("lock").insert(user.to_owned(), name.to_owned());
        }

        /// Seed a followed thread exactly as the durable row stands: its
        /// cursor, the owners a subscription anchored, and the participants
        /// that joined by posting. Bypasses the clock, so a row survives
        /// `followed_threads`' subscription prune only through its
        /// participants - the shape a joined thread has.
        fn seed_thread(
            &self,
            workspace: &str,
            conversation: &str,
            parent: &str,
            cursor: &str,
            owners: Vec<SlackThreadOwner>,
            participants: Vec<SlackThreadOwner>,
        ) {
            self.threads.lock().expect("lock").insert(
                format!("{workspace}/{conversation}/{parent}"),
                SlackThreadRecord {
                    cursor: cursor.to_owned(),
                    generation: 0,
                    dm_class: None,
                    edit_watermark: Some(cursor.to_owned()),
                    anchors: Vec::new(),
                    owners,
                    participants,
                    participating: false,
                },
            );
        }

        /// Drop every subscription: the state after a channel is quieted.
        fn clear_subscriptions(&self) {
            self.subscriptions.lock().expect("lock").clear();
        }

        /// Make `followed_threads` age rows out on the idle clock, as the
        /// real host does. Opt-in, because most fixtures seed epoch-era
        /// cursors on purpose.
        fn mirror_idle_prune(&self) {
            self.idle_prune.store(true, std::sync::atomic::Ordering::SeqCst);
        }

        /// Put a message in the outbound ledger: forge posted it, as `owner`.
        /// An ownerless row is what a ledger row written before owners looks
        /// like.
        fn record_own_post(
            &self,
            workspace: &str,
            conversation: &str,
            ts: &str,
            owner: Option<SlackThreadOwner>,
        ) {
            self.own_posts
                .lock()
                .expect("lock")
                .insert(format!("{workspace}/{conversation}/{ts}"), owner);
        }

        /// Mark a post in flight, addressed as a post addresses it.
        fn set_post_in_flight(&self, workspace: &str, address: &str, in_flight: bool) {
            let key = format!("{workspace}/{address}");
            let mut marks = self.inflight.lock().expect("lock");
            if in_flight {
                marks.insert(key);
            } else {
                marks.remove(&key);
            }
        }

        fn rate_limit_user_info(&self, retry_after: Duration) {
            *self.user_info_rate_limited.lock().expect("lock") = Some(retry_after);
        }

        /// Make `users.info` answer after this delay, so a test can pin the
        /// event path's author-lookup bound.
        fn delay_user_info(&self, delay: Duration) {
            *self.user_info_delay.lock().expect("lock") = Some(delay);
        }

        fn fail_user_info_transiently(&self) {
            *self.user_info_transient.lock().expect("lock") = true;
        }

        fn resolved_names(&self) -> HashMap<String, String> {
            self.resolved_names.lock().expect("lock").clone()
        }

        fn replies_calls(&self) -> usize {
            *self.replies_calls.lock().expect("lock")
        }

        /// How many `users.conversations` walks the fake made, so a test can
        /// prove both scopes and the tool path share one.
        fn list_calls(&self) -> usize {
            self.list_calls.load(std::sync::atomic::Ordering::SeqCst)
        }

        /// How many batched mention-seen writes landed.
        fn mention_writes(&self) -> usize {
            self.mention_writes.load(std::sync::atomic::Ordering::SeqCst)
        }

        /// The thread-slice resume mark a sweep left, parsed back.
        fn thread_mark(&self, scope: &str) -> Option<(String, String)> {
            self.sweep_marks
                .lock()
                .expect("lock")
                .get(&format!("acme/{scope}/thread"))
                .cloned()
                .and_then(|mark| parse_thread_mark(&mark))
        }

        fn conversation_mark(&self, scope: &str) -> Option<String> {
            self.sweep_marks
                .lock()
                .expect("lock")
                .get(&format!("acme/{scope}/conversation"))
                .cloned()
        }

        /// The parents each `conversations.replies` call named, in call order.
        fn replies_parents(&self) -> Vec<String> {
            self.replies_parents.lock().expect("lock").clone()
        }

        /// The channels each `conversations.history` call named, in call
        /// order: a rotated pass starts at its mark rather than at the head.
        fn history_order(&self) -> Vec<String> {
            self.history_order.lock().expect("lock").clone()
        }

        /// Make the shared conversation listing look `age` old, so a test
        /// can drive the TTL without waiting a minute.
        fn age_conversation_cache(&self, age: Duration) {
            let mut cache = self.conversations_cache.lock().expect("lock");
            let conversations = cache.take().map(|(_, conversations)| conversations);
            if let Some(conversations) = conversations {
                let at =
                    std::time::Instant::now().checked_sub(age).expect("the fake clock is past");
                *cache = Some((at, conversations));
            }
        }

        /// The `oldest` each `conversations.replies` call carried, in call
        /// order: `None` is a whole read, `Some` the cheap tick.
        fn replies_oldest(&self) -> Vec<Option<String>> {
            self.replies_oldest.lock().expect("lock").clone()
        }

        /// Make a thread's last whole read look `age` old, so the next sweep
        /// is due for one.
        fn age_thread_full_read(
            &self,
            workspace: &str,
            conversation: &str,
            parent: &str,
            age: Duration,
        ) {
            let at =
                std::time::Instant::now().checked_sub(age).expect("the test clock is past the age");
            self.thread_full_reads
                .lock()
                .expect("lock")
                .insert(format!("{workspace}/{conversation}/{parent}"), at);
        }

        /// Drop every process-lifetime clock and keep every durable record:
        /// the state a restarted process starts from.
        fn restart(&self) {
            self.thread_full_reads.lock().expect("lock").clear();
            self.thread_first_walks.lock().expect("lock").clear();
            self.thread_edit_watermarks.lock().expect("lock").clear();
            // A gone conversation's verdict is in-memory in production, so a
            // restart retries each such conversation once before the sweep
            // marks it again.
            self.gone_conversations.lock().expect("lock").clear();
            // The delivery memory is process state too; the durable
            // per-destination and seen sets are what a restart reads back.
            self.delivered_memory.lock().expect("lock").clear();
            // The directory cache is process state: a real restart starts
            // empty and its first listing walk is fresh.
            *self.conversations_cache.lock().expect("lock") = None;
        }

        /// Forget the in-memory delivery memory, the shape of its two-hour
        /// span lapsing: a later run reads the durable records, not this.
        fn forget_deliveries(&self) {
            self.delivered_memory.lock().expect("lock").clear();
        }

        /// Make every sweep-mark read and write answer an error, the shape a
        /// store that cannot open takes.
        fn fail_sweep_marks(&self) {
            self.fail_sweep_marks.store(true, std::sync::atomic::Ordering::SeqCst);
        }

        /// How many sweep-mark writes landed, so a test can prove a pass that
        /// changed nothing writes none.
        fn sweep_mark_writes(&self) -> usize {
            self.sweep_mark_writes.load(std::sync::atomic::Ordering::SeqCst)
        }

        fn history_calls(&self) -> usize {
            *self.history_calls.lock().expect("lock")
        }

        fn user_info_calls(&self) -> usize {
            *self.user_info_calls.lock().expect("lock")
        }

        fn auth_test_calls(&self) -> usize {
            *self.auth_test_calls.lock().expect("lock")
        }

        fn fail_auth_test_transiently(&self) {
            *self.auth_test_transient.lock().expect("lock") = true;
        }

        fn rate_limit_auth_test(&self, retry_after: Duration) {
            *self.auth_test_rate_limited.lock().expect("lock") = Some(retry_after);
        }

        fn connected(&self) -> Option<bool> {
            *self.connected.lock().expect("lock")
        }

        fn seed_search(&self, matches: Vec<SlackSearchMatch>) {
            self.seed_search_pages(vec![matches]);
        }

        /// Seed several pages. The fake serves them in order, handing back
        /// the next index as the cursor, so a paging walk is exercised.
        fn seed_search_pages(&self, pages: Vec<Vec<SlackSearchMatch>>) {
            *self.search.lock().expect("lock") = pages;
        }

        /// How many times `method` was called, for the tests that assert a
        /// sweep did or did not spend a call.
        fn count_for(&self, method: &str) -> usize {
            match method {
                "search.messages" => *self.search_calls.lock().expect("lock"),
                other => panic!("the fake does not count {other}"),
            }
        }

        /// Every `search.messages` query, in call order, so a test can tell
        /// the mention sweep's `<@U1>` from the threads probe's `from:`.
        fn search_queries(&self) -> Vec<String> {
            self.search_queries.lock().expect("lock").clone()
        }

        fn auto_subscribed(&self) -> Vec<String> {
            self.auto_subscribed.lock().expect("lock").clone()
        }

        /// Make the Nth delivery attempt fail, so a test can assert how
        /// the sweep treats a partial failure.
        fn fail_delivery_at(&self, index: usize) {
            self.deliver_failures.lock().expect("lock").insert(index);
        }

        fn delivered_owners(&self) -> Vec<SlackThreadOwner> {
            self.delivered_owners.lock().expect("lock").clone()
        }

        fn delivery_classes(&self) -> Vec<DeliveryClass> {
            self.delivery_classes.lock().expect("lock").clone()
        }

        fn delivery_corrections(&self) -> Vec<Vec<SlackEditCorrection>> {
            self.delivery_corrections.lock().expect("lock").clone()
        }

        fn thread_cursor(
            &self,
            workspace: &str,
            conversation: &str,
            parent: &str,
        ) -> Option<String> {
            self.threads
                .lock()
                .expect("lock")
                .get(&format!("{workspace}/{conversation}/{parent}"))
                .map(|record| record.cursor.clone())
        }
    }

    #[async_trait::async_trait]
    impl SlackHost for FakeHost {
        fn client(
            &self,
            _workspace: &str,
            _timeout: Duration,
        ) -> Result<Arc<dyn SlackApi>, String> {
            let exposed = self.api_self.lock().expect("lock").clone();
            exposed.ok_or("the fake exposes no API; call set_api_self first".to_owned())
        }

        fn socket_api(
            &self,
            _workspace: &str,
            _timeout: Duration,
        ) -> Result<Option<Arc<dyn SocketApi>>, String> {
            Ok(self.socket_self.lock().expect("lock").clone())
        }

        fn user_id(&self, _workspace: &str) -> Option<String> {
            self.user_id_slot.lock().expect("lock").clone()
        }

        fn user_name(&self, workspace: &str, user: &str) -> Option<String> {
            self.cache_workspaces.lock().expect("lock").push(workspace.to_owned());
            self.resolved_names.lock().expect("lock").get(user).cloned()
        }

        fn set_user_name(&self, workspace: &str, user: &str, name: &str) {
            self.cache_workspaces.lock().expect("lock").push(workspace.to_owned());
            self.resolved_names.lock().expect("lock").insert(user.to_owned(), name.to_owned());
        }

        fn first_author_failure(&self, _workspace: &str, user: &str) -> bool {
            self.reported_failures.lock().expect("lock").insert(user.to_owned())
        }

        fn first_draft_user_failure(&self, _workspace: &str, user: &str) -> bool {
            self.reported_failures.lock().expect("lock").insert(user.to_owned())
        }

        fn subscriptions(&self, _workspace: &str) -> Vec<SlackSubscription> {
            self.subscriptions.lock().expect("lock").clone()
        }

        fn watermark(&self, workspace: &str, conversation: &str) -> Result<Option<String>, String> {
            Ok(self
                .watermarks
                .lock()
                .expect("lock")
                .get(&format!("{workspace}/{conversation}"))
                .cloned())
        }

        fn set_watermark(&self, workspace: &str, conversation: &str, ts: &str) {
            self.watermarks
                .lock()
                .expect("lock")
                .insert(format!("{workspace}/{conversation}"), ts.to_owned());
        }

        fn clear_watermark(&self, workspace: &str, conversation: &str) {
            self.watermarks.lock().expect("lock").remove(&format!("{workspace}/{conversation}"));
        }

        fn conversation_gone(&self, workspace: &str, conversation: &str) -> bool {
            self.gone_conversations
                .lock()
                .expect("lock")
                .contains(&format!("{workspace}/{conversation}"))
        }

        fn set_conversation_gone(&self, workspace: &str, conversation: &str, gone: bool) {
            let key = format!("{workspace}/{conversation}");
            let mut gone_set = self.gone_conversations.lock().expect("lock");
            if gone {
                gone_set.insert(key);
            } else {
                gone_set.remove(&key);
            }
        }

        fn retain_conversation_gone(&self, workspace: &str, watched: &HashSet<String>) {
            let prefix = format!("{workspace}/");
            self.gone_conversations.lock().expect("lock").retain(|key| {
                match key.strip_prefix(&prefix) {
                    Some(conversation) => watched.contains(conversation),
                    None => true,
                }
            });
        }

        fn set_connected(&self, _workspace: &str, connected: bool) {
            *self.connected.lock().expect("lock") = Some(connected);
        }

        /// Deliberately without the sweep's unnamed-only guard: the double
        /// records what it is told, so a test asserting the guard is
        /// testing the sweep's filter rather than the fake's copy of it.
        fn name_conversation(&self, workspace: &str, conversation: &str, name: &str) {
            for sub in self.subscriptions.lock().expect("lock").iter_mut() {
                if sub.workspace != workspace {
                    continue;
                }
                if let SlackSubscriptionTarget::Conversation { id, name: stored, .. } =
                    &mut sub.target
                    && id.as_str() == conversation
                {
                    *stored = Some(name.to_owned());
                }
            }
        }

        fn deliver(
            &self,
            project: &str,
            team_role: Option<&str>,
            messages: &[SlackMessage],
            class: DeliveryClass,
            corrections: &[SlackEditCorrection],
        ) -> SlackDelivery {
            self.delivery_classes.lock().expect("lock").push(class);
            self.delivery_corrections.lock().expect("lock").push(corrections.to_vec());
            // One attempt per batch, not per message: the whole slice lands
            // or none of it does, which is what `fail_delivery_at` indexes.
            let attempt = {
                let mut attempts = self.deliver_attempts.lock().expect("lock");
                *attempts += 1;
                *attempts - 1
            };
            if self.deliver_failures.lock().expect("lock").contains(&attempt) {
                return SlackDelivery::Failed;
            }
            // Land an armed follow in the middle of the walk: the owner is
            // on the row before the walk re-reads it.
            if let Some((key, late)) = self.follow_on_deliver.lock().expect("lock").take()
                && let Some(record) = self.threads.lock().expect("lock").get_mut(&key)
                && !record.owners.contains(&late)
            {
                record.owners.push(late);
            }
            let owner = SlackThreadOwner {
                project: project.to_owned(),
                team_role: team_role.map(str::to_owned),
            };
            // What this attempt hands over: everything, unless a hold is
            // armed. A hold covers the whole block or, with `held_ts`, the
            // one message at that ts; a held message is not recorded as
            // delivered, because another hand-off owns it.
            let (send, hold): (Vec<SlackMessage>, Vec<SlackMessage>) =
                if self.delivery_held.load(std::sync::atomic::Ordering::SeqCst) {
                    (Vec::new(), messages.to_vec())
                } else if let Some(held) = self.held_ts.lock().expect("lock").as_ref().cloned() {
                    let mut send = Vec::new();
                    let mut hold = Vec::new();
                    for message in messages {
                        if message.ts == held {
                            hold.push(message.clone());
                        } else {
                            send.push(message.clone());
                        }
                    }
                    (send, hold)
                } else {
                    (messages.to_vec(), Vec::new())
                };
            // **The in-memory delivery memory, as production keeps it.** The
            // same message to the same destination is a repeat, not a new
            // hand-off; only what this call actually hands over is recorded,
            // and a restart clears the memory while the durable records
            // survive.
            let send: Vec<SlackMessage> = {
                let mut memory = self.delivered_memory.lock().expect("lock");
                send.into_iter()
                    .filter(|message| {
                        memory.insert(subsystem::Slack::slack_delivery_key(
                            project, team_role, message,
                        ))
                    })
                    .collect()
            };
            self.batches.lock().expect("lock").push(send.clone());
            for message in &send {
                self.delivered.lock().expect("lock").push(message.clone());
                self.delivered_owners.lock().expect("lock").push(owner.clone());
            }
            let dispatched: Vec<String> = send.iter().map(|message| message.ts.clone()).collect();
            if hold.is_empty() {
                SlackDelivery::Committed { dispatched }
            } else {
                SlackDelivery::Held {
                    dispatched,
                    held: hold.iter().map(|message| message.ts.clone()).collect(),
                }
            }
        }

        /// Mirrors the real host's subscription prune and its participants:
        /// an owner whose subscription is gone is dropped, a participant
        /// stays whatever it holds, and a row with neither left is gone.
        /// The idle clock is off unless a test opts in with
        /// [`Self::mirror_idle_prune`], because most fixtures seed epoch-era
        /// cursors to force a walk and a clock would erase them.
        fn followed_threads(
            &self,
            workspace: &str,
            conversation: &str,
        ) -> Vec<SlackFollowedThread> {
            let prefix = format!("{workspace}/{conversation}/");
            let alive: HashSet<(String, Option<String>)> = self
                .subscriptions
                .lock()
                .expect("lock")
                .iter()
                .filter(|sub| sub.workspace == workspace)
                .map(|sub| (sub.project.clone(), sub.team_role.clone()))
                .collect();
            let mut threads = self.threads.lock().expect("lock");
            let keys: Vec<String> =
                threads.keys().filter(|key| key.starts_with(&prefix)).cloned().collect();
            let mut out = Vec::new();
            for key in keys {
                let Some(record) = threads.get_mut(&key) else { continue };
                record.owners.retain(|owner| {
                    alive.contains(&(owner.project.clone(), owner.team_role.clone()))
                });
                if record.owners.is_empty() && record.participants.is_empty() {
                    threads.remove(&key);
                    self.thread_deliveries
                        .lock()
                        .expect("lock")
                        .retain(|delivery, _| !delivery.starts_with(&format!("{key}/")));
                    continue;
                }
                // **The mirror follows the host's rule: a participating row is
                // never idle-pruned.** Only a row the user is not in ages out
                // on the workspace's clock.
                if self.idle_prune.load(std::sync::atomic::Ordering::SeqCst)
                    && !record.participating
                {
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::SystemTime::UNIX_EPOCH)
                        .map(|now| now.as_secs())
                        .unwrap_or_default();
                    let cursor_secs: u64 =
                        record.cursor.split('.').next().and_then(|s| s.parse().ok()).unwrap_or(0);
                    if now.saturating_sub(cursor_secs) / 86_400 >= 14 {
                        threads.remove(&key);
                        self.thread_deliveries
                            .lock()
                            .expect("lock")
                            .retain(|delivery, _| !delivery.starts_with(&format!("{key}/")));
                        self.reply_resumes
                            .lock()
                            .expect("lock")
                            .retain(|resume, _| !resume.starts_with(&format!("{key}/")));
                        continue;
                    }
                }
                out.push(SlackFollowedThread {
                    parent_ts: key
                        .rsplit('/')
                        .next()
                        .expect("the parent is the last part")
                        .to_owned(),
                    generation: record.generation,
                    dm_class: record.dm_class,
                    owners: record.owners.clone(),
                    participants: record.participants.clone(),
                    participating: record.participating,
                });
            }
            out
        }

        fn followed_conversations(&self, workspace: &str) -> Vec<String> {
            let prefix = format!("{workspace}/");
            let threads = self.threads.lock().expect("lock");
            let mut conversations: Vec<String> = threads
                .keys()
                .filter_map(|key| key.strip_prefix(&prefix))
                .filter_map(|rest| rest.split_once('/').map(|(conversation, _)| conversation))
                .map(str::to_owned)
                .collect();
            conversations.sort_unstable();
            conversations.dedup();
            conversations
        }

        fn sweep_resume(&self, workspace: &str, scope: &str) -> Result<Option<String>, String> {
            if self.fail_sweep_marks.load(std::sync::atomic::Ordering::SeqCst) {
                return Err("the store is down".to_owned());
            }
            Ok(self
                .sweep_marks
                .lock()
                .expect("lock")
                .get(&format!("{workspace}/{scope}/conversation"))
                .cloned())
        }

        fn set_sweep_resume(
            &self,
            workspace: &str,
            scope: &str,
            conversation: Option<&str>,
        ) -> Result<(), String> {
            if self.fail_sweep_marks.load(std::sync::atomic::Ordering::SeqCst) {
                return Err("the store is down".to_owned());
            }
            self.sweep_mark_writes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let key = format!("{workspace}/{scope}/conversation");
            let mut marks = self.sweep_marks.lock().expect("lock");
            match conversation {
                Some(conversation) => {
                    marks.insert(key, conversation.to_owned());
                }
                None => {
                    marks.remove(&key);
                }
            }
            Ok(())
        }

        fn thread_resume(&self, workspace: &str, scope: &str) -> Result<Option<String>, String> {
            if self.fail_sweep_marks.load(std::sync::atomic::Ordering::SeqCst) {
                return Err("the store is down".to_owned());
            }
            Ok(self
                .sweep_marks
                .lock()
                .expect("lock")
                .get(&format!("{workspace}/{scope}/thread"))
                .cloned())
        }

        fn set_thread_resume(
            &self,
            workspace: &str,
            scope: &str,
            position: Option<&str>,
        ) -> Result<(), String> {
            if self.fail_sweep_marks.load(std::sync::atomic::Ordering::SeqCst) {
                return Err("the store is down".to_owned());
            }
            self.sweep_mark_writes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let key = format!("{workspace}/{scope}/thread");
            let mut marks = self.sweep_marks.lock().expect("lock");
            match position {
                Some(position) => {
                    marks.insert(key, position.to_owned());
                }
                None => {
                    marks.remove(&key);
                }
            }
            Ok(())
        }

        fn first_sweep_mark_failure(&self, workspace: &str, scope: &str, kind: &str) -> bool {
            self.sweep_mark_failures
                .lock()
                .expect("lock")
                .insert(format!("{workspace}/{scope}/{kind}"))
        }

        fn sweep_instant(&self, workspace: &str, scope: &str) -> Result<Option<String>, String> {
            if self.fail_sweep_marks.load(std::sync::atomic::Ordering::SeqCst) {
                return Err("the store is down".to_owned());
            }
            Ok(self
                .sweep_marks
                .lock()
                .expect("lock")
                .get(&format!("{workspace}/{scope}/instant"))
                .cloned())
        }

        fn set_sweep_instant(
            &self,
            workspace: &str,
            scope: &str,
            instant: &str,
        ) -> Result<(), String> {
            if self.fail_sweep_marks.load(std::sync::atomic::Ordering::SeqCst) {
                return Err("the store is down".to_owned());
            }
            self.sweep_mark_writes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.sweep_marks
                .lock()
                .expect("lock")
                .insert(format!("{workspace}/{scope}/instant"), instant.to_owned());
            Ok(())
        }

        fn note_thread_walk_stalled(&self, workspace: &str, scope: &str) -> usize {
            let mut stalls = self.thread_walk_stalls.lock().expect("lock");
            let streak = stalls.entry(format!("{workspace}/{scope}")).or_insert(0);
            *streak += 1;
            *streak
        }

        fn reset_thread_walk_stalled(&self, workspace: &str, scope: &str) {
            self.thread_walk_stalls.lock().expect("lock").remove(&format!("{workspace}/{scope}"));
        }

        fn mention_delivered(&self, _workspace: &str) -> HashSet<(String, String)> {
            self.mention_delivered.lock().expect("lock").clone()
        }

        fn mark_mentions_delivered(&self, _workspace: &str, hits: &[(String, String)]) {
            self.mention_writes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut delivered = self.mention_delivered.lock().expect("lock");
            for (conversation, ts) in hits {
                delivered.insert((conversation.clone(), ts.clone()));
            }
        }

        fn history_resume(
            &self,
            workspace: &str,
            conversation: &str,
        ) -> Result<Option<String>, String> {
            if self.fail_sweep_marks.load(std::sync::atomic::Ordering::SeqCst) {
                return Err("the store is down".to_owned());
            }
            Ok(self
                .history_resumes
                .lock()
                .expect("lock")
                .get(&format!("{workspace}/{conversation}"))
                .cloned())
        }

        fn set_history_resume(
            &self,
            workspace: &str,
            conversation: &str,
            cursor: Option<&str>,
        ) -> Result<(), String> {
            if self.fail_sweep_marks.load(std::sync::atomic::Ordering::SeqCst) {
                return Err("the store is down".to_owned());
            }
            let key = format!("{workspace}/{conversation}");
            let mut resumes = self.history_resumes.lock().expect("lock");
            match cursor {
                Some(cursor) => {
                    resumes.insert(key, cursor.to_owned());
                }
                None => {
                    resumes.remove(&key);
                }
            }
            Ok(())
        }

        fn reply_resume(
            &self,
            workspace: &str,
            conversation: &str,
            parent_ts: &str,
        ) -> Result<Option<String>, String> {
            if self.fail_sweep_marks.load(std::sync::atomic::Ordering::SeqCst) {
                return Err("the store is down".to_owned());
            }
            Ok(self
                .reply_resumes
                .lock()
                .expect("lock")
                .get(&format!("{workspace}/{conversation}/{parent_ts}"))
                .cloned())
        }

        fn set_reply_resume(
            &self,
            workspace: &str,
            conversation: &str,
            parent_ts: &str,
            cursor: Option<&str>,
            generation: u64,
        ) -> Result<(), String> {
            if self.fail_sweep_marks.load(std::sync::atomic::Ordering::SeqCst) {
                return Err("the store is down".to_owned());
            }
            // Mirror the store's guard: a write lands only on the row the
            // walk listed, so a sweep passing a constant generation fails
            // here as it would in production.
            let same_row = self
                .threads
                .lock()
                .expect("lock")
                .get(&format!("{workspace}/{conversation}/{parent_ts}"))
                .is_some_and(|record| record.generation == generation);
            if !same_row {
                return Ok(());
            }
            let key = format!("{workspace}/{conversation}/{parent_ts}");
            let mut resumes = self.reply_resumes.lock().expect("lock");
            match cursor {
                Some(cursor) => {
                    resumes.insert(key, cursor.to_owned());
                }
                None => {
                    resumes.remove(&key);
                }
            }
            Ok(())
        }

        async fn list_conversations_cached(
            &self,
            api: &dyn SlackApi,
            workspace: &str,
        ) -> Result<ConversationWalk, Box<WalkFailure>> {
            let hook = self.warm_hook.lock().expect("lock").clone();
            if let Some(hook) = hook {
                struct NotifyOnDrop(Arc<std::sync::atomic::AtomicBool>);
                impl Drop for NotifyOnDrop {
                    fn drop(&mut self) {
                        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                }
                let _notify = NotifyOnDrop(hook.cancelled);
                hook.entered.store(true, std::sync::atomic::Ordering::SeqCst);
                std::future::pending::<()>().await;
            }
            if let Some((at, conversations)) =
                self.conversations_cache.lock().expect("lock").as_ref()
                && at.elapsed() < CONVERSATION_TTL
            {
                return Ok(ConversationWalk {
                    conversations: conversations.clone(),
                    pages: 0,
                    resume: None,
                    stop: WalkStop::Complete,
                });
            }
            let (conversations, pages) = api.list_conversations().await.map_err(|error| {
                Box::new(WalkFailure {
                    error,
                    conversations: Vec::new(),
                    pages: 0,
                    resume: None,
                    attempted: true,
                })
            })?;
            *self.conversations_cache.lock().expect("lock") =
                Some((std::time::Instant::now(), conversations.clone()));
            // A fresh walk clears the gone verdicts for the conversations it
            // names, whichever caller asked for the walk.
            let prefix = format!("{workspace}/");
            let listed: HashSet<&str> = conversations.iter().map(|held| held.id.as_str()).collect();
            self.gone_conversations.lock().expect("lock").retain(|key| {
                match key.strip_prefix(&prefix) {
                    Some(conversation) => !listed.contains(conversation),
                    None => true,
                }
            });
            Ok(ConversationWalk { conversations, pages, resume: None, stop: WalkStop::Complete })
        }

        fn list_conversations_live(&self, _workspace: &str) -> Option<ConversationWalk> {
            self.conversations_cache.lock().expect("lock").as_ref().map(|(_, conversations)| {
                ConversationWalk {
                    conversations: conversations.clone(),
                    pages: 0,
                    resume: None,
                    stop: WalkStop::Complete,
                }
            })
        }

        fn conversation_class(
            &self,
            workspace: &str,
            conversation: &str,
        ) -> Option<SlackConversation> {
            self.conversation_classes
                .lock()
                .expect("lock")
                .get(&format!("{workspace}/{conversation}"))
                .cloned()
        }

        fn remember_conversation_class(&self, workspace: &str, conversation: SlackConversation) {
            self.conversation_classes
                .lock()
                .expect("lock")
                .insert(format!("{workspace}/{}", conversation.id), conversation);
        }

        fn class_lookup_failed_recently(&self, workspace: &str, conversation: &str) -> bool {
            let key = format!("{workspace}/{conversation}");
            let mut failures = self.class_lookup_failures.lock().expect("lock");
            match failures.get(&key) {
                Some(at) if at.elapsed() < super::socket::CLASS_LOOKUP_FAILURE_TTL => true,
                Some(_) => {
                    failures.remove(&key);
                    false
                }
                None => false,
            }
        }

        fn remember_class_lookup_failure(&self, workspace: &str, conversation: &str) {
            self.class_lookup_failures
                .lock()
                .expect("lock")
                .insert(format!("{workspace}/{conversation}"), std::time::Instant::now());
        }

        fn thread_watermark(
            &self,
            workspace: &str,
            conversation: &str,
            parent_ts: &str,
        ) -> Result<Option<String>, String> {
            if self.fail_thread_watermark_reads.load(std::sync::atomic::Ordering::SeqCst) {
                return Err("the thread cursor read failed".to_owned());
            }
            Ok(self
                .threads
                .lock()
                .expect("lock")
                .get(&format!("{workspace}/{conversation}/{parent_ts}"))
                .map(|record| record.cursor.clone()))
        }

        fn set_thread_watermark(
            &self,
            workspace: &str,
            conversation: &str,
            parent_ts: &str,
            ts: &str,
            generation: u64,
            destinations: &[SlackThreadOwner],
        ) {
            // Mirror the host: only the row the walk listed moves, a missing
            // row is a pruned thread rather than a new one, an owner added
            // since the walk's snapshot holds the cursor, and the cursor
            // only moves forward.
            let mut threads = self.threads.lock().expect("lock");
            if let Some(record) =
                threads.get_mut(&format!("{workspace}/{conversation}/{parent_ts}"))
                && record.generation == generation
                && record
                    .owners
                    .iter()
                    .chain(record.participants.iter())
                    .all(|owner| destinations.contains(owner))
                && ts > record.cursor.as_str()
            {
                record.cursor = ts.to_owned();
            }
        }

        fn mark_thread_participating(
            &self,
            workspace: &str,
            conversation: &str,
            parent_ts: &str,
            generation: u64,
        ) {
            let mut threads = self.threads.lock().expect("lock");
            if let Some(record) =
                threads.get_mut(&format!("{workspace}/{conversation}/{parent_ts}"))
                && record.generation == generation
            {
                record.participating = true;
            }
        }

        fn thread_generation(
            &self,
            workspace: &str,
            conversation: &str,
            parent_ts: &str,
        ) -> Result<Option<u64>, String> {
            if self.fail_thread_generation.load(std::sync::atomic::Ordering::SeqCst) {
                return Err("the thread row cannot be read".to_owned());
            }
            Ok(self
                .threads
                .lock()
                .expect("lock")
                .get(&format!("{workspace}/{conversation}/{parent_ts}"))
                .map(|record| record.generation))
        }

        fn mark_thread_dm_class(
            &self,
            workspace: &str,
            conversation: &str,
            parent_ts: &str,
            dm_class: bool,
        ) {
            let mut threads = self.threads.lock().expect("lock");
            if let Some(record) =
                threads.get_mut(&format!("{workspace}/{conversation}/{parent_ts}"))
            {
                record.dm_class = Some(dm_class);
            }
        }

        fn unclassified_thread_age(
            &self,
            workspace: &str,
            conversation: &str,
            parent_ts: &str,
        ) -> Option<Duration> {
            let key = format!("{workspace}/{conversation}/{parent_ts}");
            match self.unclassified.lock().expect("lock").entry(key) {
                std::collections::hash_map::Entry::Occupied(entry) => Some(entry.get().elapsed()),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    entry.insert(std::time::Instant::now());
                    None
                }
            }
        }

        fn thread_full_read_at(
            &self,
            workspace: &str,
            conversation: &str,
            parent_ts: &str,
        ) -> Option<std::time::Instant> {
            self.thread_full_reads
                .lock()
                .expect("lock")
                .get(&format!("{workspace}/{conversation}/{parent_ts}"))
                .copied()
        }

        fn mark_thread_full_read(
            &self,
            workspace: &str,
            conversation: &str,
            parent_ts: &str,
            at: std::time::Instant,
            generation: u64,
        ) {
            let same_row = self
                .threads
                .lock()
                .expect("lock")
                .get(&format!("{workspace}/{conversation}/{parent_ts}"))
                .is_some_and(|record| record.generation == generation);
            if same_row {
                self.thread_full_reads
                    .lock()
                    .expect("lock")
                    .insert(format!("{workspace}/{conversation}/{parent_ts}"), at);
            }
        }

        fn thread_first_walk(&self, workspace: &str, conversation: &str, parent_ts: &str) -> bool {
            self.thread_first_walks
                .lock()
                .expect("lock")
                .contains(&format!("{workspace}/{conversation}/{parent_ts}"))
        }

        fn clear_thread_first_walk(
            &self,
            workspace: &str,
            conversation: &str,
            parent_ts: &str,
            generation: u64,
        ) {
            let same_row = self
                .threads
                .lock()
                .expect("lock")
                .get(&format!("{workspace}/{conversation}/{parent_ts}"))
                .is_some_and(|record| record.generation == generation);
            if same_row {
                self.thread_first_walks
                    .lock()
                    .expect("lock")
                    .remove(&format!("{workspace}/{conversation}/{parent_ts}"));
            }
        }

        fn thread_edit_watermark(
            &self,
            workspace: &str,
            conversation: &str,
            parent_ts: &str,
        ) -> Option<String> {
            let key = format!("{workspace}/{conversation}/{parent_ts}");
            if let Some(mark) = self.thread_edit_watermarks.lock().expect("lock").get(&key).cloned()
            {
                return Some(mark);
            }
            // The row is where a real host keeps it, so a restart reads it
            // back instead of judging the whole thread from the beginning.
            // A row with no stamp is approximated by its cursor, the same
            // fallback the real host applies.
            self.threads.lock().expect("lock").get(&key).and_then(|record| {
                record.edit_watermark.clone().or_else(|| Some(record.cursor.clone()))
            })
        }

        fn set_thread_edit_watermark(
            &self,
            workspace: &str,
            conversation: &str,
            parent_ts: &str,
            ts: &str,
            generation: u64,
        ) {
            let key = format!("{workspace}/{conversation}/{parent_ts}");
            {
                let mut threads = self.threads.lock().expect("lock");
                match threads.get_mut(&key) {
                    Some(record) if record.generation == generation => {
                        record.edit_watermark = Some(ts.to_owned());
                    }
                    // A row re-created under the same key is a different
                    // thread: neither its stamp nor the cache moves.
                    Some(_) => return,
                    None => {}
                }
            }
            self.thread_edit_watermarks.lock().expect("lock").insert(key, ts.to_owned());
        }

        fn thread_delivery(
            &self,
            workspace: &str,
            conversation: &str,
            parent_ts: &str,
            owner: &SlackThreadOwner,
        ) -> Option<String> {
            let role = owner.team_role.as_deref().unwrap_or("-");
            self.thread_deliveries
                .lock()
                .expect("lock")
                .get(&format!("{workspace}/{conversation}/{parent_ts}/{}/{role}", owner.project))
                .cloned()
        }

        fn set_thread_delivery(
            &self,
            workspace: &str,
            conversation: &str,
            parent_ts: &str,
            owner: &SlackThreadOwner,
            ts: &str,
            generation: u64,
        ) {
            // Mirror the host: the high-water lands only on the row the
            // walk listed.
            let same_row = self
                .threads
                .lock()
                .expect("lock")
                .get(&format!("{workspace}/{conversation}/{parent_ts}"))
                .is_some_and(|record| record.generation == generation);
            if !same_row {
                return;
            }
            let role = owner.team_role.as_deref().unwrap_or("-");
            let key = format!("{workspace}/{conversation}/{parent_ts}/{}/{role}", owner.project);
            let mut deliveries = self.thread_deliveries.lock().expect("lock");
            let entry = deliveries.entry(key).or_default();
            if ts > entry.as_str() {
                *entry = ts.to_owned();
            }
        }

        fn follow_thread_anchored(
            &self,
            workspace: &str,
            conversation: &str,
            parent_ts: &str,
            anchor: ThreadOwnerAnchor,
            since: &str,
        ) {
            let key = format!("{workspace}/{conversation}/{parent_ts}");
            let created = {
                let mut threads = self.threads.lock().expect("lock");
                let entry = threads.entry(key.clone());
                let created = matches!(&entry, std::collections::hash_map::Entry::Vacant(_));
                let record = entry.or_insert_with(|| {
                    // The real host starts a new thread at the caller's
                    // since, so the first replies walk reaches everything
                    // after the message that anchored it.
                    SlackThreadRecord {
                        cursor: since.to_owned(),
                        generation: self
                            .next_generation
                            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                            + 1,
                        dm_class: None,
                        edit_watermark: Some(since.to_owned()),
                        anchors: Vec::new(),
                        owners: Vec::new(),
                        participants: Vec::new(),
                        participating: false,
                    }
                });
                record.add_anchor(anchor);
                created
            };
            if created {
                self.thread_first_walks.lock().expect("lock").insert(key.clone());
                self.thread_edit_watermarks.lock().expect("lock").insert(key, since.to_owned());
            }
        }

        fn auto_subscribe(&self, workspace: &str, message: &SlackMessage) -> bool {
            let already =
                self.subscriptions.lock().expect("lock").iter().any(|sub| match &sub.target {
                    SlackSubscriptionTarget::Conversation { id, .. } => id == &message.conversation,
                    SlackSubscriptionTarget::DirectMessages | SlackSubscriptionTarget::Mentions => {
                        false
                    }
                });
            if already {
                return false;
            }
            // Mirrors the real host: the new subscription's cursor starts
            // at the mention, so the channel's past is not swept.
            self.watermarks
                .lock()
                .expect("lock")
                .insert(format!("{}/{}", workspace, message.conversation), message.ts.clone());
            self.subscriptions.lock().expect("lock").push(SlackSubscription {
                id: uuid::Uuid::new_v4(),
                workspace: workspace.to_owned(),
                project: "forge".to_owned(),
                team_role: None,
                target: SlackSubscriptionTarget::Conversation {
                    id: message.conversation.clone(),
                    name: None,
                    mode: SlackWatchMode::All,
                },
                created_at: std::time::SystemTime::UNIX_EPOCH,
            });
            self.auto_subscribed.lock().expect("lock").push(message.conversation.clone());
            true
        }

        fn own_post_by(
            &self,
            workspace: &str,
            conversation: &str,
            ts: &str,
            owner: &SlackThreadOwner,
        ) -> bool {
            match self
                .own_posts
                .lock()
                .expect("lock")
                .get(&format!("{workspace}/{conversation}/{ts}"))
            {
                None => false,
                // An old row refuses everyone, the real host's fallback.
                Some(None) => true,
                Some(Some(poster)) => poster == owner,
            }
        }

        fn own_post_any(&self, workspace: &str, conversation: &str, ts: &str) -> bool {
            self.own_posts
                .lock()
                .expect("lock")
                .contains_key(&format!("{workspace}/{conversation}/{ts}"))
        }

        fn post_in_flight(&self, workspace: &str, conversation: &str) -> Option<Duration> {
            self.inflight
                .lock()
                .expect("lock")
                .contains(&format!("{workspace}/{conversation}"))
                .then(Duration::default)
        }
    }

    #[async_trait::async_trait]
    impl SlackApi for FakeHost {
        async fn auth_test(&self) -> Result<AuthTest, SlackError> {
            *self.auth_test_calls.lock().expect("lock") += 1;
            if let Some(retry_after) = *self.auth_test_rate_limited.lock().expect("lock") {
                return Err(SlackError::RateLimited {
                    method: "auth.test".to_owned(),
                    retry_after,
                });
            }
            if *self.auth_test_transient.lock().expect("lock") {
                return Err(SlackError::Transport {
                    method: "auth.test".to_owned(),
                    detail: "the socket is down".to_owned(),
                });
            }
            Ok(AuthTest {
                team: "Test".to_owned(),
                user: "tester".to_owned(),
                team_id: "T1".to_owned(),
                user_id: self.user_id_slot.lock().expect("lock").clone().unwrap_or_default(),
                url: "https://test.slack.com/".to_owned(),
            })
        }

        async fn list_conversations(&self) -> Result<(Vec<SlackConversation>, usize), SlackError> {
            self.list_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if let Some(retry_after) = self.rate_limited {
                return Err(SlackError::RateLimited {
                    method: "users.conversations".to_owned(),
                    retry_after,
                });
            }
            Ok((self.conversations.lock().expect("lock").clone(), 1))
        }

        async fn conversation_info(&self, channel: &str) -> Result<SlackConversation, SlackError> {
            self.conversation_info_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if let Some(retry_after) = *self.conversation_info_rate_limited.lock().expect("lock") {
                return Err(SlackError::RateLimited {
                    method: "conversations.info".to_owned(),
                    retry_after,
                });
            }
            let delay = *self.conversation_info_delay.lock().expect("lock");
            if let Some(delay) = delay {
                tokio::time::sleep(delay).await;
            }
            self.conversations
                .lock()
                .expect("lock")
                .iter()
                .find(|known| known.id == channel)
                .cloned()
                .ok_or_else(|| SlackError::Api {
                    method: "conversations.info".to_owned(),
                    error: "channel_not_found".to_owned(),
                    needed: None,
                })
        }

        async fn history(
            &self,
            channel: &str,
            oldest: Option<&str>,
            _newest: Option<&str>,
            _limit: u32,
            cursor: Option<&str>,
        ) -> Result<MessagePage, SlackError> {
            let call = {
                let mut calls = self.history_calls.lock().expect("lock");
                let call = *calls;
                *calls += 1;
                call
            };
            self.history_order.lock().expect("lock").push(channel.to_owned());
            if *self.history_fail_at.lock().expect("lock") == Some(call) {
                return Err(SlackError::Api {
                    method: "conversations.history".to_owned(),
                    error: "internal_error".to_owned(),
                    needed: None,
                });
            }
            if *self.history_rate_limit_at.lock().expect("lock") == Some(call) {
                return Err(SlackError::RateLimited {
                    method: "conversations.history".to_owned(),
                    retry_after: Duration::from_secs(1),
                });
            }
            {
                let mut calls = self.history_rate_limited_calls.lock().expect("lock");
                if let Some(left) = calls.get_mut(channel)
                    && *left > 0
                {
                    *left -= 1;
                    return Err(SlackError::RateLimited {
                        method: "conversations.history".to_owned(),
                        retry_after: Duration::from_secs(1),
                    });
                }
            }
            if let Some(retry_after) = self.rate_limited {
                return Err(SlackError::RateLimited {
                    method: "conversations.history".to_owned(),
                    retry_after,
                });
            }
            if let Some(error) = self.history_errors.lock().expect("lock").get(channel) {
                return Err(error.clone());
            }
            let pages = self.history.lock().expect("lock");
            let Some(seeded) = pages.get(channel) else {
                return Ok(MessagePage { messages: Vec::new(), next_cursor: None });
            };
            let index = cursor.and_then(|cursor| cursor.parse::<usize>().ok()).unwrap_or(0);
            // `oldest` is honoured, the way Slack honours it, so that the
            // window read and the cursor read are distinguishable: a fake
            // that ignored it would let the window read be swapped for the
            // cursor read with every test still green.
            let messages = seeded.get(index).cloned().unwrap_or_default();
            let messages = match oldest {
                Some(oldest) => {
                    messages.into_iter().filter(|message| message.ts.as_str() > oldest).collect()
                }
                None => messages,
            };
            Ok(MessagePage {
                messages,
                next_cursor: (index + 1 < seeded.len()).then(|| (index + 1).to_string()),
            })
        }

        async fn replies(
            &self,
            channel: &str,
            ts: &str,
            oldest: Option<&str>,
            limit: u32,
            cursor: Option<&str>,
        ) -> Result<MessagePage, SlackError> {
            self.replies_limits.lock().expect("lock").push(limit);
            self.replies_parents.lock().expect("lock").push(ts.to_owned());
            let call = {
                let mut calls = self.replies_calls.lock().expect("lock");
                let call = *calls;
                *calls += 1;
                call
            };
            if *self.replies_rate_limit_at.lock().expect("lock") == Some(call) {
                return Err(SlackError::RateLimited {
                    method: "conversations.replies".to_owned(),
                    retry_after: Duration::from_secs(5),
                });
            }
            if let Some(error) = self.replies_errors.lock().expect("lock").get(channel) {
                return Err(error.clone());
            }
            self.replies_oldest.lock().expect("lock").push(oldest.map(str::to_owned));
            let pages = self.replies.lock().expect("lock");
            let Some(seeded) = pages.get(&format!("{channel}/{ts}")) else {
                return Ok(MessagePage { messages: Vec::new(), next_cursor: None });
            };
            let index = cursor.and_then(|cursor| cursor.parse::<usize>().ok()).unwrap_or(0);
            // `oldest` is honoured, so a test that asserts the walk reads a
            // thread's WHOLE reply set is pinning the argument it passes -
            // a fake that ignored it would keep passing either way.
            let messages = seeded.get(index).cloned().unwrap_or_default();
            let messages = match oldest {
                Some(oldest) => {
                    messages.into_iter().filter(|message| message.ts.as_str() > oldest).collect()
                }
                None => messages,
            };
            Ok(MessagePage {
                messages,
                next_cursor: (index + 1 < seeded.len()).then(|| (index + 1).to_string()),
            })
        }

        async fn post_message(
            &self,
            _channel: &str,
            _text: &str,
            _thread_ts: Option<&str>,
        ) -> Result<PostedMessage, SlackError> {
            Ok(PostedMessage { channel: None, ts: "1.0".to_owned() })
        }

        async fn update_message(
            &self,
            _channel: &str,
            _ts: &str,
            _text: &str,
        ) -> Result<(), SlackError> {
            Ok(())
        }

        async fn delete_message(&self, _channel: &str, _ts: &str) -> Result<(), SlackError> {
            Ok(())
        }

        async fn set_reaction(
            &self,
            _channel: &str,
            _ts: &str,
            _name: &str,
            _add: bool,
        ) -> Result<(), SlackError> {
            Ok(())
        }

        async fn get_bytes(&self, _url: &str) -> Result<Vec<u8>, SlackError> {
            Ok(Vec::new())
        }

        async fn post_bytes(&self, _url: &str, _body: Vec<u8>) -> Result<(), SlackError> {
            Ok(())
        }

        async fn file_info(&self, _id: &str) -> Result<SlackFile, SlackError> {
            Ok(SlackFile {
                id: String::new(),
                name: String::new(),
                url_private: String::new(),
                shares: SlackFileShares::default(),
            })
        }

        async fn get_upload_url(
            &self,
            _name: &str,
            _length: usize,
        ) -> Result<(String, String), SlackError> {
            Ok((String::new(), String::new()))
        }

        async fn complete_upload(
            &self,
            _file_id: &str,
            _channel: &str,
            _thread_ts: Option<&str>,
        ) -> Result<Vec<SlackFile>, SlackError> {
            Ok(Vec::new())
        }

        async fn search_messages(
            &self,
            query: &str,
            _count: u32,
            cursor: Option<&str>,
        ) -> Result<SearchPage, SlackError> {
            *self.search_calls.lock().expect("lock") += 1;
            self.search_queries.lock().expect("lock").push(query.to_owned());
            {
                let mut calls = self.search_rate_limited_calls.lock().expect("lock");
                if *calls > 0 {
                    *calls -= 1;
                    return Err(SlackError::RateLimited {
                        method: "search.messages".to_owned(),
                        retry_after: Duration::from_secs(1),
                    });
                }
            }
            let seeded = self.search.lock().expect("lock");
            let index = cursor.and_then(|cursor| cursor.parse::<usize>().ok()).unwrap_or(0);
            let _ = query;
            let page = seeded.get(index).cloned().unwrap_or_default();
            Ok(SearchPage {
                matches: page,
                next_cursor: (index + 1 < seeded.len()).then(|| (index + 1).to_string()),
            })
        }

        async fn user_info(&self, user: &str) -> Result<SlackUser, SlackError> {
            *self.user_info_calls.lock().expect("lock") += 1;
            let gate = self.users_info_gate.lock().expect("lock").clone();
            if let Some(gate) = gate {
                let _permit = gate.acquire().await.expect("the test keeps the gate open");
            }
            if let Some(retry_after) = *self.user_info_rate_limited.lock().expect("lock") {
                return Err(SlackError::RateLimited {
                    method: "users.info".to_owned(),
                    retry_after,
                });
            }
            if *self.user_info_transient.lock().expect("lock") {
                return Err(SlackError::Transport {
                    method: "users.info".to_owned(),
                    detail: "connection reset".to_owned(),
                });
            }
            let delay = *self.user_info_delay.lock().expect("lock");
            if let Some(delay) = delay {
                tokio::time::sleep(delay).await;
            }
            let name = self.user_names.lock().expect("lock").get(user).cloned();
            let Some(name) = name else {
                return Err(SlackError::Api {
                    method: "users.info".to_owned(),
                    error: "user_not_found".to_owned(),
                    needed: None,
                });
            };
            Ok(SlackUser {
                id: user.to_owned(),
                name,
                real_name: None,
                tz: None,
                deleted: false,
                profile: None,
            })
        }

        async fn list_users(&self) -> Result<Vec<SlackUser>, SlackError> {
            Ok(Vec::new())
        }

        async fn pins(&self, _channel: &str) -> Result<Vec<SlackPin>, SlackError> {
            Ok(Vec::new())
        }

        async fn bookmarks(&self, _channel: &str) -> Result<Vec<SlackBookmark>, SlackError> {
            Ok(Vec::new())
        }
    }

    #[test]
    fn a_search_always_asks_for_timestamp_order() {
        // The default is relevance, which ranked a 22-hour-old match above
        // a 2.6-hour-old one during the probe.
        let params = search_params("granite", 20);
        assert_eq!(
            params.iter().find(|(key, _)| *key == "sort").map(|(_, value)| value.as_str()),
            Some("timestamp"),
        );
    }

    /// A file-share mention carries its files in the hit: the ids are
    /// what slack__attachment fetches with, so delivery loses nothing on
    /// a no-text file share.
    #[test]
    fn a_search_hit_carries_its_files() {
        let body = r#"{"ok":true,"messages":{"matches":[
            {"ts":"100.1","text":"","channel":{"id":"C1"},"user":"U9",
             "files":[{"id":"F1","name":"notes.txt","url_private":"https://files/x"}]}]}}"#;
        let page = decode_search(body).expect("decodes");
        assert_eq!(page.matches.len(), 1);
        assert_eq!(page.matches[0].files.len(), 1, "the file rides on the hit");
        assert_eq!(page.matches[0].files[0].id, "F1");
    }

    #[test]
    fn a_search_decodes_matches_and_their_channel_names() {
        let body = r#"{"ok":true,"messages":{"total":2,"matches":[
            {"ts":"100.1","text":"hello","channel":{"id":"C1","name":"general"},"username":"alex"},
            {"ts":"200.2","text":"world","channel":{"id":"D1","is_im":true},"username":"other"}]}}"#;
        let page = decode_search(body).expect("decodes");
        let matches = &page.matches;
        assert_eq!(matches.len(), 2);
        assert_eq!(matches[0].conversation_id, "C1");
        assert_eq!(matches[0].conversation_name.as_deref(), Some("general"));
        assert_eq!(matches[0].username.as_deref(), Some("alex"));
        assert_eq!(matches[1].conversation_name, None, "a DM has no name");
        assert_eq!(page.next_cursor, None);
    }

    #[test]
    fn a_user_lookup_decodes_the_display_name() {
        let body = r#"{"ok":true,"user":{"id":"U1","name":"alex","real_name":"Alex Doe","tz":"Asia/Kolkata"}}"#;
        let user = decode_user(body).expect("decodes");
        assert_eq!(user.name, "alex");
        assert_eq!(user.tz.as_deref(), Some("Asia/Kolkata"));
    }

    /// The resolver matches on the display name as well as the handle and
    /// real name, and a deactivated member's row is kept (and flagged) so
    /// the caller can exclude it rather than not knowing it exists.
    #[test]
    fn a_users_page_decodes_a_members_display_name_and_deleted_flag() {
        let body = r#"{
          "ok": true,
          "members": [
            {"id":"U1","name":"alex","real_name":"Alex Doe",
             "profile":{"display_name":"alex"}},
            {"id":"U2","name":"gina","deleted":true,
             "profile":{"display_name":"Gina Abrams"}}
          ],
          "response_metadata": {"next_cursor": "next"}
        }"#;
        let page = decode_users_page(body).expect("decodes");
        assert_eq!(page.members.len(), 2, "both rows survive the decode");
        assert_eq!(
            page.members[0].profile.as_ref().and_then(|p| p.display_name.as_deref()),
            Some("alex"),
            "the display name is what people type and the handle is not",
        );
        assert!(!page.members[0].deleted);
        assert!(page.members[1].deleted, "a deactivated member is flagged, not dropped");
        assert_eq!(page.next_cursor.as_deref(), Some("next"), "the walk can continue");
    }

    /// A `users.list` source that never stops handing back a cursor, so the
    /// walk's page cap is reachable without HTTP.
    #[derive(Default)]
    struct EndlessUsers {
        pages: std::sync::atomic::AtomicUsize,
    }

    #[async_trait::async_trait]
    impl UsersPages for EndlessUsers {
        async fn users_page(&self, _cursor: Option<&str>) -> Result<UsersPage, SlackError> {
            self.pages.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(UsersPage {
                members: vec![SlackUser {
                    id: "U1".to_owned(),
                    name: "alex".to_owned(),
                    real_name: None,
                    tz: None,
                    deleted: false,
                    profile: None,
                }],
                next_cursor: Some("more".to_owned()),
            })
        }
    }

    /// The cap is what stops a cursor that never ends; the rows already read
    /// are the answer rather than an error.
    #[tokio::test]
    async fn a_user_walk_stops_at_its_page_cap_and_keeps_what_it_read() {
        let source = EndlessUsers::default();

        let users = walk_users(&source).await.expect("the cap ends the walk without failing");

        assert_eq!(users.len(), MAX_USER_PAGES, "every page read is kept");
        assert_eq!(
            source.pages.load(std::sync::atomic::Ordering::SeqCst),
            MAX_USER_PAGES,
            "the walk stopped at the cap instead of following the cursor forever",
        );
    }

    #[test]
    fn a_file_lookup_decodes_its_private_url() {
        let body = r#"{"ok":true,"file":{"id":"F1","name":"notes.txt","url_private":"https://files.slack.com/x"}}"#;
        let file = decode_file(body).expect("decodes");
        assert_eq!(file.name, "notes.txt");
        assert_eq!(file.url_private, "https://files.slack.com/x");
    }

    /// A posted file's message is named only on the file's shares, and the
    /// share's own conversation is the channel Slack posted into - not the
    /// string the upload was addressed with.
    #[test]
    fn a_files_shares_name_the_messages_it_was_posted_as() {
        let body = r#"{"ok":true,"file":{"id":"F1","name":"notes.txt",
            "shares":{
              "public":{"C1":[{"ts":"1700000000.000100"}]},
              "private":{"D2":[{"ts":"1700000000.000200"}]}}}}"#;
        let file = decode_file(body).expect("decodes");
        assert_eq!(
            shared_messages(&file),
            vec![
                ("C1".to_owned(), "1700000000.000100".to_owned()),
                ("D2".to_owned(), "1700000000.000200".to_owned()),
            ],
            "both visibility groups name their own conversation's message",
        );

        let unshared =
            decode_file(r#"{"ok":true,"file":{"id":"F2","shares":null}}"#).expect("decodes");
        assert!(
            shared_messages(&unshared).is_empty(),
            "an explicit null shares is no shares, not a decode failure",
        );
    }

    #[test]
    fn a_draft_at_the_limit_is_one_post_and_a_longer_one_is_split() {
        let exact = "a".repeat(POST_LIMIT);
        assert_eq!(split_for_post(&exact).len(), 1, "a draft that fits posts as one message");

        let over = "a".repeat(POST_LIMIT + 1);
        let parts = split_for_post(&over);
        assert!(parts.len() > 1, "one character over must be split, not truncated: {parts:?}");
        assert!(
            parts.iter().all(|part| part.chars().count() <= POST_LIMIT),
            "no part may reach the point Slack truncates at",
        );
        assert_eq!(
            parts.iter().map(|part| part.matches('a').count()).sum::<usize>(),
            POST_LIMIT + 1,
            "splitting must carry every character",
        );
    }

    /// What the one-shot server saw. The URL is on 127.0.0.1 with an
    /// ephemeral port, so the byte helpers need no Slack credential.
    #[derive(Default, Debug)]
    struct SeenRequest {
        authorization: Option<String>,
        body: Vec<u8>,
    }

    fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        haystack.windows(needle.len()).position(|window| window == needle)
    }

    /// Header NAMES are case-insensitive, values are not: lowercasing the
    /// whole head would turn `Bearer xoxp-test` into `bearer xoxp-test`
    /// and hide a real mismatch behind a scaffolding bug.
    fn content_length(head: &str) -> Option<usize> {
        head.lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.trim().eq_ignore_ascii_case("content-length"))
            .and_then(|(_, value)| value.trim().parse().ok())
    }

    fn header_value(head: &str, wanted: &str) -> Option<String> {
        head.lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.trim().eq_ignore_ascii_case(wanted))
            .map(|(_, value)| value.trim().to_owned())
    }

    /// Serve exactly one request and close, on a background thread, so a
    /// test can assert on what actually went over the wire. `std::net`
    /// rather than `tokio::net` because this workspace's tokio has no
    /// `net` feature and a test is not a reason to add one.
    fn spawn_one_shot_server(
        status: &'static str,
        response_body: &'static str,
    ) -> (String, std::thread::JoinHandle<SeenRequest>) {
        use std::io::{Read, Write};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a port");
        let addr = listener.local_addr().expect("local addr");
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept one connection");
            let mut raw = Vec::new();
            let mut chunk = [0u8; 1024];
            loop {
                let read = stream.read(&mut chunk).expect("read the request");
                if read == 0 {
                    break;
                }
                raw.extend_from_slice(&chunk[..read]);
                if let Some(end) = find_subslice(&raw, b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&raw[..end]).to_string();
                    let declared = content_length(&head).unwrap_or(0);
                    if raw.len() >= end + 4 + declared {
                        break;
                    }
                }
            }

            let end = find_subslice(&raw, b"\r\n\r\n").expect("a complete request");
            let head = String::from_utf8_lossy(&raw[..end]).to_string();
            let authorization = header_value(&head, "authorization");
            let body = raw[end + 4..].to_vec();

            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response_body}",
                response_body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
            SeenRequest { authorization, body }
        });
        (format!("http://{addr}/file"), handle)
    }

    #[tokio::test]
    async fn get_bytes_sends_the_bearer_header() {
        let (url, seen) = spawn_one_shot_server("200 OK", "body-bytes");
        let client = SlackClient::new(reqwest::Client::new(), "xoxp-test".to_owned());

        let got = client.get_bytes(&url).await.expect("fetch");
        assert_eq!(got, b"body-bytes");
        assert_eq!(
            seen.join().expect("server thread").authorization.as_deref(),
            Some("Bearer xoxp-test"),
            "a private file URL is a 403 without this header",
        );
    }

    #[tokio::test]
    async fn a_non_success_download_is_an_error_not_an_empty_body() {
        let (url, seen) = spawn_one_shot_server("403 Forbidden", "");
        let client = SlackClient::new(reqwest::Client::new(), "xoxp-test".to_owned());

        assert!(
            client.get_bytes(&url).await.is_err(),
            "a 403 must not be mistaken for a zero-byte file",
        );
        seen.join().expect("server thread");
    }

    #[tokio::test]
    async fn post_bytes_sends_the_body_unchanged_and_no_bearer() {
        let (url, seen) = spawn_one_shot_server("200 OK", "OK - 5");
        let client = SlackClient::new(reqwest::Client::new(), "xoxp-test".to_owned());

        client.post_bytes(&url, b"hello".to_vec()).await.expect("upload");
        let seen = seen.join().expect("server thread");
        assert_eq!(seen.body, b"hello");
        assert_eq!(
            seen.authorization, None,
            "the upload URL is pre-signed and must not carry the bearer",
        );
    }

    /// `apps.connections.open` carries the app token and answers the socket
    /// URL; a refusal maps to the API error the pump logs.
    #[tokio::test]
    async fn the_socket_open_call_sends_the_app_token_and_reads_the_url() {
        let (url, seen) =
            spawn_one_shot_server("200 OK", r#"{"ok":true,"url":"wss://example.test/socket"}"#);
        let root = url.trim_end_matches("/file").to_owned();
        let client = super::socket::SlackSocketClient::with_api_root(
            reqwest::Client::new(),
            "xapp-test".to_owned(),
            root,
        );
        let opened = client.open_connection().await.expect("the call lands");
        assert_eq!(opened, "wss://example.test/socket");
        assert_eq!(
            seen.join().expect("server thread").authorization.as_deref(),
            Some("Bearer xapp-test"),
            "the app-level token is the credential this call carries",
        );
    }

    #[tokio::test]
    async fn a_refused_socket_open_names_slacks_error() {
        let (url, seen) = spawn_one_shot_server("200 OK", r#"{"ok":false,"error":"invalid_auth"}"#);
        let root = url.trim_end_matches("/file").to_owned();
        let client = super::socket::SlackSocketClient::with_api_root(
            reqwest::Client::new(),
            "xapp-revoked".to_owned(),
            root,
        );
        let error = client.open_connection().await.expect_err("a refusal is an error");
        assert!(
            format!("{error}").contains("invalid_auth"),
            "the error carries Slack's own string: {error}",
        );
        seen.join().expect("server thread");
    }

    fn history_message(ts: &str, user: &str, text: &str) -> SlackHistoryMessage {
        SlackHistoryMessage {
            ts: ts.to_owned(),
            user: Some(user.to_owned()),
            text: text.to_owned(),
            thread_ts: None,
            reply_count: 0,
            bot_name: None,
            parent_user_id: None,
            latest_reply: None,
            edited: None,
            files: Vec::new(),
        }
    }

    /// One matched message as delivery sees it, with the fields a test
    /// cares about set.
    /// A parent as Slack sends one: `thread_ts` equal to its own `ts` and
    /// a non-zero reply count. A parent built as a plain message with a
    /// reply count is a shape Slack never sends, and one the sweep would
    /// never fetch replies for.
    fn parent_with_replies(ts: &str, replies: u32) -> SlackHistoryMessage {
        SlackHistoryMessage {
            thread_ts: Some(ts.to_owned()),
            reply_count: replies,
            ..history_message(ts, "U9", "trigger")
        }
    }

    /// A parent as Slack sends one once its thread has moved: the parent's
    /// shape plus `latest_reply`, which is what the window reads to know a
    /// thread moved without fetching it.
    fn parent_with_latest_reply(ts: &str, replies: u32, latest: &str) -> SlackHistoryMessage {
        SlackHistoryMessage {
            latest_reply: Some(latest.to_owned()),
            ..parent_with_replies(ts, replies)
        }
    }

    /// A reply as Slack sends one: `thread_ts` is the parent's, and it
    /// carries `parent_user_id`.
    fn reply(ts: &str, parent: &str, user: &str, text: &str) -> SlackHistoryMessage {
        SlackHistoryMessage {
            thread_ts: Some(parent.to_owned()),
            parent_user_id: Some("U9".to_owned()),
            ..history_message(ts, user, text)
        }
    }

    /// A sweep selects a parent by the shape Slack sends it in, which is
    /// what decides whose replies are fetched.
    #[test]
    fn a_parent_with_replies_is_selected_for_its_thread() {
        assert!(
            is_thread_parent(&parent_with_replies("1.0", 2)),
            "a real parent must be selected, or its replies are never fetched",
        );
        assert!(
            !is_thread_parent(&history_message("1.0", "U9", "plain")),
            "a message with no replies starts no thread",
        );
        assert!(
            !is_thread_parent(&reply("1.1", "1.0", "U8", "a reply")),
            "a reply is not a parent, however it is spelled",
        );
    }

    /// **A throttled listing is a spent call (#3233).** The directory's own
    /// 429 answers no page, but Slack counted the attempt; the pass's record
    /// carries it as a `users.conversations` call, the rule the history
    /// window read already follows.
    #[tokio::test]
    async fn a_throttled_listing_is_charged_as_a_conversation_call() {
        let mut host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);
        host.set_user_id(Some("U-me".to_owned()));
        host.fail_with_rate_limit(Duration::from_secs(10));

        let (_, log) = captured(async {
            sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS).await
        })
        .await;

        assert!(log.contains("event_name=\"slack_sweep_budget\""), "the budget record: {log}");
        assert!(
            log.contains("users_conversations=1"),
            "the throttled listing attempt is charged: {log}",
        );
    }

    /// **First sight baselines at the earlier edge of the previous pass's
    /// uncertainty, not at "now minus the interval".** The stored instant is
    /// what separates a message that predates the last pass (no backlog
    /// worth replaying) from one that arrived since (news). Deriving it from
    /// the poll interval lands inside a downtime, and a DM created during
    /// the outage then has its opening skipped - the exact case the durable
    /// mark prevents. The edge moves back by the listing TTL and the clock
    /// interval because the pass's own listing may have been filled that
    /// long before it started (#3232).
    #[tokio::test]
    async fn a_first_sight_dm_baselines_at_the_previous_passes_earlier_edge() {
        let host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);
        // The last pass ran an hour ago; both messages predate even the
        // earlier edge of its uncertainty.
        let last_pass = slack_ts_ago(3_600);
        host.set_sweep_instant("acme", "dms", &last_pass).expect("seed the instant");
        // Ten-digit timestamps, because a ts is compared as a string.
        let newest = slack_ts_ago(7_200);
        let older = slack_ts_ago(10_800);
        host.seed_history_pages(
            "D1",
            vec![
                vec![history_message(&newest, "U9", "two hours ago")],
                vec![history_message(&older, "U9", "three hours ago")],
            ],
        );

        let outcome = sweep(&host, &host, "acme").await.expect("sweep");

        assert_eq!(
            outcome.delivered, 0,
            "a first sight whose window predates the last pass is not news"
        );
        let mark = host.watermark("acme", "D1").expect("watermark").expect("a seed");
        assert_ne!(
            mark.as_str(),
            newest.as_str(),
            "the seed is not the newest message: a new DM's opening is news",
        );
        // The edge moves back by the listing TTL, the clock interval and the
        // worst-case slice cycle (one pass for a one-DM listing).
        let poll = forge_primitives::slack::DEFAULT_DM_POLL_SECONDS;
        let edge = ts_before(&last_pass, CONVERSATION_TTL + Duration::from_secs(poll * 2));
        assert_eq!(
            mark,
            just_below(&edge),
            "the seed is the stored pass instant's earlier edge, not now minus the interval",
        );
    }

    /// **A first sight with no stored pass instant falls back to the poll
    /// interval, then to that instant's earlier edge.** The seed is the
    /// previous pass derived from the clock, moved back by the listing TTL
    /// and the interval, so everything older than the window is backlog and
    /// is not replayed; baselining at the newest message instead would mark
    /// it read.
    #[tokio::test]
    async fn a_first_sight_without_an_instant_bounds_at_the_poll_interval() {
        let host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);
        let old = slack_ts_ago(forge_primitives::slack::DEFAULT_POLL_SECONDS + 700);
        let older = slack_ts_ago(forge_primitives::slack::DEFAULT_POLL_SECONDS + 800);
        host.seed_history(
            "D1",
            vec![
                history_message(&old, "U9", "long ago"),
                history_message(&older, "U9", "longer ago"),
            ],
        );

        sweep(&host, &host, "acme").await.expect("the sweep");

        assert_eq!(host.delivered().len(), 0, "both predate the fallback window");
        let mark = host.watermark("acme", "D1").expect("watermark").expect("a seed");
        // The seed is now minus the fallback pass (one interval), the
        // listing TTL, the interval's uncertainty and the one-pass slice
        // cycle, tightly: "now" would sit above the upper bound and the
        // newest message below the lower one.
        let poll = forge_primitives::slack::DEFAULT_DM_POLL_SECONDS;
        let back = poll + CONVERSATION_TTL.as_secs() + poll + poll;
        let lower = slack_ts_ago(back + 2);
        let upper = slack_ts_ago(back.saturating_sub(1));
        assert!(
            mark > lower && mark < upper,
            "the seed is the fallback interval's earlier edge, not the newest message or now: \
             {mark}",
        );
    }

    /// **A DM created while forge was down keeps its opening.** The durable
    /// instant is before the conversation's creation, so the seed is
    /// `created_at` and everything the DM opened with is news - the case
    /// "now minus the interval" skipped after any outage longer than the
    /// interval.
    #[tokio::test]
    async fn a_first_sight_dm_created_during_downtime_delivers_its_opening() {
        let host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);
        // The last pass ran two hours ago; the messages arrived after it.
        host.set_sweep_instant("acme", "dms", &slack_ts_ago(7_200)).expect("seed the instant");
        let opening = slack_ts_ago(3_600);
        let second = slack_ts_ago(3_000);
        host.seed_history(
            "D1",
            vec![
                history_message(&second, "U9", "opening two"),
                history_message(&opening, "U9", "opening one"),
            ],
        );

        sweep(&host, &host, "acme").await.expect("sweep");

        let texts: Vec<String> = host.delivered().into_iter().map(|message| message.text).collect();
        assert_eq!(
            texts,
            vec!["opening two".to_owned(), "opening one".to_owned()],
            "the opening messages arrived during the outage and are news: {texts:?}",
        );
    }

    /// **A DM first sighted behind a stale listing keeps its opening
    /// (#3232).** The shared directory is a 60 s cache, so a DM created
    /// after the listing the previous pass used was filled - but before
    /// that pass started - is not named by it; the previous pass never
    /// saw the conversation, and this pass first-sights it with an
    /// opening older than the previous pass start. Seeding just below
    /// that instant marks the opening read. The seed is the earlier edge
    /// of the uncertainty: the previous pass start minus the listing TTL,
    /// the clock interval and the worst-case slice cycle.
    #[tokio::test]
    async fn a_first_sight_dm_behind_a_stale_listing_keeps_its_opening() {
        let host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);
        let poll = forge_primitives::slack::DEFAULT_DM_POLL_SECONDS;
        // The previous pass started ten seconds ago; its listing may have
        // been filled up to CONVERSATION_TTL before that.
        host.set_sweep_instant("acme", "dms", &slack_ts_ago(10)).expect("seed the instant");
        // The DM opened 40 s ago: before that pass started, and after the
        // earliest fill it could have used (pass start minus the TTL), so
        // that pass's listing may not have carried it. It is behind the old
        // seed (just below the pass start) and inside the earlier edge.
        let opening = slack_ts_ago(40);
        assert!(
            40 > 10 && 40 < 10 + CONVERSATION_TTL.as_secs(),
            "the fixture must sit between the pass start and the earliest possible fill",
        );
        assert!(poll > 0, "the clock interval keeps its reach measurable");
        host.seed_history("D1", vec![history_message(&opening, "U9", "opening")]);

        sweep(&host, &host, "acme").await.expect("sweep");

        let texts: Vec<String> = host.delivered().into_iter().map(|message| message.text).collect();
        assert_eq!(
            texts,
            vec!["opening".to_owned()],
            "a stale listing cannot hide the DM's opening: {texts:?}",
        );
    }

    /// **A first-sight DM reached a full slice cycle later keeps its
    /// opening.** The DM scope reads its conversations in a slice, so a DM
    /// the listing names can wait a whole cycle of passes for its turn; its
    /// opening is then older than the previous pass start. The seed's reach
    /// is the previous pass start minus the listing TTL, the clock interval
    /// and the worst-case slice cycle, not just the listing's staleness.
    #[tokio::test]
    async fn a_first_sight_dm_reached_a_full_cycle_later_keeps_its_opening() {
        let host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);
        // Thirteen DMs against the twelve-conversation DM slice: the seed's
        // cycle term is ceil(13/12) = 2 pass intervals, 300 s at the DM
        // clock.
        for n in 2..=13 {
            let id = format!("D{n:02}");
            host.set_watermark("acme", &id, "050.0");
            host.seed_history(&id, vec![history_message(&slack_ts_ago(30), "U9", "recent")]);
        }
        // D01 is first-sighted now, its opening 550 s old: behind the old
        // reach (pass start minus the TTL and one interval) and inside the
        // slice-cycle edge.
        let opening = slack_ts_ago(550);
        host.seed_history("D01", vec![history_message(&opening, "U9", "the opening")]);
        host.set_sweep_instant("acme", "dms", &slack_ts_ago(150)).expect("seed the instant");

        sweep_scope(&host, &host, "acme", SweepScope::DirectMessages, DEFAULT_DM_POLL_SECONDS)
            .await
            .expect("the DM pass");

        let texts: Vec<String> = host.delivered().into_iter().map(|message| message.text).collect();
        assert!(
            texts.iter().any(|text| text == "the opening"),
            "the opening survives the slice cycle: {texts:?}",
        );
    }

    /// **A first-seen DM delivers its opening messages.** Baselining at the
    /// newest message marked a brand-new DM's opening read - the messages
    /// that made it exist - and they were lost. The seed is the class's own
    /// reach, so what arrived since it is delivered.
    #[tokio::test]
    async fn a_first_seen_dm_delivers_its_opening_messages() {
        let host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);
        // Two messages from the last seconds, the shape a DM opened while
        // forge runs has; the class subscription predates the pass, so the
        // previous pass start bounds the seed and both are news.
        let now = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("the clock is past the epoch");
        let ts =
            |ago: u64| format!("{}.{:06}", now.as_secs().saturating_sub(ago), now.subsec_micros());
        host.seed_history(
            "D1",
            vec![
                history_message(&ts(1), "U9", "opening two"),
                history_message(&ts(2), "U9", "opening one"),
            ],
        );

        let outcome = sweep(&host, &host, "acme").await.expect("sweep");

        let texts: Vec<String> = host.delivered().into_iter().map(|message| message.text).collect();
        assert_eq!(
            texts,
            vec!["opening two".to_owned(), "opening one".to_owned()],
            "both opening messages arrive, not just the newest: {texts:?}",
        );
        assert_eq!(outcome.delivered, 1, "one block for the one DM subscriber");
    }

    /// **A class subscription newer than the last pass is the reach.** The
    /// seed takes the LATER of the stored pass instant and the class
    /// subscription's `created_at`, so a subscription created after the last
    /// pass does not replay a DM that predates it.
    #[tokio::test]
    async fn a_first_sight_dm_takes_a_newer_class_subscription_as_its_reach() {
        let created_at = SystemTime::now() - Duration::from_secs(1_800);
        let mut sub = sub_dm("acme");
        sub.created_at = created_at;
        let host = FakeHost::with_subscriptions(vec![sub]);
        host.set_sweep_instant("acme", "dms", &slack_ts_ago(7_200)).expect("seed the instant");
        let hour_ago = slack_ts_ago(3_600);
        let ten_minutes_ago = slack_ts_ago(600);
        host.seed_history(
            "D1",
            vec![
                history_message(&ten_minutes_ago, "U9", "after the subscription"),
                history_message(&hour_ago, "U9", "before the subscription"),
            ],
        );

        sweep(&host, &host, "acme").await.expect("sweep");

        let texts: Vec<String> = host.delivered().into_iter().map(|message| message.text).collect();
        assert_eq!(
            texts,
            vec!["after the subscription".to_owned()],
            "only what arrived after the subscription was created is news: {texts:?}",
        );
    }

    /// **A NAMED DM keeps the newest-message baseline.** The class reach is
    /// for conversations no subscription names; a DM someone explicitly
    /// watches has a backlog that is not news, and seeding it at the reach
    /// would replay it.
    #[tokio::test]
    async fn a_named_dm_baselines_at_its_newest_message_not_the_class_reach() {
        let host = FakeHost::with_subscriptions(vec![
            sub_dm("acme"),
            sub_channel("acme", "D1", SlackWatchMode::All),
        ]);
        let hour_ago = slack_ts_ago(3_600);
        host.seed_history("D1", vec![history_message(&hour_ago, "U9", "past")]);

        let outcome = sweep(&host, &host, "acme").await.expect("sweep");

        assert_eq!(outcome.delivered, 0, "a named conversation's backlog is not news");
        assert_eq!(
            host.watermark("acme", "D1").expect("watermark"),
            Some(hour_ago.clone()),
            "the named path seeds at the newest message",
        );
    }

    /// **The DM scope resumes at the conversation a throttle stopped it
    /// on.** The listing is served in a stable order, so a pass that always
    /// restarted at the head would starve the tail.
    #[tokio::test]
    async fn a_throttled_dm_pass_resumes_at_the_conversation_it_stopped_on() {
        let host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);
        for channel in ["D1", "D2", "D3"] {
            host.set_watermark("acme", channel, "050.0");
            host.seed_history(
                channel,
                vec![history_message("200.0", "U9", "news"), history_message("050.0", "U9", "old")],
            );
        }
        // D2's first read is throttled; D3 is behind it.
        host.rate_limit_history_calls("D2", 1);

        let first =
            sweep_scope(&host, &host, "acme", SweepScope::DirectMessages, DEFAULT_DM_POLL_SECONDS)
                .await
                .expect("a 429 is not an error");
        assert_eq!(first.rate_limited, Some(Duration::from_secs(1)));
        assert_eq!(
            host.conversation_mark("dms").as_deref(),
            Some("D2"),
            "the mark names the DM the pass stopped on",
        );

        let start = host.history_order().len();
        sweep_scope(&host, &host, "acme", SweepScope::DirectMessages, DEFAULT_DM_POLL_SECONDS)
            .await
            .expect("the resumed pass");
        assert_eq!(
            &host.history_order()[start..][..2],
            ["D2", "D3"],
            "the resumed pass starts at the DM it stopped on and reaches the tail",
        );
    }

    /// The DM class runs on its own clock rather than the conversation
    /// tick's: with a 1-second conversation tick and a 100-second DM one, a
    /// DM is read exactly once and then not again while the fast clock keeps
    /// ticking. Deleting the clock leaves this red.
    #[tokio::test]
    async fn the_dm_class_is_read_on_its_own_clock() {
        let host = Arc::new(FakeHost::with_subscriptions(vec![sub_dm("acme")]));
        FakeHost::set_api_self(&host);
        host.set_watermark("acme", "D1", "050.0");
        host.seed_history(
            "D1",
            // Newest first, and the page reaches back past the cursor: the
            // shape a DM has, where one read covers what is new.
            vec![history_message("200.0", "U9", "a dm"), history_message("050.0", "U9", "old")],
        );

        let (tx, rx) = oneshot::channel();
        let pump = tokio::spawn(run_workspace_pump(host.clone(), "acme".to_owned(), 1, 100, 0, rx));
        for _ in 0..60 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            if !host.delivered().is_empty() {
                break;
            }
        }
        assert_eq!(
            host.delivered().first().map(|message| message.ts.as_str()),
            Some("200.0"),
            "the first DM pass runs without waiting for its interval",
        );
        let after_first = host.history_calls();
        assert_eq!(after_first, 1, "one pass, one read");

        // Several conversation ticks go by, and the window is longer than one
        // of them; none of them reads the DM.
        tokio::time::sleep(Duration::from_millis(2_500)).await;
        assert_eq!(host.history_calls(), after_first, "the DM pass does not ride the fast clock");

        tx.send(()).expect("signal shutdown");
        let _ = pump.await;
    }

    /// The seeding arithmetic at its boundary. A cursor is compared as a
    /// string, and `1790186555.000000` sorts AFTER `1790186555.0` - the same
    /// instant written shorter - so a zero fraction has to borrow a second
    /// rather than decrement to something that does not compare below it.
    #[test]
    fn just_below_borrows_a_second_at_a_zero_fraction() {
        assert!(
            "1790186555.000000" > "1790186555.0",
            "the trap this exists for: the padded form sorts after the short one",
        );
        for ts in ["1790186555.000000", "1790186555.0", "1790186555.957249"] {
            let below = just_below(ts);
            assert!(below.as_str() < ts, "`{below}` must sort below `{ts}`");
        }
        assert_eq!(just_below("1790186555.000000"), "1790186554.999999");
        assert_eq!(just_below("1790186555.957249"), "1790186555.957248");
    }

    /// The earlier edge of a window anchored on a stored instant: the
    /// fraction carries, and a subtraction past the epoch saturates there
    /// rather than wrapping to a ts above the window.
    #[test]
    fn ts_before_moves_a_stored_instant_back() {
        assert_eq!(ts_before("1790186555.957249", Duration::from_secs(210)), "1790186345.957249");
        assert_eq!(ts_before("100.0", Duration::from_secs(60)), "40.000000");
        assert_eq!(ts_before("100.0", Duration::from_secs(10_000)), "0.000000");
    }

    /// Two clocks, because two things are watched: the handful of
    /// conversations a subscription names, and every DM in the workspace. A
    /// pass reads only what its own clock is for, or the DM class would cost
    /// its per-inbox reads on the conversation tick anyway.
    #[tokio::test]
    async fn each_clock_reads_only_its_own_conversations() {
        let host = FakeHost::with_subscriptions(vec![
            sub_dm("acme"),
            sub_channel("acme", "C1", SlackWatchMode::All),
        ]);
        host.set_watermark("acme", "D1", "050.0");
        host.seed_history("D1", vec![history_message("200.0", "U9", "a dm")]);
        host.set_watermark("acme", "C1", "050.0");
        host.seed_history("C1", vec![history_message("200.0", "U9", "a channel")]);

        let outcome =
            sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
                .await
                .expect("the conversation pass");
        assert_eq!(outcome.delivered, 1, "the named channel only");
        assert_eq!(host.delivered()[0].conversation, "C1", "and the DM is not on this clock");

        let outcome =
            sweep_scope(&host, &host, "acme", SweepScope::DirectMessages, DEFAULT_DM_POLL_SECONDS)
                .await
                .expect("the DM pass");
        assert_eq!(outcome.delivered, 1, "the DM only");
        assert_eq!(host.delivered()[1].conversation, "D1", "and the channel is not on that one");
    }

    /// A DM a subscription also names rides the faster clock: reading it on
    /// both would spend a call per DM per conversation tick, which is the
    /// cost the separate clock exists to avoid.
    #[tokio::test]
    async fn a_named_dm_is_read_on_the_conversation_clock_only() {
        let host = FakeHost::with_subscriptions(vec![
            sub_dm("acme"),
            sub_channel("acme", "D1", SlackWatchMode::All),
        ]);
        host.set_watermark("acme", "D1", "050.0");
        host.seed_history("D1", vec![history_message("200.0", "U9", "a dm")]);

        let dms =
            sweep_scope(&host, &host, "acme", SweepScope::DirectMessages, DEFAULT_DM_POLL_SECONDS)
                .await
                .expect("the DM pass");
        assert_eq!(dms.delivered, 0, "the named DM is not the DM clock's to read");
        assert!(host.delivered().is_empty(), "so it was not read at all: {:?}", host.delivered());

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the conversation pass");
        assert!(
            host.delivered().iter().any(|message| message.conversation == "D1"),
            "it is the conversation clock's: {:?}",
            host.delivered(),
        );
    }

    /// A quiet conversation is the common case: the sweep runs every few
    /// seconds and most of what it looks at has nothing new. It must
    /// deliver nothing at all, never an empty block.
    #[tokio::test]
    async fn a_sweep_with_nothing_new_delivers_nothing() {
        let host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);
        host.set_watermark("acme", "D1", "100.0");
        host.seed_history("D1", vec![history_message("100.0", "U9", "already delivered")]);

        let outcome = sweep(&host, &host, "acme").await.expect("sweep");
        assert_eq!(outcome.delivered, 0, "a quiet tick must not deliver an empty bundle");
        assert!(host.batches().is_empty(), "and must not call the seam at all");
    }

    /// forge posts as the user, so the author cannot decide this: a
    /// message the user typed in a watched conversation is delivered, and only
    /// the ts forge recorded when it posted is refused.
    #[tokio::test]
    async fn a_sweep_delivers_what_the_user_typed_and_refuses_what_forge_posted() {
        let host =
            FakeHost::with_subscriptions(vec![sub_channel("acme", "C1", SlackWatchMode::All)]);
        host.set_watermark("acme", "C1", "100.0");
        host.seed_history(
            "C1",
            vec![
                history_message("200.2", "U1", "the agent's own post"),
                history_message("200.1", "U1", "what the user typed"),
            ],
        );
        host.record_own_post("acme", "C1", "200.2", Some(thread_owner("forge", None)));

        sweep(&host, &host, "acme").await.expect("sweep");

        let texts: Vec<_> = host.delivered().into_iter().map(|m| m.text).collect();
        assert_eq!(
            texts,
            vec!["what the user typed".to_owned()],
            "the ledger refuses the agent's post by ts; the user's own words arrive",
        );
    }

    /// A message can reach history before the post call returns and its ts
    /// is ledgered. A conversation with a post in flight is skipped for the
    /// tick, and its cursor does not move, so the next tick reads the
    /// window whole.
    #[tokio::test]
    async fn a_conversation_with_a_post_in_flight_is_skipped_without_moving_its_cursor() {
        let host =
            FakeHost::with_subscriptions(vec![sub_channel("acme", "C1", SlackWatchMode::All)]);
        host.set_watermark("acme", "C1", "100.0");
        host.seed_history("C1", vec![history_message("200.0", "U1", "what the user typed")]);
        host.set_post_in_flight("acme", "C1", true);

        let outcome = sweep(&host, &host, "acme").await.expect("sweep");

        assert_eq!(outcome.delivered, 0, "the tick is skipped while a post is in flight");
        assert!(host.delivered().is_empty(), "nothing is read from that conversation");
        assert_eq!(
            host.watermark("acme", "C1").expect("watermark"),
            Some("100.0".to_owned()),
            "and the cursor holds, so the next tick reads the window whole",
        );

        host.set_post_in_flight("acme", "C1", false);
        let outcome = sweep(&host, &host, "acme").await.expect("the next tick");
        assert_eq!(
            outcome.delivered, 1,
            "the held message is delivered once the post has finished"
        );
        assert_eq!(
            host.delivered().first().map(|message| message.ts.as_str()),
            Some("200.0"),
            "and it is the message the skip held, not a lost window",
        );
    }

    /// A post whose listing failed is marked under the address it was sent
    /// with; the sweep asks under the conversation's name and DM partner
    /// too, so that mark still skips it.
    #[tokio::test]
    async fn an_alias_addressed_mark_still_skips_the_conversation() {
        let host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);
        host.set_watermark("acme", "D1", "050.0");
        host.seed_history("D1", vec![history_message("200.0", "U9", "a dm")]);
        host.set_post_in_flight("acme", "U9", true);

        let outcome = sweep(&host, &host, "acme").await.expect("sweep");

        assert_eq!(
            outcome.delivered, 0,
            "the DM's partner address marks the conversation in flight"
        );
        assert!(host.delivered().is_empty(), "nothing is read from that DM");
    }

    /// The mention path is the same commit-to-ledger window, and the
    /// cursor has to hold for it: hits arrive newest-first, so a newer hit
    /// delivered in the same sweep would move the cursor above the skipped
    /// one and lose it for good. Two hits, the newer in another
    /// conversation, is the shape that catches that.
    #[tokio::test]
    async fn a_mention_in_a_conversation_with_a_post_in_flight_holds_the_cursor() {
        let host = FakeHost::with_subscriptions(vec![sub_mentions("acme")]);
        host.seed_search(vec![
            search_match("300.2", "C1", "newer <@U1>"),
            search_match("200.1", "C2", "skipped <@U1>"),
        ]);
        host.set_post_in_flight("acme", "C2", true);

        let first = sweep_mentions(&host, &host, "acme").await.expect("first sweep");

        assert_eq!(first.delivered, 1, "the newer hit in another conversation is delivered");
        assert_eq!(
            host.watermark("acme", MENTION_CURSOR).expect("watermark"),
            None,
            "and the cursor holds below the skipped hit rather than passing it",
        );

        host.set_post_in_flight("acme", "C2", false);
        sweep_mentions(&host, &host, "acme").await.expect("second sweep");

        let delivered = host.delivered();
        let conversations: Vec<&str> =
            delivered.iter().map(|message| message.conversation.as_str()).collect();
        assert!(
            conversations.contains(&"C2"),
            "the skipped mention is delivered once the post finished: {conversations:?}",
        );
    }

    /// Two conversations with news are two blocks, each carrying its own
    /// conversation's members. One block holding both would attribute one
    /// conversation's messages to the other.
    #[tokio::test]
    async fn two_active_conversations_deliver_two_bundles() {
        let host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);
        host.set_watermark("acme", "D1", "100.0");
        host.set_watermark("acme", "D2", "100.0");
        host.seed_history(
            "D1",
            // The wire's order: newest first.
            vec![
                history_message("300.1", "U9", "d1 newest"),
                history_message("200.1", "U9", "d1 older"),
            ],
        );
        host.seed_history("D2", vec![history_message("200.2", "U8", "d2 only")]);

        let outcome = sweep(&host, &host, "acme").await.expect("sweep");
        assert_eq!(outcome.delivered, 2, "one delivery per conversation, never one merged one");
        let batches = host.batches();
        assert_eq!(batches.len(), 2, "two blocks, never one per message");
        assert_ne!(batches[0][0].conversation, batches[1][0].conversation);
        assert_eq!(
            batches.iter().map(Vec::len).sum::<usize>(),
            3,
            "every message rides its own conversation's block",
        );
    }

    fn sub_dm(workspace: &str) -> SlackSubscription {
        let mut sub = sub_for(SlackSubscriptionTarget::DirectMessages);
        sub.workspace = workspace.to_owned();
        sub
    }

    fn sub_mentions(workspace: &str) -> SlackSubscription {
        let mut sub = sub_for(SlackSubscriptionTarget::Mentions);
        sub.workspace = workspace.to_owned();
        sub
    }

    fn sub_conversation_owned_by(
        workspace: &str,
        project: &str,
        team_role: Option<&str>,
        id: &str,
    ) -> SlackSubscription {
        let mut sub = sub_for(SlackSubscriptionTarget::Conversation {
            id: id.to_owned(),
            name: None,
            mode: SlackWatchMode::All,
        });
        sub.workspace = workspace.to_owned();
        sub.project = project.to_owned();
        sub.team_role = team_role.map(str::to_owned);
        sub
    }

    fn thread_owner(project: &str, team_role: Option<&str>) -> SlackThreadOwner {
        SlackThreadOwner { project: project.to_owned(), team_role: team_role.map(str::to_owned) }
    }

    fn search_match(ts: &str, conversation: &str, text: &str) -> SlackSearchMatch {
        SlackSearchMatch {
            ts: ts.to_owned(),
            text: text.to_owned(),
            conversation_id: conversation.to_owned(),
            conversation_name: None,
            username: Some("U9".to_owned()),
            user: Some("U9".to_owned()),
            thread_ts: None,
            files: Vec::new(),
        }
    }

    /// The whole reason this target is affordable: one search covers the
    /// workspace, where a per-conversation mention poll would blow the
    /// budget.
    #[tokio::test]
    async fn a_mention_sweep_makes_exactly_one_search_call_for_the_workspace() {
        let host = FakeHost::with_subscriptions(vec![sub_mentions("acme")]);
        host.seed_search(vec![search_match("200.1", "C1", "ping <@U1>")]);

        sweep_mentions(&host, &host, "acme").await.expect("sweep");
        assert_eq!(host.count_for("search.messages"), 1);
    }

    /// A hit past the overlap stays out: the cursor test is the overlap
    /// floor, not the cursor itself, and five minutes behind is outside it.
    #[tokio::test]
    async fn only_mention_matches_newer_than_the_overlap_are_delivered() {
        let host = FakeHost::with_subscriptions(vec![sub_mentions("acme")]);
        host.set_watermark("acme", MENTION_CURSOR, "1700001000.0");
        host.seed_search(vec![
            search_match("1700001100.1", "C1", "newer <@U1>"),
            search_match("1700000500.1", "C1", "older <@U1>"),
        ]);

        let outcome = sweep_mentions(&host, &host, "acme").await.expect("sweep");
        assert_eq!(outcome.delivered, 1);
        assert_eq!(host.delivered()[0].text, "newer <@U1>");
    }

    #[tokio::test]
    async fn the_mention_cursor_advances_to_the_newest_ts() {
        let host = FakeHost::with_subscriptions(vec![sub_mentions("acme")]);
        host.seed_search(vec![
            search_match("200.1", "C1", "a <@U1>"),
            search_match("300.2", "C2", "b <@U1>"),
        ]);

        sweep_mentions(&host, &host, "acme").await.expect("sweep");
        assert_eq!(
            host.watermark("acme", MENTION_CURSOR).expect("watermark"),
            Some("300.2".to_owned())
        );
    }

    /// **The overlap's edge is strict.** A hit exactly at the floor (the
    /// cursor minus 300 s) is outside it, and one microsecond newer is
    /// inside: the floor is the oldest instant the overlap offers.
    #[tokio::test]
    async fn the_mention_overlap_floor_is_strict() {
        let host = FakeHost::with_subscriptions(vec![sub_mentions("acme")]);
        host.set_watermark("acme", MENTION_CURSOR, "1700001000.000000");
        host.seed_search(vec![
            search_match("1700000700.000000", "C1", "at the floor <@U1>"),
            search_match("1700000700.000001", "C1", "one microsecond inside <@U1>"),
        ]);

        sweep_mentions(&host, &host, "acme").await.expect("the sweep");

        let delivered: Vec<String> =
            host.delivered().into_iter().map(|message| message.ts).collect();
        assert_eq!(
            delivered,
            vec!["1700000700.000001".to_owned()],
            "the floor itself is outside the overlap",
        );
    }

    /// **A mention Slack indexes late still arrives.** The search index lags,
    /// so a hit older than the cursor can be indexed after the cursor already
    /// moved past it; the overlap re-reads behind the cursor and the delivery
    /// memory absorbs the repeat. A hit past the overlap stays out, and the
    /// cursor never moves back over the hits the overlap re-offers.
    #[tokio::test]
    async fn a_mention_indexed_inside_the_overlap_still_arrives() {
        let host = FakeHost::with_subscriptions(vec![sub_mentions("acme")]);
        host.set_watermark("acme", MENTION_CURSOR, "1700001000.000000");
        host.seed_search(vec![
            search_match("1700000600.000000", "C1", "too old <@U1>"),
            search_match("1700000850.000000", "C2", "late <@U1>"),
        ]);

        let outcome = sweep_mentions(&host, &host, "acme").await.expect("sweep");

        assert_eq!(outcome.delivered, 1, "the late hit arrives, the older one stays out");
        assert_eq!(host.delivered()[0].ts, "1700000850.000000");
        assert_eq!(
            host.watermark("acme", MENTION_CURSOR).expect("watermark"),
            Some("1700001000.000000".to_owned()),
            "the overlap never moves the read position back",
        );
    }

    /// **A delivered mention is not re-offered while the overlap still
    /// shows it, and a restart does not forget it.** The floor derives from
    /// the cursor, not wall time, so the newest hit sits inside the window
    /// until a later mention moves the cursor five minutes past it; the
    /// in-memory delivery memory lapses after two hours and starts empty
    /// after a restart, and either re-dispatched a prompt turn.
    #[tokio::test]
    async fn a_delivered_mention_is_not_re_offered_by_the_overlap_or_a_restart() {
        let host = FakeHost::with_subscriptions(vec![sub_mentions("acme")]);
        host.seed_search(vec![search_match("1700000000.000000", "C1", "ping <@U1>")]);

        sweep_mentions(&host, &host, "acme").await.expect("the first pass");
        assert_eq!(host.delivered().len(), 1, "the hit is handed over once");

        // The cursor now sits at the hit, and the floor is five minutes
        // below it, so the same hit is still inside the overlap.
        sweep_mentions(&host, &host, "acme").await.expect("a second pass");
        assert_eq!(host.delivered().len(), 1, "the overlap does not hand the same hit over again");

        // A restart empties the in-memory delivery memory; the durable seen
        // set must still hold the hit.
        host.restart();
        sweep_mentions(&host, &host, "acme").await.expect("a pass after a restart");
        assert_eq!(host.delivered().len(), 1, "and a restart does not re-dispatch it");
    }

    /// **One budget record per pass, and its counts are the calls.** A
    /// record that zeroed every count would still read as a healthy pass.
    #[tokio::test]
    async fn a_sweep_records_one_budget_line_whose_counts_are_the_calls() {
        let host = FakeHost::with_subscriptions(vec![
            sub_channel("acme", "C1", SlackWatchMode::All),
            sub_mentions("acme"),
        ]);
        host.set_watermark("acme", "C1", "050.0");
        let parent = parent_with_replies("200.0", 2);
        host.seed_history("C1", vec![parent.clone()]);
        host.seed_replies("C1", "200.0", vec![parent, reply("250.0", "200.0", "U8", "the answer")]);
        host.seed_search(vec![search_match("1700000000.000100", "C1", "ping <@U1>")]);

        let list_before = host.list_calls();
        let history_before = host.history_calls();
        let replies_before = host.replies_calls();
        let user_info_before = host.user_info_calls();
        let (outcome, log) = captured(sweep_scope(
            &host,
            &host,
            "acme",
            SweepScope::Conversations,
            DEFAULT_POLL_SECONDS,
        ))
        .await;
        outcome.expect("the pass");

        assert_eq!(log.matches("slack_sweep_budget").count(), 1, "one record per pass: {log}");
        assert!(log.contains("scope=\"conversations\""), "the record names its scope: {log}");
        for (name, count) in [
            ("users_conversations", host.list_calls() - list_before),
            ("conversations_history", host.history_calls() - history_before),
            ("conversations_replies", host.replies_calls() - replies_before),
            ("users_info", host.user_info_calls() - user_info_before),
        ] {
            assert!(
                log.contains(&format!("{name}={count}")),
                "the record's {name} is the calls the pass made: {log}",
            );
        }
        assert!(log.contains("thread_slice_budget="), "the record names its slice: {log}");

        let search_before = host.count_for("search.messages");
        let (outcome, log) = captured(sweep_mentions(&host, &host, "acme")).await;
        outcome.expect("the mention pass");

        assert_eq!(
            log.matches("slack_sweep_budget").count(),
            1,
            "one record per mention pass: {log}",
        );
        assert!(log.contains("scope=\"mentions\""), "the record names its scope: {log}");
        assert!(
            log.contains(&format!(
                "search_messages={}",
                host.count_for("search.messages") - search_before
            )),
            "the record's search_messages is the calls the pass made: {log}",
        );
    }

    /// **A probe that fails on its first call still reports what it spent.**
    /// The record was written on the success and search-429 arms only, so an
    /// `auth.test` 429 - the episode the meter exists to explain - left no
    /// line at all, and failed calls were counted nowhere.
    #[tokio::test]
    async fn a_probe_throttled_on_auth_test_still_reports_its_attempt() {
        let host = FakeHost::with_subscriptions(vec![sub_mentions("acme")]);
        host.rate_limit_auth_test(Duration::from_secs(3));

        let (outcome, log) = captured(probe_threads(&host, &host, "acme")).await;

        assert_eq!(
            outcome.expect("a 429 is not an error").rate_limited,
            Some(Duration::from_secs(3)),
        );
        assert_eq!(
            log.matches("slack_sweep_budget").count(),
            1,
            "the failed pass still writes one record: {log}",
        );
        assert!(log.contains("scope=\"threads-probe\""), "the record names the probe: {log}");
        assert!(log.contains("auth_test=1"), "the attempt is counted even though it failed: {log}");
    }

    /// **The production wiring hands each task its own clock.** A pump that
    /// passed the conversation interval to the mention task - or spawned the
    /// probe on anything but its constant - spends the Tier 2 search
    /// allowance at the conversation rate. This pins the composition
    /// [`run_workspace_pump`] spawns with.
    #[test]
    fn the_pump_clocks_are_the_shipped_constants() {
        let clocks = pump_clocks(Duration::from_secs(30), Duration::from_secs(150));

        assert_eq!(
            clocks.poll,
            Duration::from_secs(30),
            "the conversation clock is the configured one"
        );
        assert_eq!(clocks.dm, Duration::from_secs(150), "and so is the DM clock");
        // Literals, not the constants compared to themselves: the pin is the
        // value, and the mention clock differing from the conversation one is
        // what says poll_seconds was not passed.
        assert_eq!(
            clocks.mention,
            Duration::from_secs(15),
            "the mention task runs on its own 15 s constant, not poll_seconds",
        );
        assert_eq!(clocks.probe, Duration::from_secs(60), "and the probe on its 60 s constant");
    }

    /// **The shipped Slack clocks, pinned as literals.** Asserting a
    /// constant against itself proves nothing; the floors are the values not
    /// to ship without, since a conversation floor of 1 allows 60+60
    /// history and reply calls a minute.
    #[test]
    fn the_shipped_slack_clocks_are_their_literal_values() {
        assert_eq!(DEFAULT_POLL_SECONDS, 5);
        assert_eq!(MIN_POLL_SECONDS, 5, "a 1 s floor allows 60+60 calls a minute");
        assert_eq!(DEFAULT_DM_POLL_SECONDS, 150);
        assert_eq!(MIN_DM_POLL_SECONDS, 10);
        assert_eq!(MENTION_POLL_SECONDS, 15);
        assert_eq!(THREAD_PROBE_SECONDS, 60);
        assert_eq!(CONVERSATION_TTL, Duration::from_secs(60));
    }

    /// **The pump runs the mention and probe tasks on their own fixed
    /// clocks.** With a 1 s conversation clock, 2.5 s holds two or three
    /// conversation passes; a mention task handed `poll_seconds` would
    /// search two or three times, and a probe spawned on it likewise - each
    /// exactly once is the wiring holding.
    #[tokio::test]
    async fn the_pump_runs_the_mention_and_probe_clock_once() {
        let host = Arc::new(FakeHost::with_subscriptions(vec![sub_mentions("acme")]));
        FakeHost::set_api_self(&host);
        host.seed_search(vec![search_match("1700000000.000100", "C1", "ping <@U1>")]);

        let (tx, rx) = oneshot::channel();
        let pump = tokio::spawn(run_workspace_pump(host.clone(), "acme".to_owned(), 1, 60, 0, rx));
        tokio::time::sleep(Duration::from_millis(2_500)).await;
        let mentioned =
            host.search_queries().iter().filter(|query| query.contains("<@U1>")).count();
        let probed =
            host.search_queries().iter().filter(|query| query.starts_with("from:@")).count();
        tx.send(()).expect("signal shutdown");
        tokio::time::timeout(Duration::from_secs(2), pump)
            .await
            .expect("the pump must not outlive its shutdown")
            .expect("no panic");

        assert_eq!(mentioned, 1, "the mention task runs once on its 15 s clock, not the 1 s one");
        assert_eq!(probed, 1, "the probe runs once on its 60 s clock, not the 1 s one");
    }

    /// **The probe's query is its own.** `from:@<handle> is:thread` is the
    /// own-thread search the audit names; the mention token would return
    /// every mention instead.
    #[tokio::test]
    async fn the_threads_probe_searches_the_users_own_threads() {
        let host = FakeHost::with_subscriptions(vec![sub_mentions("acme")]);

        probe_threads(&host, &host, "acme").await.expect("the probe");

        assert_eq!(
            host.search_queries(),
            vec!["from:@tester is:thread".to_owned()],
            "the probe's query is the own-thread search, not the mention token",
        );
    }

    /// A probe with no destination spends no search: the mention targets are
    /// the sessions that asked to be told, and none means no one to hand a
    /// thread to.
    #[tokio::test]
    async fn a_probe_with_no_target_spends_no_search() {
        let host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);

        probe_threads(&host, &host, "acme").await.expect("the probe");

        assert_eq!(host.count_for("search.messages"), 0, "no destination, no search call");
    }

    /// **The probe reads only the newest page.** A thread it is for was just
    /// started, so it sorts at the top; paging to the end would re-read every
    /// own-thread hit every minute and spend the search tier.
    #[tokio::test]
    async fn the_probe_reads_only_the_newest_page() {
        let host = FakeHost::with_subscriptions(vec![sub_mentions("acme")]);
        host.seed_search_pages(vec![
            vec![search_match("200.0", "C1", "mine")],
            vec![search_match("100.0", "C2", "older")],
        ]);

        probe_threads(&host, &host, "acme").await.expect("the probe");

        assert_eq!(host.count_for("search.messages"), 1, "the probe stops at the newest page");
    }

    /// The mention stream's clock is its own task, not the conversation
    /// pass's: it runs at the interval it is handed however the conversation
    /// clock is configured.
    #[tokio::test]
    async fn the_mention_stream_runs_on_its_own_clock() {
        let host = Arc::new(FakeHost::with_subscriptions(vec![sub_mentions("acme")]));
        FakeHost::set_api_self(&host);
        host.seed_search(vec![search_match("200.1", "C1", "ping <@U1>")]);

        let (tx, rx) = oneshot::channel();
        let pump_host: Arc<dyn SlackHost> = Arc::clone(&host) as Arc<dyn SlackHost>;
        let api: Arc<dyn SlackApi> = Arc::clone(&host) as Arc<dyn SlackApi>;
        let pump = tokio::spawn(run_mention_pump(
            pump_host,
            api,
            "acme".to_owned(),
            Duration::from_secs(1),
            0,
            rx,
        ));
        for _ in 0..40 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            if host.count_for("search.messages") >= 2 {
                break;
            }
        }
        let calls = host.count_for("search.messages");
        let _ = tx.send(());
        let _ = pump.await;

        assert!(calls >= 2, "the first pass runs at once and the next on its own clock: {calls}");
    }

    /// If this ever runs for a workspace with no mention target, it spends
    /// a search call for nothing on every tick and the cost of the feature
    /// silently becomes per-workspace-per-poll.
    #[tokio::test]
    async fn a_mention_sweep_with_no_targets_does_not_search_at_all() {
        let host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);

        sweep_mentions(&host, &host, "acme").await.expect("sweep");
        assert_eq!(
            host.count_for("search.messages"),
            0,
            "an unsubscribed workspace must not spend a call",
        );
    }

    /// **A thread the user started in an unwatched channel is probed and
    /// followed.** No window read reaches it and no mention names him; the
    /// `from:@me is:thread` search is the polling approximation of push.
    /// The hit -> follow -> delivery path is measured here; the live half of
    /// the query is not, since this project carries no `[[slack]]` token.
    #[tokio::test]
    async fn a_thread_the_user_started_in_an_unwatched_channel_is_probed_and_followed() {
        let host = FakeHost::with_subscriptions(vec![sub_mentions("acme")]);
        let mut hit = search_match("1700000150.000000", "C9", "my own thread");
        hit.thread_ts = Some("1700000100.000000".to_owned());
        hit.user = Some("U1".to_owned());
        host.seed_search(vec![hit]);

        let (outcome, log) = captured(probe_threads(&host, &host, "acme")).await;
        outcome.expect("the probe");

        assert!(log.contains("scope=\"threads-probe\""), "the probe records its pass: {log}");
        assert!(log.contains("search_messages=1"), "the probe counts its one search: {log}");
        assert_eq!(
            host.thread_cursor("acme", "C9", "1700000100.000000").as_deref(),
            Some("1700000150.000000"),
            "the probe follows the thread at the user's own message",
        );

        // A reply after the user's own message reaches the sessions that
        // asked to be told.
        host.seed_replies(
            "C9",
            "1700000100.000000",
            vec![
                parent_with_replies("1700000100.000000", 2),
                reply("1700000150.000000", "1700000100.000000", "U1", "my own reply"),
                reply("1700000200.000000", "1700000100.000000", "U8", "the answer"),
            ],
        );
        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the sweep");

        assert!(
            host.delivered().iter().any(|message| message.ts == "1700000200.000000"),
            "the thread's answer arrives on the walk: {:?}",
            host.delivered(),
        );
    }

    /// **A mention sweep with no target makes no record.** The budget record
    /// is the meter's read, and a workspace that never searched has nothing
    /// to account; without the early return every workspace emits one every
    /// mention clock tick.
    #[tokio::test]
    async fn a_mention_sweep_with_no_target_records_no_budget() {
        let host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);

        let (outcome, log) = captured(sweep_mentions(&host, &host, "acme")).await;

        outcome.expect("sweep");
        assert!(!log.contains("slack_sweep_budget"), "no search, no record: {log}");
    }

    /// Without a cursor seeded at the mention, the first sweep of the new
    /// subscription delivers the newest page of the channel's history as
    /// if it were all new.
    #[tokio::test]
    async fn a_freshly_auto_subscribed_conversation_starts_from_the_mention() {
        let host = FakeHost::with_subscriptions(vec![sub_mentions("acme")]);
        host.seed_search(vec![search_match("200.1", "C1", "ping <@U1>")]);
        sweep_mentions(&host, &host, "acme").await.expect("sweep");

        // The channel's own past still exists; none of it may arrive.
        host.seed_history(
            "C1",
            vec![
                history_message("250.1", "U9", "after the mention"),
                history_message("150.1", "U9", "before the mention"),
            ],
        );
        sweep(&host, &host, "acme").await.expect("sweep");

        let texts: Vec<_> = host.delivered().into_iter().map(|m| m.text).collect();
        assert_eq!(
            texts,
            vec!["ping <@U1>".to_owned(), "after the mention".to_owned()],
            "the subscription starts at the mention, not at the channel's history",
        );
    }

    /// A page holds the newest hits, so a backlog wider than one page is
    /// lost if the cursor advances past the page. The walk follows the
    /// cursor and delivers all of them.
    #[tokio::test]
    async fn a_mention_backlog_wider_than_one_page_is_delivered_without_loss() {
        let host = FakeHost::with_subscriptions(vec![sub_mentions("acme")]);
        let all: Vec<SlackSearchMatch> = (0..25)
            .rev()
            .map(|n| search_match(&format!("1{n:02}.1"), "C1", "ping <@U1>"))
            .collect();
        let newest = all[0].ts.clone();
        let oldest = all[24].ts.clone();
        let (page_one, page_two) = all.split_at(20);
        host.seed_search_pages(vec![page_one.to_vec(), page_two.to_vec()]);

        let outcome = sweep_mentions(&host, &host, "acme").await.expect("sweep");
        assert_eq!(outcome.delivered, 25, "every mention in the backlog arrives");
        assert_eq!(host.watermark("acme", MENTION_CURSOR).expect("watermark"), Some(newest));
        assert_ne!(
            host.watermark("acme", MENTION_CURSOR).expect("watermark"),
            Some(oldest),
            "nothing is skipped"
        );
    }

    /// **A pass that stops early still flushes what it handed over.** The
    /// seen-set write happens on every exit path: a pass that delivers one
    /// hit and then holds on an in-flight post must not lose that hit, or
    /// the next pass re-dispatches it.
    #[tokio::test]
    async fn a_stopped_mentions_pass_flushes_what_it_handed_over() {
        let host = FakeHost::with_subscriptions(vec![sub_mentions("acme")]);
        host.seed_search(vec![
            search_match("1700000000.000100", "C1", "one <@U1>"),
            search_match("1700000000.000200", "C2", "two <@U1>"),
        ]);
        // The second hit's conversation has a post in flight, so the pass
        // stops after the first hand-off.
        host.set_post_in_flight("acme", "C2", true);
        let writes = host.mention_writes();

        sweep_mentions(&host, &host, "acme").await.expect("the first pass");
        assert_eq!(
            host.mention_writes() - writes,
            1,
            "the stopped pass flushed the hit it handed over",
        );
        host.set_post_in_flight("acme", "C2", false);

        sweep_mentions(&host, &host, "acme").await.expect("the second pass");
        let texts: Vec<String> = host.delivered().into_iter().map(|message| message.text).collect();
        assert_eq!(
            texts,
            vec!["one <@U1>".to_owned(), "two <@U1>".to_owned()],
            "the flushed hit is not re-dispatched and the held one arrives once: {texts:?}",
        );
    }

    /// **A pass's delivered mentions are one store write.** The durable set
    /// is rewritten per write, so a write per hit paid a redb commit per
    /// mention.
    #[tokio::test]
    async fn a_mentions_pass_writes_its_seen_set_once() {
        let host = FakeHost::with_subscriptions(vec![sub_mentions("acme")]);
        host.seed_search_pages(vec![
            vec![search_match("100.1", "C1", "a <@U1>"), search_match("100.2", "C2", "b <@U1>")],
            vec![search_match("100.3", "C3", "c <@U1>")],
        ]);
        let writes = host.mention_writes();

        let outcome = sweep_mentions(&host, &host, "acme").await.expect("the sweep");

        assert_eq!(outcome.delivered, 3, "all three hits are handed over");
        assert_eq!(
            host.mention_writes() - writes,
            1,
            "the pass's hits are written once, not once per hit",
        );
    }

    /// **The overlap floor stops the mention paging.** Hits are
    /// newest-first, so a page whose oldest hit is at or below the floor
    /// means nothing behind it can pass the floor: paging on would walk the
    /// workspace's whole mention history - up to 200 search calls a pass -
    /// for hits already refused.
    #[tokio::test]
    async fn the_mention_walk_stops_at_the_overlap_floor() {
        let host = FakeHost::with_subscriptions(vec![sub_mentions("acme")]);
        host.set_watermark("acme", MENTION_CURSOR, "1700001000.000000");
        host.seed_search_pages(vec![
            vec![search_match("1700000900.000000", "C1", "newer <@U1>")],
            vec![search_match("1700000650.000000", "C1", "below the floor <@U1>")],
            vec![search_match("1700000600.000000", "C1", "older still <@U1>")],
        ]);

        let outcome = sweep_mentions(&host, &host, "acme").await.expect("sweep");

        assert_eq!(
            host.count_for("search.messages"),
            2,
            "the walk stops on the page whose oldest hit is below the floor",
        );
        let texts: Vec<String> = host.delivered().into_iter().map(|message| message.text).collect();
        assert_eq!(texts, vec!["newer <@U1>".to_owned()], "only the hit above the floor arrives");
        assert_eq!(outcome.delivered, 1);
    }

    /// The search query is the literal mention token, so it matches the
    /// agent's own posts that quote one. The ledger refuses those, at the
    /// indexing lag that would otherwise make a self-echo loop; a message
    /// the user wrote is delivered, or their own side of the thread is missing.
    #[tokio::test]
    async fn the_mention_sweep_refuses_its_own_ledgered_post_and_delivers_the_users_own() {
        let host = FakeHost::with_subscriptions(vec![sub_mentions("acme")]);
        let mut agent_post = search_match("300.2", "C1", "mine <@U1>");
        agent_post.user = Some("U1".to_owned());
        let mut user_post = search_match("250.1", "C1", "what I wrote <@U1>");
        user_post.user = Some("U1".to_owned());
        host.seed_search(vec![search_match("200.1", "C1", "theirs <@U1>"), agent_post, user_post]);
        host.record_own_post("acme", "C1", "300.2", Some(thread_owner("forge", None)));

        let outcome = sweep_mentions(&host, &host, "acme").await.expect("sweep");
        assert_eq!(outcome.delivered, 2, "the agent's post is refused; every other hit arrives");
        let texts: Vec<_> = host.delivered().into_iter().map(|m| m.text).collect();
        assert!(!texts.iter().any(|t| t == "mine <@U1>"), "no self-echo: {texts:?}");
        assert!(
            texts.iter().any(|t| t == "what I wrote <@U1>"),
            "the user's own mention is delivered: {texts:?}",
        );
    }

    /// A dispatch failure must leave the cursor where it was, so the next
    /// sweep re-fetches the whole window; dedupe absorbs what already
    /// reached a session. The conversation's news is one delivery now, so
    /// a failure holds the whole of it rather than part.
    #[tokio::test]
    async fn a_failed_delivery_holds_the_cursor_at_its_previous_value() {
        let host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);
        host.set_watermark("acme", "D1", "050.0");
        host.seed_history(
            "D1",
            // The wire's order: newest first.
            vec![
                history_message("300.1", "U9", "newest"),
                history_message("200.1", "U9", "in the same batch"),
                history_message("100.1", "U9", "oldest"),
            ],
        );
        host.fail_delivery_at(0);

        let outcome = sweep(&host, &host, "acme").await.expect("sweep");
        assert_eq!(outcome.delivered, 0, "a block that did not land is not delivered");
        assert!(host.delivered().is_empty(), "nothing of a failed block reached the session");
        assert_eq!(
            host.watermark("acme", "D1"),
            Ok(Some("050.0".to_owned())),
            "the cursor holds below the failure instead of jumping past it",
        );
    }

    #[tokio::test]
    async fn a_mention_creates_a_conversation_subscription() {
        let host = FakeHost::with_subscriptions(vec![sub_mentions("acme")]);
        host.seed_search(vec![search_match("200.1", "C1", "ping <@U1>")]);

        sweep_mentions(&host, &host, "acme").await.expect("sweep");
        assert_eq!(host.auto_subscribed(), vec!["C1".to_owned()]);
    }

    #[tokio::test]
    async fn an_already_watched_conversation_is_not_subscribed_twice() {
        let host = FakeHost::with_subscriptions(vec![
            sub_mentions("acme"),
            sub_channel("acme", "C1", SlackWatchMode::All),
        ]);
        host.seed_search(vec![search_match("200.1", "C1", "ping <@U1>")]);

        sweep_mentions(&host, &host, "acme").await.expect("sweep");
        assert!(host.auto_subscribed().is_empty(), "C1 is already watched");
    }

    fn sub_channel(workspace: &str, id: &str, mode: SlackWatchMode) -> SlackSubscription {
        let mut sub =
            sub_for(SlackSubscriptionTarget::Conversation { id: id.to_owned(), name: None, mode });
        sub.workspace = workspace.to_owned();
        sub
    }

    #[tokio::test]
    async fn a_sweep_delivers_only_what_follows_the_watermark() {
        let host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);
        host.seed_history(
            "D1",
            vec![history_message("200.1", "U9", "newer"), history_message("100.1", "U9", "older")],
        );
        host.set_watermark("acme", "D1", "150.0");

        let outcome = sweep(&host, &host, "acme").await.expect("sweep");
        assert_eq!(outcome.delivered, 1);
        assert_eq!(host.delivered()[0].text, "newer");
    }

    #[tokio::test]
    async fn a_sweep_advances_the_watermark_to_the_newest_seen() {
        let host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);
        host.set_watermark("acme", "D1", "050.0");
        host.seed_history(
            "D1",
            // The wire's order: newest first.
            vec![history_message("300.2", "U9", "newest"), history_message("200.1", "U9", "older")],
        );

        sweep(&host, &host, "acme").await.expect("sweep");
        assert_eq!(host.watermark("acme", "D1").expect("watermark"), Some("300.2".to_owned()));
    }

    /// The defect this fix exists for: a message corrected after delivery
    /// keeps its `ts`, so a ts-only cursor test drops the edit on every
    /// sweep. The correction must arrive, and the cursor must clear the
    /// edit - a cursor left below it re-offers the message every tick, and
    /// redispatches it once the delivery memory lapses.
    #[tokio::test]
    async fn an_edit_to_a_delivered_message_arrives_and_the_cursor_clears_it() {
        let host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);
        host.set_watermark("acme", "D1", "100.0");
        let mut corrected = history_message("090.0", "U9", "deploy is RED");
        corrected.edited = Some("150.0".to_owned());
        host.seed_history("D1", vec![corrected]);

        let outcome = sweep(&host, &host, "acme").await.expect("the edit's sweep");
        assert_eq!(outcome.delivered, 1, "the correction is delivered");
        assert_eq!(host.delivered()[0].text, "deploy is RED", "with its new text");
        assert_eq!(
            host.delivered()[0].edited.as_deref(),
            Some("150.0"),
            "and it carries the edit ts the delivery memory keys on",
        );
        assert_eq!(
            host.watermark("acme", "D1"),
            Ok(Some("150.0".to_owned())),
            "the cursor clears the edit, so the next sweep does not re-offer it",
        );

        let again = sweep(&host, &host, "acme").await.expect("a quiet sweep");
        assert_eq!(again.delivered, 0, "an edit is delivered once, not every tick");
    }

    /// Without paging, a conversation that exceeds one page inside a poll
    /// interval loses the surplus: the sweep would advance the watermark
    /// past messages it never fetched, and nothing would ever report it.
    #[tokio::test]
    async fn a_sweep_reads_every_history_page_before_advancing() {
        let host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);
        host.set_watermark("acme", "D1", "050.0");
        host.seed_history_pages(
            "D1",
            // The wire's order: newest page first.
            vec![
                vec![history_message("300.3", "U9", "three")],
                vec![history_message("200.2", "U9", "two")],
                vec![history_message("100.1", "U9", "one")],
            ],
        );

        sweep(&host, &host, "acme").await.expect("sweep");
        let texts: Vec<_> = host.delivered().into_iter().map(|m| m.text).collect();
        assert_eq!(texts, vec!["three".to_owned(), "two".to_owned(), "one".to_owned()]);
        assert_eq!(
            host.watermark("acme", "D1").expect("watermark"),
            Some("300.3".to_owned()),
            "the cursor clears every page that was read",
        );
    }

    #[tokio::test]
    async fn a_rate_limit_is_reported_rather_than_retried_inline() {
        let mut host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);
        host.fail_with_rate_limit(Duration::from_secs(7));

        let outcome = sweep(&host, &host, "acme").await.expect("a 429 is not an error");
        assert_eq!(outcome.rate_limited, Some(Duration::from_secs(7)));
    }

    #[tokio::test]
    async fn a_message_in_a_thread_pulls_its_replies_and_dedupes_the_parent() {
        // The measured behaviour: Slack repeats the parent on every page, so
        // it arrives once per page without dedupe.
        let host =
            FakeHost::with_subscriptions(vec![sub_channel("acme", "C1", SlackWatchMode::All)]);
        host.set_watermark("acme", "C1", "050.0");
        let root =
            SlackHistoryMessage { text: "root".to_owned(), ..parent_with_replies("100.0", 2) };
        host.seed_history("C1", vec![root.clone()]);
        host.seed_replies(
            "C1",
            "100.0",
            vec![
                root.clone(),
                history_message("150.0", "U1", "the user's own reply"),
                reply("200.1", "100.0", "U8", "reply one"),
                root,
                reply("300.2", "100.0", "U8", "reply two"),
            ],
        );

        sweep(&host, &host, "acme").await.expect("sweep");
        let texts: Vec<_> = host.delivered().into_iter().map(|m| m.text).collect();
        assert_eq!(
            texts,
            vec![
                "root".to_owned(),
                "the user's own reply".to_owned(),
                "reply one".to_owned(),
                "reply two".to_owned(),
            ],
            "the parent must not repeat per page, and the user's own reply rides in",
        );
    }

    /// An edited parent is news again, which makes the sweep read its
    /// thread fresh - and a corrected reply whose own ts sits behind the
    /// conversation cursor has to ride that read in. Filtering the read on
    /// ts alone is the same drop the conversation batch had.
    #[tokio::test]
    async fn a_corrected_reply_rides_in_on_its_parents_redelivery() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        // The channel moved on past the thread: only the corrections are
        // past the cursor, the messages' own ts values are not.
        host.set_watermark("acme", "C1", "300.0");
        let mut corrected_parent = parent_with_replies("100.0", 2);
        corrected_parent.edited = Some("340.0".to_owned());
        let mut corrected = reply("150.0", "100.0", "U8", "the answer, corrected");
        corrected.edited = Some("350.0".to_owned());
        host.seed_history("C1", vec![corrected_parent.clone()]);
        host.seed_replies(
            "C1",
            "100.0",
            vec![
                corrected_parent,
                history_message("105.0", "U1", "the user's own reply"),
                corrected,
            ],
        );
        host.follow_thread("acme", "C1", "100.0", thread_owner("forge", Some("tester")), "150.0");

        sweep(&host, &host, "acme").await.expect("the corrections' sweep");

        let delivered = host.delivered();
        assert!(
            delivered.iter().any(|message| message.ts == "100.0" && message.text == "trigger"),
            "the corrected parent is delivered: {delivered:?}",
        );
        assert!(
            delivered
                .iter()
                .any(|message| message.ts == "150.0" && message.text == "the answer, corrected"),
            "and its thread's corrected reply rides the fresh read: {delivered:?}",
        );

        // The conversation batch hands the correction over and advances the
        // thread's edit stamp; the reply cursor stays at 150. A restart must
        // read that stamp back, or the next whole read offers the 350 edit
        // again - a mark seeded from the cursor (150) does exactly that.
        host.restart();
        let calls_before = host.replies_calls();
        sweep(&host, &host, "acme").await.expect("the first sweep after a restart");
        assert!(host.replies_calls() > calls_before, "the thread was walked after the restart");
        assert_eq!(
            host.replies_oldest().last(),
            Some(&None),
            "the walk reads the thread whole: {:?}",
            host.replies_oldest(),
        );
        assert_eq!(
            host.delivered()
                .iter()
                .filter(|message| message.text == "the answer, corrected")
                .count(),
            1,
            "the correction is not handed over twice: {:?}",
            host.delivered(),
        );
    }

    /// A correction in a thread the user is in, with its parent never news
    /// again. An edit keeps the reply's `ts`, so `latest_reply` does not
    /// move: the whole read on its interval is the one pass that finds it,
    /// and the walk must judge a reply by its edit as well as its `ts`.
    /// Neither half is what the conversation path does - it re-reads the
    /// thread only when its parent is redelivered.
    #[tokio::test]
    async fn a_corrected_reply_in_a_participating_thread_arrives_without_its_parent() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        let parent = parent_with_latest_reply("100.0", 2, "150.0");
        host.set_watermark("acme", "C1", "050.0");
        host.seed_history("C1", vec![parent.clone()]);
        host.seed_replies(
            "C1",
            "100.0",
            vec![
                parent.clone(),
                history_message("105.0", "U1", "the user's own reply"),
                reply("150.0", "100.0", "U8", "the answer"),
            ],
        );
        sweep(&host, &host, "acme").await.expect("trigger sweep");
        assert!(
            host.delivered().iter().any(|message| message.ts == "150.0"),
            "the trigger sweep delivers the reply: {:?}",
            host.delivered(),
        );

        // The parent is still in the newest page and never moves; the reply
        // below the thread cursor is corrected. The thread is quiet by the
        // window's proof, so the interval's whole read is the pass that
        // judges the edit - a quiet participating thread costs no call
        // between whole reads.
        let mut corrected = reply("150.0", "100.0", "U8", "the answer, corrected");
        corrected.edited = Some("990.0".to_owned());
        host.seed_history("C1", vec![parent_with_latest_reply("100.0", 2, "150.0")]);
        host.seed_replies(
            "C1",
            "100.0",
            vec![parent, history_message("105.0", "U1", "the user's own reply"), corrected],
        );
        host.age_thread_full_read("acme", "C1", "100.0", Duration::from_secs(601));

        sweep(&host, &host, "acme").await.expect("the correction's sweep");

        let delivered = host.delivered();
        assert!(
            delivered
                .iter()
                .any(|message| message.ts == "150.0" && message.text == "the answer, corrected"),
            "the corrected reply arrives though its parent never moved: {delivered:?}",
        );
        assert_eq!(
            host.thread_cursor("acme", "C1", "100.0").as_deref(),
            Some("150.0"),
            "the cursor is the newest reply ts, not the edit stamp above it",
        );
        assert_eq!(
            host.thread_edit_watermark("acme", "C1", "100.0").as_deref(),
            Some("990.0"),
            "the edit watermark is what clears the correction, so the next tick does not re-offer it",
        );

        // The whole read must not offer the correction a second time: the
        // watermark moved when the cheap tick handed it over, and the
        // delivery memory has lapsed long before ten minutes pass.
        host.age_thread_full_read("acme", "C1", "100.0", Duration::from_secs(601));
        sweep(&host, &host, "acme").await.expect("the whole read");
        let corrected = host
            .delivered()
            .iter()
            .filter(|message| message.ts == "150.0" && message.text == "the answer, corrected")
            .count();
        assert_eq!(
            corrected,
            1,
            "the correction arrives once, not once per path: {:?}",
            host.delivered()
        );
    }

    /// **A correction the batch handed to one subscription still reaches a
    /// participant no subscription covers.** The batch delivers to
    /// subscriptions only; the thread walk is the path to a participant.
    /// The shared edit watermark may only pass a correction when every
    /// in-scope destination holds every correction the thread owes: the
    /// proof is the whole correction set per destination, not the newest
    /// stamp, so a destination handed a newer correction but not an older
    /// one keeps the mark (#3230). Production's parked and routed blocks
    /// settle through the delivery claim at the prompt's start.
    #[tokio::test]
    async fn a_correction_the_batch_reached_one_subscription_for_still_reaches_a_participant() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        let seat = thread_owner("forge", Some("tester"));
        let participant = thread_owner("thread", None);
        host.set_watermark("acme", "C1", "050.0");
        let parent = parent_with_latest_reply("100.0", 3, "250.0");
        host.seed_history("C1", vec![parent.clone()]);
        let mut corrected = reply("250.0", "100.0", "U8", "the answer, corrected");
        corrected.edited = Some("990.0".to_owned());
        host.seed_replies(
            "C1",
            "100.0",
            vec![parent, history_message("105.0", "U1", "the user's own reply"), corrected],
        );
        // The participant already holds a delivery high-water above the
        // corrected reply, so only the edit stamp can re-offer it - and only
        // if the batch did not move the shared mark past it.
        host.seed_thread(
            "acme",
            "C1",
            "100.0",
            "250.0",
            vec![seat.clone()],
            vec![participant.clone()],
        );
        host.set_thread_delivery("acme", "C1", "100.0", &participant, "300.0", 0);

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the conversation pass");

        let delivered: Vec<(SlackMessage, SlackThreadOwner)> = host
            .delivered()
            .into_iter()
            .zip(host.delivered_owners())
            .filter(|(message, _)| message.ts == "250.0")
            .collect();
        assert!(
            delivered.iter().any(|(message, owner)| {
                message.edited.as_deref() == Some("990.0") && owner == &participant
            }),
            "the participant no batch block reached still receives the correction: {delivered:?}",
        );
        assert_eq!(
            delivered
                .iter()
                .filter(|(message, owner)| {
                    message.edited.as_deref() == Some("990.0") && owner == &seat
                })
                .count(),
            1,
            "the batch and the walk do not both hand it to the subscription: {delivered:?}",
        );
    }

    /// **A destination holding a newer correction still gets the older one
    /// (#3230).** The batch handed the mentions-only watcher the corrected
    /// reply that named the user and the all-messages seat both replies, so
    /// both destinations held a correction and the old proof - the oldest of
    /// the two maxima - moved the shared mark past the older, unmentioned
    /// correction the watcher never received. With a delivery high-water
    /// above it, the shared mark was then the only path back to it. The
    /// advance proves the correction set per destination instead, holds the
    /// mark, and the walk's whole read hands the older one over.
    #[tokio::test]
    async fn a_destination_holding_a_newer_correction_still_gets_the_older_one() {
        let seat = thread_owner("forge", Some("a"));
        let watcher = thread_owner("forge", Some("b"));
        let mentions_only = SlackSubscription {
            id: uuid::Uuid::new_v4(),
            workspace: "acme".to_owned(),
            project: "forge".to_owned(),
            team_role: Some("b".to_owned()),
            target: SlackSubscriptionTarget::Conversation {
                id: "C1".to_owned(),
                name: None,
                mode: SlackWatchMode::MentionsOnly,
            },
            created_at: std::time::SystemTime::UNIX_EPOCH,
        };
        let host = FakeHost::with_subscriptions(vec![
            sub_conversation_owned_by("acme", "forge", Some("a"), "C1"),
            mentions_only,
        ]);
        host.set_watermark("acme", "C1", "050.0");
        let parent = parent_with_latest_reply("100.0", 3, "250.0");
        host.seed_history("C1", vec![parent.clone()]);
        let mut older = reply("150.0", "100.0", "U8", "older, corrected");
        older.edited = Some("160.0".to_owned());
        let mut newer = reply("250.0", "100.0", "U8", "the newer one names <@U1>");
        newer.edited = Some("990.0".to_owned());
        host.seed_replies("C1", "100.0", vec![parent, older.clone(), newer]);
        // The watcher is a participant of the thread, and its delivery
        // high-water sits above the older correction: only the edit stamp
        // can re-offer it.
        host.seed_thread("acme", "C1", "100.0", "050.0", vec![seat], vec![watcher.clone()]);
        host.set_thread_delivery("acme", "C1", "100.0", &watcher, "300.0", 0);

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the conversation pass");

        let delivered: Vec<(SlackMessage, SlackThreadOwner)> = host
            .delivered()
            .into_iter()
            .zip(host.delivered_owners())
            .filter(|(message, _)| message.ts == "150.0")
            .collect();
        assert!(
            delivered.iter().any(|(message, owner)| {
                message.edited.as_deref() == Some("160.0") && owner == &watcher
            }),
            "the older correction still reaches the destination that held the newer one: \
             {delivered:?}",
        );
    }

    /// **The advance's in-scope set matches the walk's destination set.**
    /// A conversation the directory does not name, whose row stored
    /// `dm_class = Some(true)`, is walked as a DM: the DirectMessages
    /// subscribers are destinations of its threads. Deriving the class from
    /// the listing entry alone left them out of the advance's covered set,
    /// so the batch moved the shared edit mark past a correction the DM
    /// subscriber never received.
    #[tokio::test]
    async fn a_stored_dm_class_keeps_the_advance_behind_the_dm_subscriber() {
        let named = sub_conversation_owned_by("acme", "forge", Some("chan"), "C1");
        let dm = sub_dm("acme");
        let dm_owner = thread_owner("forge", None);
        let host = FakeHost::with_subscriptions(vec![named, dm]);
        host.set_watermark("acme", "C1", "050.0");
        let parent = parent_with_latest_reply("100.0", 3, "250.0");
        // Not in the directory: the entry the sweep appends carries no
        // class, and the row's stored class is the only DM verdict.
        host.seed_history_unlisted("C1", vec![parent.clone()]);
        let mut corrected = reply("250.0", "100.0", "U8", "the answer, corrected");
        corrected.edited = Some("990.0".to_owned());
        host.seed_replies(
            "C1",
            "100.0",
            vec![parent, history_message("105.0", "U1", "the user's own reply"), corrected],
        );
        host.seed_thread(
            "acme",
            "C1",
            "100.0",
            "250.0",
            vec![thread_owner("forge", Some("chan"))],
            Vec::new(),
        );
        host.threads.lock().expect("lock").get_mut("acme/C1/100.0").expect("the row").dm_class =
            Some(true);

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the conversation pass");

        let delivered: Vec<(SlackMessage, SlackThreadOwner)> = host
            .delivered()
            .into_iter()
            .zip(host.delivered_owners())
            .filter(|(message, _)| message.ts == "250.0")
            .collect();
        assert!(
            delivered.iter().any(|(message, owner)| {
                message.edited.as_deref() == Some("990.0") && owner == &dm_owner
            }),
            "the DM subscriber the walk treats as a destination receives the correction: \
             {delivered:?}",
        );
    }

    /// A thread row re-created after its owners went re-follows at
    /// `latest_reply`, which an edit does not move. The first walk filters by
    /// `ts` alone, so an old correction the previous row already handed over
    /// is not delivered again; the periodic whole read is what finds edits
    /// once the row has been walked.
    #[tokio::test]
    async fn a_recreated_thread_does_not_replay_an_edit_its_seed_already_passed() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        // The channel moved past the thread, so only the thread walk can see
        // these replies.
        host.set_watermark("acme", "C1", "300.0");
        let parent = parent_with_latest_reply("100.0", 2, "200.0");
        let mut corrected = reply("150.0", "100.0", "U8", "the answer, corrected");
        corrected.edited = Some("990.0".to_owned());
        host.seed_history("C1", vec![]);
        host.seed_replies(
            "C1",
            "100.0",
            vec![parent, history_message("105.0", "U1", "their own reply"), corrected],
        );
        // A re-created row, seeded at the thread's newest reply.
        host.follow_thread("acme", "C1", "100.0", thread_owner("forge", Some("tester")), "200.0");

        sweep(&host, &host, "acme").await.expect("the first walk");
        assert!(
            !host.delivered().iter().any(|message| message.ts == "150.0"),
            "the first walk filters by ts: {:?}",
            host.delivered(),
        );

        // The first walk starts the interval; age it to reach the whole pass.
        host.age_thread_full_read("acme", "C1", "100.0", Duration::from_secs(601));
        sweep(&host, &host, "acme").await.expect("the periodic whole read");
        assert!(
            host.delivered()
                .iter()
                .any(|message| message.ts == "150.0" && message.text == "the answer, corrected"),
            "the whole read finds the correction: {:?}",
            host.delivered(),
        );
    }

    /// **A correction handed over before a restart must not be handed over
    /// again.** The edit stamp is durable with the thread row; a restart
    /// clears the process clocks, and the first whole read after it judges
    /// every edited reply against that stamp. Lost, the read hands the
    /// thread's whole edit history over again, each one labelled old and
    /// edited.
    #[tokio::test]
    async fn a_restart_does_not_re_deliver_an_edit_the_thread_row_already_judged() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        // Replies never appear in history, so only the thread walk sees
        // them; the parent brings the thread into the sweep.
        let parent = parent_with_latest_reply("100.0", 2, "150.0");
        host.set_watermark("acme", "C1", "050.0");
        host.seed_history("C1", vec![parent.clone()]);
        host.seed_replies(
            "C1",
            "100.0",
            vec![
                parent.clone(),
                history_message("105.0", "U1", "the user's own reply"),
                reply("150.0", "100.0", "U8", "the answer"),
            ],
        );
        sweep(&host, &host, "acme").await.expect("the trigger sweep");
        assert!(
            host.delivered().iter().any(|message| message.ts == "150.0"),
            "the trigger sweep delivers the reply: {:?}",
            host.delivered(),
        );

        // The reply is corrected; the correction lands and moves the stamp.
        let mut corrected = reply("150.0", "100.0", "U8", "the answer, corrected");
        corrected.edited = Some("990.0".to_owned());
        // An edit does not move `latest_reply`, so the parent's window row
        // is unchanged; the interval's whole read is what judges the edit.
        host.seed_history("C1", vec![parent_with_latest_reply("100.0", 2, "150.0")]);
        host.seed_replies(
            "C1",
            "100.0",
            vec![parent, history_message("105.0", "U1", "the user's own reply"), corrected],
        );
        host.age_thread_full_read("acme", "C1", "100.0", Duration::from_secs(601));
        sweep(&host, &host, "acme").await.expect("the correction's sweep");
        assert_eq!(
            host.delivered()
                .iter()
                .filter(|message| message.text == "the answer, corrected")
                .count(),
            1,
            "the correction is handed over once: {:?}",
            host.delivered(),
        );

        // A restart keeps the row and drops every process clock.
        host.restart();
        let calls_before = host.replies_calls();

        sweep(&host, &host, "acme").await.expect("the first sweep after a restart");
        assert!(
            host.replies_calls() > calls_before,
            "the thread was walked after the restart: {calls_before} calls before",
        );
        assert_eq!(
            host.replies_oldest().last(),
            Some(&None),
            "and the first post-restart walk reads the thread whole: {:?}",
            host.replies_oldest(),
        );
        assert_eq!(
            host.delivered()
                .iter()
                .filter(|message| message.text == "the answer, corrected")
                .count(),
            1,
            "the correction is not handed over again after the restart: {:?}",
            host.delivered(),
        );
    }

    /// A channel longer than the page cap refuses rather than returning the
    /// newest pages as if they were the whole backlog.
    #[tokio::test]
    async fn a_channel_past_the_page_cap_refuses_instead_of_returning_partial_history() {
        let host = FakeHost::default();
        let pages: Vec<Vec<SlackHistoryMessage>> = (0..=MAX_HISTORY_PAGES)
            .map(|n| vec![history_message(&format!("{}.0", 200 + n), "U8", "a message")])
            .collect();
        host.seed_history_pages("C1", pages);

        let err = fetch_history(&host, "acme", "C1", None, usize::MAX, None)
            .await
            .expect_err("the walk must not read as complete")
            .error;

        assert!(
            matches!(&err, SlackError::Truncated { pages, .. } if *pages == MAX_HISTORY_PAGES),
            "the refusal names the cap it hit: {err:?}",
        );
    }

    /// A caller-bounded thread read still refuses when the thread is longer
    /// than the page cap: the rows it would return are not the read.
    #[tokio::test]
    async fn a_thread_read_past_the_page_cap_refuses() {
        let host = FakeHost::default();
        let pages: Vec<Vec<SlackHistoryMessage>> = (0..=MAX_REPLY_PAGES)
            .map(|n| vec![reply(&format!("{}.0", 200 + n), "100.0", "U8", "a reply")])
            .collect();
        host.seed_replies_pages("C1", "100.0", pages);

        let err = read_thread(&host, "C1", "100.0", 50_000)
            .await
            .expect_err("the read must not stop at the cap and call it done");

        assert!(
            matches!(&err, SlackError::Truncated { pages, .. } if *pages == MAX_REPLY_PAGES),
            "{err:?}",
        );
    }

    /// A thread longer than the page cap refuses rather than reading as a
    /// complete walk: the pages collected are the oldest, so returning them
    /// as success would advance a cursor past every reply the walk never
    /// reached.
    #[tokio::test]
    async fn a_thread_past_the_page_cap_refuses_instead_of_returning_the_oldest_pages() {
        let host = FakeHost::default();
        let pages: Vec<Vec<SlackHistoryMessage>> = (0..=MAX_REPLY_PAGES)
            .map(|n| vec![reply(&format!("{}.0", 200 + n), "100.0", "U8", "a reply")])
            .collect();
        host.seed_replies_pages("C1", "100.0", pages);

        let err = fetch_replies(&host, "acme", "C1", "100.0", None, usize::MAX, None)
            .await
            .expect_err("the walk must not read as complete")
            .error;

        assert!(
            matches!(&err, SlackError::Truncated { pages, .. } if *pages == MAX_REPLY_PAGES),
            "the refusal names the cap it hit: {err:?}",
        );
    }

    /// **One thread's throttle must not end the sweep.** A 429 on a thread's
    /// read arms the pump's backoff and the walk moves on, so the threads
    /// behind it still deliver.
    #[tokio::test]
    async fn a_throttled_thread_stops_the_slice_at_its_mark() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        // Past both parents, so only the thread walk can see either reply.
        host.set_watermark("acme", "C1", "300.0");
        host.seed_history("C1", vec![]);
        // A ten-digit cursor: the row's `oldest` comparison is string order,
        // and a short fixture ts would floor below the reply it should reach.
        for parent in ["100.0", "200.0"] {
            host.follow_thread(
                "acme",
                "C1",
                parent,
                thread_owner("forge", Some("tester")),
                "1700000000.000000",
            );
            host.mark_thread_participating("acme", "C1", parent);
        }
        // The first walk spends the first-walk gate; the retry below is a
        // cheap tick, so the attempt stamp does not hold it back.
        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the first walks");

        for (parent, reply_ts) in [("100.0", "1700000500.000000"), ("200.0", "1700000900.000000")] {
            host.seed_replies("C1", parent, vec![reply(reply_ts, parent, "U8", "the answer")]);
        }
        let next = host.replies_calls();
        host.rate_limit_replies_at(next);

        let first =
            sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
                .await
                .expect("a 429 is not an error");

        assert_eq!(
            first.rate_limited,
            Some(Duration::from_secs(5)),
            "the throttle still reaches the pump",
        );
        assert_eq!(
            host.replies_calls(),
            next + 1,
            "the slice stopped on its first 429 and did not spend its rest",
        );
        // No thread completed this pass, so the mark is clear and the retry
        // starts at the head - where the throttled thread is. A mark names
        // only completed threads now: the resume starts after it, so marking
        // the stopped thread would skip it for a whole cycle.
        assert_eq!(
            host.thread_mark("conversations"),
            None,
            "nothing completed, so the retry starts at the head",
        );
        assert!(host.delivered().is_empty(), "nothing behind the 429 was handed over");

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the retry");

        let delivered_messages = host.delivered();
        let delivered: Vec<&str> = delivered_messages.iter().map(|m| m.ts.as_str()).collect();
        assert!(
            delivered.contains(&"1700000500.000000") && delivered.contains(&"1700000900.000000"),
            "the retry reads both threads from the mark: {delivered:?}",
        );
    }

    /// **An edit below the newest reply is not lost to a moving cursor.**
    /// The cheap tick advances the cursor to a newer reply first, so a whole
    /// read must judge the edit against its own watermark, not the cursor.
    #[tokio::test]
    async fn an_edit_below_a_newer_reply_still_arrives_on_the_whole_read() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        host.set_watermark("acme", "C1", "300.0");
        host.seed_history("C1", vec![]);
        let parent = reply("100.0", "100.0", "U9", "the parent");
        host.seed_replies(
            "C1",
            "100.0",
            vec![
                parent.clone(),
                reply("150.0", "100.0", "U8", "the answer"),
                reply("300.0", "100.0", "U8", "the second answer"),
            ],
        );
        host.follow_thread("acme", "C1", "100.0", thread_owner("forge", Some("tester")), "050.0");
        host.mark_thread_participating("acme", "C1", "100.0");
        sweep(&host, &host, "acme").await.expect("the first walk");
        assert_eq!(
            host.thread_cursor("acme", "C1", "100.0"),
            Some("300.0".to_owned()),
            "the first walk delivered both replies",
        );

        // The older reply is corrected, and a NEWER reply lands before the
        // next whole read; the cheap tick moves the cursor past the edit.
        let mut corrected = reply("150.0", "100.0", "U8", "the answer, corrected");
        corrected.edited = Some("400.0".to_owned());
        host.seed_replies(
            "C1",
            "100.0",
            vec![
                parent,
                corrected,
                reply("300.0", "100.0", "U8", "the second answer"),
                reply("500.0", "100.0", "U8", "a newer answer"),
            ],
        );
        sweep(&host, &host, "acme").await.expect("the cheap tick");
        assert!(
            host.delivered().iter().any(|message| message.ts == "500.0"),
            "the newer reply lands first: {:?}",
            host.delivered(),
        );
        assert_eq!(
            host.thread_cursor("acme", "C1", "100.0"),
            Some("500.0".to_owned()),
            "and moves the cursor past the edit at 400",
        );

        host.age_thread_full_read("acme", "C1", "100.0", Duration::from_secs(601));
        sweep(&host, &host, "acme").await.expect("the whole read");

        assert!(
            host.delivered()
                .iter()
                .any(|message| message.ts == "150.0" && message.text == "the answer, corrected"),
            "the correction arrives even though its stamp is behind the cursor: {:?}",
            host.delivered(),
        );
        assert_eq!(
            host.thread_cursor("acme", "C1", "100.0"),
            Some("500.0".to_owned()),
            "and the cursor is never moved back",
        );
    }

    /// **A failed hand-off must not spend the edit watermark.** The cursor
    /// holds on a failed delivery; the watermark has to hold with it, or a
    /// correction below the cursor is refused by every later whole read.
    #[tokio::test]
    async fn a_failed_delivery_holds_the_edit_watermark() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        host.set_watermark("acme", "C1", "300.0");
        host.seed_history("C1", vec![]);
        host.seed_replies(
            "C1",
            "100.0",
            vec![
                reply("150.0", "100.0", "U8", "the answer"),
                reply("300.0", "100.0", "U8", "the second answer"),
            ],
        );
        host.follow_thread("acme", "C1", "100.0", thread_owner("forge", Some("tester")), "050.0");
        host.mark_thread_participating("acme", "C1", "100.0");
        sweep(&host, &host, "acme").await.expect("the first walk");

        let mut corrected = reply("150.0", "100.0", "U8", "the answer, corrected");
        corrected.edited = Some("400.0".to_owned());
        host.seed_replies(
            "C1",
            "100.0",
            vec![corrected, reply("300.0", "100.0", "U8", "the second answer")],
        );
        host.age_thread_full_read("acme", "C1", "100.0", Duration::from_secs(601));
        // The first sweep already spent attempt 0; the whole read's block is
        // attempt 1, and this test fails exactly that one.
        host.fail_delivery_at(1);
        sweep(&host, &host, "acme").await.expect("the whole read");
        assert!(
            !host.delivered().iter().any(|message| message.text.contains("corrected")),
            "the failed block did not land: {:?}",
            host.delivered(),
        );
        assert_eq!(
            host.thread_cursor("acme", "C1", "100.0"),
            Some("300.0".to_owned()),
            "the cursor holds below the failure",
        );

        host.age_thread_full_read("acme", "C1", "100.0", Duration::from_secs(601));
        sweep(&host, &host, "acme").await.expect("the retry");
        assert!(
            host.delivered().iter().any(|message| message.text == "the answer, corrected"),
            "the retry still finds the correction: {:?}",
            host.delivered(),
        );

        // A newer reply moves the cursor above the correction, so the stamp,
        // never the cursor, is what judges the next edit: a mark seeded from
        // the cursor (500) would drop the 450 correction.
        host.seed_replies(
            "C1",
            "100.0",
            vec![
                reply("150.0", "100.0", "U8", "the answer, corrected"),
                reply("300.0", "100.0", "U8", "the second answer"),
                reply("500.0", "100.0", "U8", "a newer answer"),
            ],
        );
        sweep(&host, &host, "acme").await.expect("the newer reply's cheap tick");
        assert_eq!(
            host.thread_cursor("acme", "C1", "100.0"),
            Some("500.0".to_owned()),
            "the cursor moved past the correction",
        );

        // A restart empties the cache, so the mark comes from the row: 400,
        // the last handed edit stamp, never the 500 cursor.
        host.restart();
        let mut later = reply("150.0", "100.0", "U8", "the answer, corrected again");
        later.edited = Some("450.0".to_owned());
        host.seed_replies(
            "C1",
            "100.0",
            vec![
                later,
                reply("300.0", "100.0", "U8", "the second answer"),
                reply("500.0", "100.0", "U8", "a newer answer"),
            ],
        );
        sweep(&host, &host, "acme").await.expect("the first sweep after a restart");
        assert_eq!(
            host.replies_oldest().last(),
            Some(&None),
            "the walk reads the thread whole: {:?}",
            host.replies_oldest(),
        );
        assert!(
            host.delivered().iter().any(|message| message.text == "the answer, corrected again"),
            "an edit below the cursor but above the stamp still arrives: {:?}",
            host.delivered(),
        );
    }

    /// The double mirrors the host's legacy seed: a row with no edit stamp
    /// answers with its cursor, so a test cannot pass on a mark the real
    /// host would derive differently.
    #[test]
    fn the_fake_host_seeds_an_unstamped_thread_row_from_its_cursor() {
        let host = FakeHost::default();
        host.seed_thread("acme", "C1", "100.0", "500.0", Vec::new(), Vec::new());

        assert_eq!(
            host.thread_edit_watermark("acme", "C1", "100.0").as_deref(),
            Some("500.0"),
            "a row with no stamp reads its cursor, as the real host does",
        );
    }

    /// **A whole read the slice cuts short is not stamped.** The interval
    /// stamp used to be written before the call, so a long thread's whole
    /// read never completed and backed off for ten minutes without finishing
    /// - an edit below the newest page could never arrive. The read resumes
    /// across passes and the correction lands.
    #[tokio::test]
    async fn a_sliced_whole_read_completes_across_passes_and_finds_the_edit() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        host.set_watermark("acme", "C1", "050.0");
        host.seed_history("C1", vec![]);
        host.follow_thread("acme", "C1", "100.0", thread_owner("forge", Some("tester")), "050.0");
        host.mark_thread_participating("acme", "C1", "100.0");
        // A cheap tick has already moved the cursor to the newest reply, so
        // only a WHOLE read can see the correction below it, and the row's
        // first walk is behind it - the interval's whole read is the one
        // that must find the edit.
        host.advance_thread_cursor("acme", "C1", "100.0", "600.0");
        host.clear_thread_first_walk("acme", "C1", "100.0");
        host.age_thread_full_read("acme", "C1", "100.0", Duration::from_secs(601));
        let mut corrected = reply("200.0", "100.0", "U8", "the corrected old reply");
        corrected.edited = Some("700.0".to_owned());
        host.seed_replies_pages(
            "C1",
            "100.0",
            vec![
                vec![parent_with_replies("100.0", 5), reply("600.0", "100.0", "U8", "newest")],
                vec![reply("500.0", "100.0", "U8", "second")],
                vec![reply("400.0", "100.0", "U8", "third")],
                vec![reply("300.0", "100.0", "U8", "fourth")],
                vec![corrected],
            ],
        );

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the first slice");
        assert_eq!(
            host.reply_resume("acme", "C1", "100.0").expect("the resume mark"),
            Some(reply_mark(REPLY_MARK_WHOLE, "3")),
            "the whole read stopped at its page cursor",
        );

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the resumed whole read");
        assert!(
            host.delivered().iter().any(|message| message.text == "the corrected old reply"),
            "the completed whole read hands the correction over: {:?}",
            host.delivered(),
        );
    }

    /// **A whole read ignores a tail read's page cursor.** The page cursor
    /// belongs to the tail read that stored it; applying it to the interval's
    /// whole read would begin that read mid-thread and skip the pages it
    /// exists to re-judge for edits.
    #[tokio::test]
    async fn a_whole_read_ignores_a_tail_reads_page_cursor() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        host.set_watermark("acme", "C1", "050.0");
        host.seed_history("C1", vec![]);
        host.follow_thread("acme", "C1", "100.0", thread_owner("forge", Some("tester")), "050.0");
        host.mark_thread_participating("acme", "C1", "100.0");
        host.advance_thread_cursor("acme", "C1", "100.0", "600.0");
        host.clear_thread_first_walk("acme", "C1", "100.0");
        // A recent whole read makes the next pass a cheap TAIL read, which is
        // the mode whose page cursor the interval's whole read must ignore.
        host.mark_thread_full_read("acme", "C1", "100.0", std::time::Instant::now());
        // The tail read's pages: the first three are read on this pass and
        // the read is cut, leaving a page cursor.
        host.seed_replies_pages(
            "C1",
            "100.0",
            vec![
                vec![reply("900.0", "100.0", "U8", "newest"), reply("200.0", "100.0", "U8", "old")],
                vec![reply("800.0", "100.0", "U8", "second")],
                vec![reply("700.0", "100.0", "U8", "third")],
                vec![reply("650.0", "100.0", "U8", "fourth")],
                vec![reply("640.0", "100.0", "U8", "fifth")],
            ],
        );
        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the tail read");
        assert_eq!(
            host.reply_resume("acme", "C1", "100.0").expect("the resume mark"),
            Some(reply_mark(REPLY_MARK_TAIL, "3")),
            "premise: the tail read was cut and stored its page cursor",
        );

        // The interval's whole read is due, and the old reply carries an
        // edit - only a read from page one can see it.
        let mut corrected = reply("200.0", "100.0", "U8", "the corrected old reply");
        corrected.edited = Some("1200.0".to_owned());
        host.seed_replies_pages(
            "C1",
            "100.0",
            vec![
                vec![reply("900.0", "100.0", "U8", "newest"), corrected],
                vec![reply("800.0", "100.0", "U8", "second")],
                vec![reply("700.0", "100.0", "U8", "third")],
                vec![reply("650.0", "100.0", "U8", "fourth")],
                vec![reply("640.0", "100.0", "U8", "fifth")],
            ],
        );
        host.age_thread_full_read("acme", "C1", "100.0", Duration::from_secs(601));

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the whole read");

        assert!(
            host.delivered().iter().any(|message| message.text == "the corrected old reply"),
            "the whole read started at page one and found the edit: {:?}",
            host.delivered(),
        );
    }

    /// **An edit stamp never stands in for a reply ts.** The delivery
    /// high-water and the reply cursor were both written from the newest
    /// stamp, which prefers an edit's ts; a reply arriving below that edit
    /// stamp was then filtered out and hidden from the tail read. A later
    /// reply below an earlier edit arrives.
    #[tokio::test]
    async fn a_reply_below_an_earlier_edit_stamp_still_arrives() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        host.set_watermark("acme", "C1", "050.0");
        host.seed_history("C1", vec![]);
        host.follow_thread("acme", "C1", "100.0", thread_owner("forge", Some("tester")), "050.0");
        host.mark_thread_participating("acme", "C1", "100.0");
        let mut corrected = reply("200.0", "100.0", "U8", "an edited reply");
        corrected.edited = Some("900.0".to_owned());
        host.seed_replies(
            "C1",
            "100.0",
            vec![
                parent_with_replies("100.0", 2),
                corrected.clone(),
                reply("300.0", "100.0", "U8", "the second reply"),
            ],
        );
        sweep(&host, &host, "acme").await.expect("the first walk");

        host.seed_replies(
            "C1",
            "100.0",
            vec![
                parent_with_replies("100.0", 3),
                corrected,
                reply("300.0", "100.0", "U8", "the second reply"),
                reply("400.0", "100.0", "U8", "a reply below the edit stamp"),
            ],
        );
        sweep(&host, &host, "acme").await.expect("the cheap tick");

        assert!(
            host.delivered().iter().any(|message| message.ts == "400.0"),
            "the reply below the edit stamp is not filtered: {:?}",
            host.delivered(),
        );
    }

    /// **The whole-read interval is ten minutes.** The edit contract is a
    /// ten-minute whole read; the tests age a stamp by 601 s, so a shortened
    /// interval would still read red-free there. Pin the constant itself.
    #[test]
    fn the_full_thread_read_interval_is_ten_minutes() {
        assert_eq!(
            FULL_THREAD_READ_INTERVAL,
            Duration::from_secs(600),
            "the whole-read interval is the edit contract's ten minutes",
        );
    }

    /// The whole read runs on its own clock: the tick after a whole read is
    /// the cheap one, and only an aged stamp makes the next read whole.
    #[tokio::test]
    async fn the_whole_read_runs_on_its_own_clock_not_every_tick() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        host.set_watermark("acme", "C1", "300.0");
        host.seed_history("C1", vec![]);
        host.seed_replies("C1", "100.0", vec![reply("150.0", "100.0", "U8", "the answer")]);
        host.follow_thread("acme", "C1", "100.0", thread_owner("forge", Some("tester")), "050.0");
        host.mark_thread_participating("acme", "C1", "100.0");

        sweep(&host, &host, "acme").await.expect("the first walk");
        assert!(
            host.replies_oldest().last().expect("a replies call").is_none(),
            "the first walk reads whole: {:?}",
            host.replies_oldest(),
        );

        sweep(&host, &host, "acme").await.expect("the cheap tick");
        assert!(
            host.replies_oldest().last().expect("a replies call").is_some(),
            "the tick after a whole read is the cheap one: {:?}",
            host.replies_oldest(),
        );

        host.age_thread_full_read("acme", "C1", "100.0", Duration::from_secs(601));
        sweep(&host, &host, "acme").await.expect("the aged tick");
        assert!(
            host.replies_oldest().last().expect("a replies call").is_none(),
            "an aged stamp makes the read whole again: {:?}",
            host.replies_oldest(),
        );
    }

    /// The whole-read budget is real: three due threads cost two whole reads
    /// in a sweep, and the skipped one is read whole on the next.
    #[tokio::test]
    async fn the_sweep_reads_at_most_two_threads_whole() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        host.set_watermark("acme", "C1", "300.0");
        host.seed_history("C1", vec![]);
        for (parent, reply_ts) in [("100.0", "150.0"), ("200.0", "250.0"), ("400.0", "450.0")] {
            host.seed_replies("C1", parent, vec![reply(reply_ts, parent, "U8", "the answer")]);
            host.follow_thread(
                "acme",
                "C1",
                parent,
                thread_owner("forge", Some("tester")),
                "050.0",
            );
            host.mark_thread_participating("acme", "C1", parent);
        }
        sweep(&host, &host, "acme").await.expect("the first walks");
        for parent in ["100.0", "200.0", "400.0"] {
            host.age_thread_full_read("acme", "C1", parent, Duration::from_secs(601));
        }

        let before = host.replies_calls();
        sweep(&host, &host, "acme").await.expect("the budgeted sweep");
        let calls = host.replies_oldest();
        let tail = &calls[before..];
        let whole = tail.iter().filter(|oldest| oldest.is_none()).count();
        assert_eq!(
            whole, MAX_FULL_THREAD_READS_PER_SWEEP,
            "the budget caps whole reads per sweep: {tail:?}",
        );

        let before = host.replies_calls();
        sweep(&host, &host, "acme").await.expect("the next sweep");
        let calls = host.replies_oldest();
        let whole = calls[before..].iter().filter(|oldest| oldest.is_none()).count();
        assert_eq!(whole, 1, "the thread the budget skipped is read whole next tick");
    }

    /// The slice is each scope's share of one workspace replies allowance,
    /// scaled to the pass's interval, so two clocks never spend 48 each.
    #[test]
    fn the_thread_slice_is_the_scope_share_scaled_to_the_pass() {
        assert_eq!(
            CONVERSATION_REPLIES_SHARE_PER_MIN + DM_REPLIES_SHARE_PER_MIN,
            REPLIES_BUDGET_PER_MIN,
            "the two scopes together are the one workspace allowance",
        );
        assert_eq!(
            thread_walk_budget(30, SweepScope::Conversations),
            18,
            "a 30 s conversation pass walks 18 threads: 36 a minute",
        );
        assert_eq!(
            thread_walk_budget(5, SweepScope::Conversations),
            3,
            "a 5 s pass walks a sixth as many: the same 36 a minute",
        );
        assert_eq!(
            thread_walk_budget(0, SweepScope::Conversations),
            1,
            "a pass always walks at least one thread",
        );
        assert_eq!(
            thread_walk_budget(150, SweepScope::DirectMessages),
            DM_REPLIES_SHARE_PER_MIN,
            "a 150 s DM pass bursts at most one minute's DM share",
        );
        assert_eq!(
            thread_walk_budget(900, SweepScope::Conversations),
            CONVERSATION_REPLIES_SHARE_PER_MIN,
            "a pass longer than a minute bursts at most one minute's share",
        );
    }

    /// **The shipped clocks' arithmetic, pinned.** The audit's before
    /// numbers (129 histories and 3,588 replies a minute) were measured at
    /// the old 5 s poll; these are what the tree now spends, derived from
    /// its own constants rather than a recorded trace.
    #[test]
    fn the_shipped_clocks_fit_tier_three_per_method() {
        // users.conversations: one shared walk a minute per workspace.
        assert_eq!(60 / CONVERSATION_TTL.as_secs(), 1);

        // conversations.history: the conversation clock's 36 a minute plus
        // the DM class's twelve-call burst every 150 s (4.8 a minute), so
        // about 41.
        assert_eq!(history_budget(5, SweepScope::Conversations), 3);
        assert_eq!(history_budget(5, SweepScope::Conversations) * 12, 36);
        assert_eq!(
            history_budget(DEFAULT_DM_POLL_SECONDS, SweepScope::DirectMessages),
            DM_REPLIES_SHARE_PER_MIN,
        );

        // conversations.replies: the same 36-call share splits between the
        // batch parents and the followed walk; the walk keeps a floor of
        // two, so a 5 s pass leaves the batch one.
        assert_eq!(thread_walk_budget(5, SweepScope::Conversations), 3);
        assert_eq!(thread_walk_floor(3), 2);
        assert_eq!(thread_walk_batch_limit(3), 1);

        // search.messages: mentions every fifteen seconds (four a minute)
        // plus the thread probe every sixty (one).
        assert_eq!(60 / MENTION_POLL_SECONDS + 60 / THREAD_PROBE_SECONDS, 5);

        // The measured 725-thread followed set cycles in about twenty
        // minutes on the walk's share, about thirty when a busy batch leaves
        // it the floor of two.
        assert_eq!(725 / CONVERSATION_REPLIES_SHARE_PER_MIN, 20);
        assert_eq!(725 * 5 / 60 / 2, 30);
    }

    /// The mention overlap moves the comparison floor back by the delivery
    /// memory's span, and keeps the fraction: a cursor compared as a number
    /// would lose the microsecond and silently move the floor.
    #[test]
    fn the_mention_floor_moves_back_300_seconds_and_keeps_the_fraction() {
        assert_eq!(mention_floor("1700001000.545969"), "1700000700.545969");
        assert_eq!(
            mention_floor("200.0"),
            "000.0",
            "a cursor below the overlap floors to its own width, not below it",
        );
        // A test fixture's short cursor keeps its own width, or its floor
        // sorts above a ten-digit hit and drops it as "not newer".
        assert_eq!(mention_floor("1000.545969"), "0700.545969");
        assert!(
            "1700000000.545969" > mention_floor("1000.545969").as_str(),
            "a ten-digit hit must compare newer than a short cursor's floor",
        );
    }

    /// **A thread the user is in is read on its own clock, not every pass.**
    /// Between whole reads the window proof skips a quiet participating
    /// thread the same way it skips any other; the interval's whole read is
    /// the edit contract, and it still runs.
    #[tokio::test]
    async fn a_quiet_participating_thread_costs_no_call_between_whole_reads() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        host.set_watermark("acme", "C1", "300.0");
        host.seed_history("C1", vec![]);
        let parent = parent_with_latest_reply("100.0", 1, "150.0");
        host.seed_replies("C1", "100.0", vec![parent, reply("150.0", "100.0", "U8", "the answer")]);
        host.follow_thread("acme", "C1", "100.0", thread_owner("forge", Some("tester")), "050.0");
        host.mark_thread_participating("acme", "C1", "100.0");
        // The window still shows the parent, at the cursor the first walk
        // leaves: quiet, and inside the whole-read interval.
        host.seed_history("C1", vec![parent_with_latest_reply("100.0", 1, "150.0")]);

        sweep(&host, &host, "acme").await.expect("the first walk");
        let calls = host.replies_calls();
        sweep(&host, &host, "acme").await.expect("a quiet sweep");
        assert_eq!(
            host.replies_calls(),
            calls,
            "the participation exclusion is gone: a quiet thread costs no call",
        );

        host.age_thread_full_read("acme", "C1", "100.0", Duration::from_secs(601));
        sweep(&host, &host, "acme").await.expect("the whole read's sweep");
        assert_eq!(host.replies_calls(), calls + 1, "and the interval's whole read still runs");
        assert_eq!(
            host.replies_oldest().last(),
            Some(&None),
            "the interval's read is whole, so an edit below the newest reply is found",
        );
    }

    /// **A thread the user is not in is tail-read once it has been read
    /// whole.** Its parent can stay in the window for hours, and re-reading
    /// the whole thread every pass is what the audit measured; only the
    /// replies after the cursor are new until the whole-read interval.
    #[tokio::test]
    async fn a_non_participating_thread_is_tail_read_after_its_first_walk() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        host.set_watermark("acme", "C1", "300.0");
        host.seed_history("C1", vec![]);
        let parent = parent_with_latest_reply("100.0", 2, "150.0");
        host.seed_replies(
            "C1",
            "100.0",
            vec![parent.clone(), reply("150.0", "100.0", "U8", "the answer")],
        );
        host.follow_thread("acme", "C1", "100.0", thread_owner("forge", Some("tester")), "050.0");

        sweep(&host, &host, "acme").await.expect("the first walk");
        assert_eq!(
            host.replies_oldest().last(),
            Some(&None),
            "the first walk reads whole: {:?}",
            host.replies_oldest(),
        );
        assert!(
            !host.delivered().iter().any(|message| message.ts == "150.0"),
            "the user is not in the thread, so nothing is delivered: {:?}",
            host.delivered(),
        );

        // The thread moves, and the window says so.
        let moved = parent_with_latest_reply("100.0", 3, "250.0");
        host.seed_history("C1", vec![moved.clone()]);
        host.seed_replies(
            "C1",
            "100.0",
            vec![moved, reply("250.0", "100.0", "U8", "a later answer")],
        );
        sweep(&host, &host, "acme").await.expect("the moved sweep");
        assert!(
            host.replies_oldest().last().expect("a replies call").is_some(),
            "the moved thread is tail-read, not walked whole again: {:?}",
            host.replies_oldest(),
        );
    }

    /// **The followed set is walked as one global list.** The walk used to
    /// run inside each conversation's turn, so a pass whose history slice
    /// ran out before a conversation's turn never walked its threads: a
    /// probe of five conversations with six followed threads each walked
    /// only a fraction of the thirty in twelve passes. The probe here walks
    /// all thirty.
    #[tokio::test]
    async fn the_followed_walk_covers_every_conversation_across_passes() {
        let mut subscriptions = Vec::new();
        for conversation in 1..=5 {
            subscriptions.push(sub_conversation_owned_by(
                "acme",
                "forge",
                Some("tester"),
                &format!("C{conversation}"),
            ));
        }
        let host = FakeHost::with_subscriptions(subscriptions);
        let mut all_parents = Vec::new();
        for conversation in 1..=5 {
            let channel = format!("C{conversation}");
            host.set_watermark("acme", &channel, "050.0");
            host.seed_history(&channel, vec![]);
            for thread in 1..=6 {
                let parent = format!("{conversation}{thread}00.0");
                host.follow_thread(
                    "acme",
                    &channel,
                    &parent,
                    thread_owner("forge", Some("tester")),
                    "050.0",
                );
                host.seed_replies(
                    &channel,
                    &parent,
                    vec![
                        parent_with_replies(&parent, 1),
                        reply(&format!("{conversation}{thread}99.0"), &parent, "U8", "an answer"),
                    ],
                );
                all_parents.push(parent);
            }
        }

        for _ in 0..12 {
            sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
                .await
                .expect("a pass");
        }

        let walked: HashSet<String> = host.replies_parents().into_iter().collect();
        let missing: Vec<&String> =
            all_parents.iter().filter(|parent| !walked.contains(*parent)).collect();
        assert!(
            missing.is_empty(),
            "every followed thread is walked across the passes; missing: {missing:?}",
        );
    }

    /// **A rotated conversation listing does not reorder the walk.** After
    /// an early stop the conversation pass rotates to the conversation mark,
    /// but the thread walk keeps its own sorted `(conversation, parent)`
    /// order: a walk that followed the rotation would compare its resume
    /// mark against an order the rotation changed and skip threads.
    #[tokio::test]
    async fn a_rotated_conversation_listing_does_not_reorder_the_walk() {
        let host = FakeHost::with_subscriptions(
            (1..=4)
                .map(|n| {
                    sub_conversation_owned_by("acme", "forge", Some("tester"), &format!("C{n}"))
                })
                .collect(),
        );
        for conversation in 1..=4 {
            let channel = format!("C{conversation}");
            host.set_watermark("acme", &channel, "050.0");
        }
        // The first two windows reach back (one call each); C3's window does
        // not, so the history slice stops the pass there and the next pass
        // rotates to C3.
        for channel in ["C1", "C2"] {
            host.seed_history(
                channel,
                vec![history_message("200.0", "U9", "news"), history_message("050.0", "U9", "old")],
            );
        }
        host.seed_history("C3", vec![history_message("200.0", "U9", "news")]);
        host.seed_history("C4", vec![history_message("200.0", "U9", "news")]);
        // C1 and C4 hold two followed threads each, so the walk's slice
        // stops inside C4 and leaves a mark there.
        for (channel, parents) in [("C1", ["100.0", "200.0"]), ("C4", ["400.0", "500.0"])] {
            for parent in parents {
                host.follow_thread(
                    "acme",
                    channel,
                    parent,
                    thread_owner("forge", Some("tester")),
                    "050.0",
                );
                host.seed_replies(
                    channel,
                    parent,
                    vec![parent_with_replies(parent, 1), reply("950.0", parent, "U8", "an answer")],
                );
            }
        }

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the first pass");
        let first = host.replies_parents().len();
        assert_eq!(
            host.conversation_mark("conversations").as_deref(),
            Some("C3"),
            "premise: the pass stopped early and the next one rotates to C3",
        );

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the rotated pass");
        assert_eq!(
            &host.replies_parents()[first..],
            ["500.0"],
            "the walk resumes after its mark in the sorted key order, not the rotated visit order",
        );
    }

    /// **The walk iterates conversations in id order.** The listing is
    /// Slack's order plus synthetic entries appended at the end, so an
    /// unsorted walk can read a key before or after its resume mark that
    /// the key comparison orders the other way, and a synthetic low-id
    /// conversation is skipped for the cycle.
    #[tokio::test]
    async fn the_thread_walk_orders_conversations_by_id() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C9",
        )]);
        host.set_watermark("acme", "C9", "050.0");
        host.seed_history("C9", vec![]);
        // C0 is a followed thread's conversation, not a membership entry:
        // it arrives synthetic and appended after C9.
        for (conversation, parent) in [("C9", "200.0"), ("C0", "100.0")] {
            host.follow_thread(
                "acme",
                conversation,
                parent,
                thread_owner("forge", Some("tester")),
                "050.0",
            );
            host.seed_replies(
                conversation,
                parent,
                vec![parent_with_replies(parent, 1), reply("500.0", parent, "U8", "an answer")],
            );
        }

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the pass");

        assert_eq!(
            host.replies_parents(),
            vec!["100.0", "200.0"],
            "the C0 thread is walked before C9's, whatever order the listing arrived in",
        );
    }

    /// **The thread walk is sliced and resumes AFTER where it stopped.**
    /// With more followed threads than a pass's replies allowance, the pass
    /// walks the first slice and marks the last thread it walked; the next
    /// pass starts after that thread - resuming ON it re-walked the one
    /// thread the previous slice finished and, with a one-thread floor,
    /// never advanced. The pass that reaches the end clears the mark.
    #[tokio::test]
    async fn the_thread_walk_slices_and_resumes_after_where_it_stopped() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        host.set_watermark("acme", "C1", "050.0");
        for parent in ["100.0", "200.0", "300.0", "400.0", "500.0", "600.0"] {
            host.follow_thread(
                "acme",
                "C1",
                parent,
                thread_owner("forge", Some("tester")),
                "050.0",
            );
        }

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the first slice");
        assert_eq!(
            host.replies_parents(),
            vec!["100.0", "200.0", "300.0"],
            "the pass spends the conversation share's slice and stops",
        );
        assert_eq!(
            host.thread_mark("conversations"),
            Some(("C1".to_owned(), "300.0".to_owned())),
            "the mark names the last thread walked",
        );

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the second slice");
        assert_eq!(
            host.replies_parents()[3..],
            ["400.0", "500.0", "600.0"],
            "the next pass starts after its mark - the marked thread is not re-walked - and \
             reaches the end",
        );
        assert_eq!(
            host.thread_mark("conversations"),
            None,
            "a pass that reached the end clears the mark: the next cycle starts at the head",
        );
        let calls = host.replies_parents().len();

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the new cycle");
        assert_eq!(
            host.replies_parents()[calls..],
            ["100.0", "200.0", "300.0"],
            "the cycle restarts at the head of the set",
        );
    }

    /// **The history slice paces the default clock.** One window read per
    /// in-scope conversation per pass at 5 s is 129 calls a minute on
    /// Subspace; the slice spends three a pass and resumes at the fourth, so
    /// the default install is inside Tier 3 too, not only the 30 s config.
    #[tokio::test]
    async fn the_history_slice_paces_the_default_clock_and_resumes() {
        let host = FakeHost::with_subscriptions(
            (1..=5).map(|n| sub_channel("acme", &format!("C{n}"), SlackWatchMode::All)).collect(),
        );
        for n in 1..=5 {
            let channel = format!("C{n}");
            host.set_watermark("acme", &channel, "050.0");
            // The window reaches back over the cursor, so each conversation
            // is its window read alone - one call - which is the common tick.
            host.seed_history(
                &channel,
                vec![history_message("200.0", "U9", "news"), history_message("050.0", "U9", "old")],
            );
        }

        let outcome =
            sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
                .await
                .expect("the pass");

        assert_eq!(host.history_calls(), 3, "three conversations a pass: 36 a minute at 5 s");
        assert_eq!(
            host.conversation_mark("conversations").as_deref(),
            Some("C4"),
            "the pass stops at the first conversation its slice could not read",
        );
        assert_eq!(outcome.rate_limited, None, "a slice deferral is not a throttle");
    }

    /// **A failed history call is a spent call.** An error episode must not
    /// make every pass try the whole listing: the slice fires on failures,
    /// the pass stops where it could not read, and the warn names the
    /// episode once then repeats at debug.
    #[tokio::test]
    async fn a_failed_history_read_spends_the_slice_and_warns_once() {
        let host = FakeHost::with_subscriptions(
            (1..=5).map(|n| sub_channel("acme", &format!("C{n}"), SlackWatchMode::All)).collect(),
        );
        for n in 1..=5 {
            let channel = format!("C{n}");
            host.set_watermark("acme", &channel, "050.0");
            host.fail_history_with(
                &channel,
                SlackError::Api {
                    method: "conversations.history".to_owned(),
                    error: "internal_error".to_owned(),
                    needed: None,
                },
            );
        }

        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        let outcome =
            sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
                .await
                .expect("the pass");

        assert_eq!(host.history_calls(), 3, "the slice fires on failures: three, not five");
        assert_eq!(
            host.conversation_mark("conversations").as_deref(),
            Some("C4"),
            "the pass stops at the first conversation it could not read",
        );
        assert_eq!(outcome.rate_limited, None, "a non-429 failure is not a throttle");
        let log = String::from_utf8_lossy(&capture.0.lock().expect("lock")).into_owned();
        let level_lines = |level: &str| {
            log.lines()
                .filter(|line| line.contains(level) && line.contains("slack_window_read_failed"))
                .count()
        };
        assert_eq!(level_lines("WARN"), 1, "one warn across the episode: {log}");
        assert_eq!(level_lines("DEBUG"), 2, "the repeats are reported at debug: {log}");
    }

    /// **A failed replies call is a spent call.** An error episode must not
    /// walk the whole followed set in one pass: the slice fires on failures,
    /// and the warn names the episode once then repeats at debug.
    #[tokio::test]
    async fn a_failed_replies_read_spends_the_slice_and_warns_once() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        host.set_watermark("acme", "C1", "300.0");
        host.seed_history("C1", vec![]);
        for parent in ["100.0", "200.0", "300.0", "400.0", "500.0"] {
            host.follow_thread(
                "acme",
                "C1",
                parent,
                thread_owner("forge", Some("tester")),
                "1700000000.000000",
            );
        }
        host.fail_replies_with(
            "C1",
            SlackError::Api {
                method: "conversations.replies".to_owned(),
                error: "internal_error".to_owned(),
                needed: None,
            },
        );

        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the pass");

        assert_eq!(host.replies_calls(), 3, "the slice fires on failures: three, not five");
        let log = String::from_utf8_lossy(&capture.0.lock().expect("lock")).into_owned();
        let level_lines = |level: &str| {
            log.lines()
                .filter(|line| line.contains(level) && line.contains("slack_thread_walk_failed"))
                .count()
        };
        assert_eq!(level_lines("WARN"), 1, "one warn across the episode: {log}");
        assert_eq!(level_lines("DEBUG"), 2, "the repeats are reported at debug: {log}");
    }

    /// **A failing store cursor read must not walk the whole followed set.**
    /// The arm continues before the loop's slice check, so it fires the slice
    /// itself: five threads produce the slice's three reports, not five.
    #[tokio::test]
    async fn a_failing_cursor_read_stops_the_walk_at_the_slice() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        host.set_watermark("acme", "C1", "300.0");
        host.seed_history("C1", vec![]);
        for parent in ["100.0", "200.0", "300.0", "400.0", "500.0"] {
            host.follow_thread(
                "acme",
                "C1",
                parent,
                thread_owner("forge", Some("tester")),
                "1700000000.000000",
            );
        }
        host.fail_thread_watermark_reads();

        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the pass");

        assert_eq!(host.replies_calls(), 0, "no API call was ever attempted");
        let log = String::from_utf8_lossy(&capture.0.lock().expect("lock")).into_owned();
        let level_lines = |level: &str| {
            log.lines()
                .filter(|line| {
                    line.contains(level) && line.contains("slack_thread_cursor_read_failed")
                })
                .count()
        };
        assert_eq!(level_lines("WARN"), 1, "one warn across the episode: {log}");
        assert_eq!(level_lines("DEBUG"), 2, "the slice's repeats, not five: {log}");
    }

    /// **A cursor-read failure advances the walk's mark and defers the
    /// pass.** Without the mark the next pass restarts at the head and
    /// re-reports the same threads, starving the ones behind them; the
    /// budget line must say the slice deferred.
    #[tokio::test]
    async fn a_failing_cursor_read_advances_the_walk_past_it() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        host.set_watermark("acme", "C1", "300.0");
        host.seed_history("C1", vec![]);
        for parent in ["100.0", "200.0", "300.0", "400.0", "500.0"] {
            host.follow_thread(
                "acme",
                "C1",
                parent,
                thread_owner("forge", Some("tester")),
                "1700000000.000000",
            );
        }
        host.fail_thread_watermark_reads();

        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the first pass");
        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the resumed pass");

        let log = String::from_utf8_lossy(&capture.0.lock().expect("lock")).into_owned();
        for parent in ["100.0", "200.0", "300.0", "400.0", "500.0"] {
            let reported = log
                .lines()
                .filter(|line| {
                    line.contains("slack_thread_cursor_read_failed")
                        && line.contains(&format!("parent={parent}"))
                })
                .count();
            assert_eq!(
                reported, 1,
                "the thread at {parent} is reported once across both passes: {log}",
            );
        }
        let budget_lines: Vec<&str> =
            log.lines().filter(|line| line.contains("slack_sweep_budget")).collect();
        assert!(
            budget_lines.iter().any(|line| line.contains("thread_slice_deferred=true")),
            "the sliced pass names its deferral: {budget_lines:?}",
        );
    }

    /// **Each API arm's marker kind is its own.** The sweep's store-mark
    /// reads consume "history-read" and "thread-read" first; the window,
    /// cursor-walk and batch-replies arms must still warn in the same pass.
    #[tokio::test]
    async fn the_api_marker_kinds_do_not_collide_with_the_store_marks() {
        let host = FakeHost::with_subscriptions(vec![
            sub_channel("acme", "C1", SlackWatchMode::All),
            sub_channel("acme", "C2", SlackWatchMode::All),
            sub_channel("acme", "C3", SlackWatchMode::All),
            sub_channel("acme", "C4", SlackWatchMode::All),
        ]);
        // Every sweep mark read fails first, consuming the store-mark kinds.
        host.fail_sweep_marks();
        // C1: the window lands and needs a walk, so the page-cursor read
        // runs and consumes "history-read" at debug (calls 0-2).
        host.set_watermark("acme", "C1", "500.0");
        host.seed_history_pages(
            "C1",
            vec![
                vec![history_message("600.0", "U9", "newest")],
                vec![history_message("550.0", "U9", "behind it")],
            ],
        );
        // C2: the window read fails (call 3).
        host.set_watermark("acme", "C2", "500.0");
        host.fail_history_with(
            "C2",
            SlackError::Api {
                method: "conversations.history".to_owned(),
                error: "internal_error".to_owned(),
                needed: None,
            },
        );
        // C3: the window lands (call 4), the cursor walk's first page fails
        // (call 5).
        host.set_watermark("acme", "C3", "500.0");
        host.seed_history_pages(
            "C3",
            vec![
                vec![history_message("600.0", "U9", "newest")],
                vec![history_message("550.0", "U9", "behind it")],
            ],
        );
        host.fail_history_call_at(5);
        // C4: a parent in the page, so the batch replies read fails.
        host.set_watermark("acme", "C4", "050.0");
        host.seed_history("C4", vec![parent_with_replies("100.0", 2)]);
        host.fail_replies_with(
            "C4",
            SlackError::Api {
                method: "conversations.replies".to_owned(),
                error: "internal_error".to_owned(),
                needed: None,
            },
        );

        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        // A 30 s clock: the history slice admits all four conversations.
        sweep_scope(&host, &host, "acme", SweepScope::Conversations, 30).await.expect("the pass");

        let log = String::from_utf8_lossy(&capture.0.lock().expect("lock")).into_owned();
        for event in [
            "slack_window_read_failed",
            "slack_cursor_read_failed",
            "slack_batch_replies_read_failed",
        ] {
            assert!(
                log.lines().any(|line| line.contains("WARN") && line.contains(event)),
                "the {event} WARN survives the store-mark reads: {log}",
            );
        }
    }

    /// **A failed batch replies call is a spent call too.** The batch's
    /// share of the slice covers failures, or an error episode reads every
    /// parent in the page.
    #[tokio::test]
    async fn a_failed_batch_replies_read_spends_its_share() {
        let host =
            FakeHost::with_subscriptions(vec![sub_channel("acme", "C1", SlackWatchMode::All)]);
        host.set_watermark("acme", "C1", "050.0");
        // Five parents with replies, all in one history page: without the
        // charge the batch would fetch every one of them.
        let parents: Vec<SlackHistoryMessage> =
            (1..=5).map(|n| parent_with_replies(&format!("{}.0", 100 * n), 2)).collect();
        host.seed_history("C1", parents);
        host.fail_replies_with(
            "C1",
            SlackError::Api {
                method: "conversations.replies".to_owned(),
                error: "internal_error".to_owned(),
                needed: None,
            },
        );

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the pass");

        assert_eq!(
            host.replies_calls(),
            3,
            "the shared slice bounds the whole pass: one batch attempt, then the walk's two; \
             without the charges every parent is tried",
        );
    }

    /// **A failed page still spends the pages before it.** A page-2 5xx on a
    /// backlog walk spends two calls; charging only the failed attempt lets
    /// the three-call slice admit several times its allowance.
    #[tokio::test]
    async fn a_page_two_failure_charges_the_pages_it_spent() {
        let host = FakeHost::with_subscriptions(vec![
            sub_channel("acme", "C1", SlackWatchMode::All),
            sub_channel("acme", "C2", SlackWatchMode::All),
        ]);
        host.set_watermark("acme", "C1", "500.0");
        // The window returns the newest page; the cursor walk pages behind
        // it. Its first page (call 1) lands, its second (call 2) fails.
        host.seed_history_pages(
            "C1",
            vec![
                vec![history_message("600.0", "U9", "newest")],
                vec![history_message("550.0", "U9", "behind it")],
                vec![history_message("450.0", "U9", "oldest")],
            ],
        );
        host.fail_history_call_at(2);
        host.set_watermark("acme", "C2", "050.0");
        host.seed_history(
            "C2",
            vec![history_message("200.0", "U9", "news"), history_message("050.0", "U9", "old")],
        );

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the pass");

        assert_eq!(
            host.history_calls(),
            3,
            "window plus the walk's two pages, the failed one included",
        );
        assert_eq!(
            host.conversation_mark("conversations").as_deref(),
            Some("C2"),
            "with the spent pages charged, the slice is spent and C2 waits",
        );
    }

    /// **The mid-read 429 charges the pages it spent plus the failed
    /// request.** A 429'd attempt is a call Slack counted, so the budget
    /// line says three - window, page, 429 - and the pass stops there.
    #[tokio::test]
    async fn a_mid_read_429_charges_the_pages_and_the_attempt() {
        let host = FakeHost::with_subscriptions(vec![
            sub_channel("acme", "C1", SlackWatchMode::All),
            sub_channel("acme", "C2", SlackWatchMode::All),
        ]);
        host.set_watermark("acme", "C1", "500.0");
        // The window lands, the walk's first page lands, its second is 429.
        host.seed_history_pages(
            "C1",
            vec![
                vec![history_message("600.0", "U9", "newest")],
                vec![history_message("550.0", "U9", "behind it")],
                vec![history_message("450.0", "U9", "oldest")],
            ],
        );
        host.rate_limit_history_at(2);
        // A readable conversation behind it: without the 429's stop the
        // slice check would move the mark here instead of holding it at C1.
        host.set_watermark("acme", "C2", "050.0");
        host.seed_history(
            "C2",
            vec![history_message("200.0", "U9", "news"), history_message("050.0", "U9", "old")],
        );

        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        let outcome =
            sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
                .await
                .expect("a 429 is not an error");

        assert_eq!(
            outcome.rate_limited,
            Some(Duration::from_secs(1)),
            "the throttle reaches the pump",
        );
        assert_eq!(host.history_calls(), 3, "the 429 is the third call");
        assert_eq!(
            host.conversation_mark("conversations").as_deref(),
            Some("C1"),
            "the 429's own stop holds the mark at C1, not the slice check at C2",
        );
        let log = String::from_utf8_lossy(&capture.0.lock().expect("lock")).into_owned();
        let budget = log
            .lines()
            .find(|line| line.contains("slack_sweep_budget"))
            .unwrap_or_else(|| panic!("the budget line is emitted: {log}"));
        assert!(
            budget.contains("conversations_history=3"),
            "the pages and the 429 are charged: {budget}",
        );
    }

    /// **The window read's own 429 is a charged call.** The pass stops at
    /// the conversation - a 429 is a report, not an error - but the attempt
    /// is a call Slack counted, so the slice and the budget record carry it
    /// as the cursor walk's and the replies arms' failures already do.
    /// Without the charge a throttled pass under-reports its history calls
    /// and the record reads as a pass that spent nothing.
    #[tokio::test]
    async fn a_window_read_429_charges_its_attempt() {
        let host = FakeHost::with_subscriptions(vec![
            sub_channel("acme", "C1", SlackWatchMode::All),
            sub_channel("acme", "C2", SlackWatchMode::All),
        ]);
        host.set_watermark("acme", "C1", "050.0");
        host.seed_history("C1", vec![history_message("200.0", "U9", "news")]);
        host.set_watermark("acme", "C2", "050.0");
        host.seed_history("C2", vec![history_message("200.0", "U9", "news")]);
        // The pass's first history call is C1's window, and it 429s.
        host.rate_limit_history_at(0);

        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        let outcome =
            sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
                .await
                .expect("a 429 is not an error");

        assert_eq!(
            outcome.rate_limited,
            Some(Duration::from_secs(1)),
            "the throttle reaches the pump",
        );
        assert_eq!(host.history_calls(), 1, "the throttled window is the only call");
        assert_eq!(
            host.conversation_mark("conversations").as_deref(),
            Some("C1"),
            "the pass stops at the conversation whose window 429'd",
        );
        let log = String::from_utf8_lossy(&capture.0.lock().expect("lock")).into_owned();
        let budget = log
            .lines()
            .find(|line| line.contains("slack_sweep_budget"))
            .unwrap_or_else(|| panic!("the budget line is emitted: {log}"));
        assert!(
            budget.contains("conversations_history=1"),
            "the throttled attempt is charged: {budget}",
        );
    }

    /// **The fake's cursor write is monotonic too, as the host's is.** A
    /// newer ts then an older one: the row keeps the newer, so a test
    /// relying on the fake cannot pass a backwards write production would
    /// refuse.
    #[test]
    fn the_fake_thread_cursor_never_moves_backwards() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        let owner = thread_owner("forge", Some("tester"));
        host.follow_thread("acme", "C1", "100.0", owner.clone(), "100.000000");
        let generation = host
            .thread_generation("acme", "C1", "100.0")
            .expect("read")
            .expect("the row the follow created");
        let destinations = vec![owner];

        host.set_thread_watermark("acme", "C1", "100.0", "300.0", generation, &destinations);
        host.set_thread_watermark("acme", "C1", "100.0", "200.0", generation, &destinations);

        assert_eq!(
            host.thread_watermark("acme", "C1", "100.0").expect("read"),
            Some("300.0".to_owned()),
            "a stale write does not roll the fake's cursor back",
        );
    }

    /// **The trait doc and the production cursor write state the same
    /// relation.** The trait doc's parenthetical on the capped-high-water
    /// case inverted its own antecedent once, against `subsystem.rs`'s
    /// comment on the production write; the drift survived because nothing
    /// read the two sentences together. The sentence both carry is the
    /// relation a reword has to move in both files, so this test reddens on
    /// the drift instead of the review round.
    #[test]
    fn the_thread_watermark_doc_states_the_production_relation() {
        const RELATION: &str = "an earlier walk when its record is below them";
        // **The window is a count of LINES, not bytes.** An offset computed
        // from a character index can land inside a multi-byte character and
        // panic on a slice, which a doc-only edit is exactly the kind to
        // provoke.
        let window = |source: &str, anchor: &str, after: bool| {
            let lines: Vec<&str> = source.lines().collect();
            let at = lines
                .iter()
                .position(|line| line.contains(anchor))
                .unwrap_or_else(|| panic!("the declaration {anchor} is present"));
            let (start, end) = if after {
                (at, at.saturating_add(160).min(lines.len()))
            } else {
                (at.saturating_sub(60), at)
            };
            lines[start..end].join("\n")
        };
        // The window is the doc block above the declaration (and, for the
        // production write, the body below it), never the whole file: the
        // literal above would otherwise satisfy the search from this test's
        // own text.
        let doc = window(include_str!("slack.rs"), "fn set_thread_watermark(", false);
        let production =
            window(include_str!("slack/subsystem.rs"), "pub fn set_slack_thread_watermark(", true);
        // The sentence is wrapped across source lines, so the comment
        // markers and the wrapping are stripped before the comparison.
        let sentence = |source: &str| {
            source
                .replace("///", " ")
                .replace("//", " ")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        };
        assert!(
            sentence(&doc).contains(RELATION),
            "the trait doc's capped-high-water parenthetical states the relation to the earlier \
             walk",
        );
        assert!(
            sentence(&production).contains(RELATION),
            "the production cursor write states the same relation, or the two have drifted",
        );
    }

    /// **The batch replies warn names its episode once.** Two failing
    /// parents inside the batch's share must produce one warn and one debug
    /// repeat, not a line per parent.
    #[tokio::test]
    async fn the_batch_replies_warn_is_named_once_per_episode() {
        let host =
            FakeHost::with_subscriptions(vec![sub_channel("acme", "C1", SlackWatchMode::All)]);
        host.set_watermark("acme", "C1", "050.0");
        let parents: Vec<SlackHistoryMessage> =
            (1..=2).map(|n| parent_with_replies(&format!("{}.0", 100 * n), 2)).collect();
        host.seed_history("C1", parents);
        host.fail_replies_with(
            "C1",
            SlackError::Api {
                method: "conversations.replies".to_owned(),
                error: "internal_error".to_owned(),
                needed: None,
            },
        );

        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        // A 7 s clock: the batch's share admits both parents this pass.
        sweep_scope(&host, &host, "acme", SweepScope::Conversations, 7).await.expect("the pass");

        let log = String::from_utf8_lossy(&capture.0.lock().expect("lock")).into_owned();
        let level_lines = |level: &str| {
            log.lines()
                .filter(|line| {
                    line.contains(level) && line.contains("slack_batch_replies_read_failed")
                })
                .count()
        };
        assert_eq!(level_lines("WARN"), 1, "one warn across the episode: {log}");
        assert_eq!(level_lines("DEBUG"), 1, "and one repeat at debug: {log}");
    }

    /// **A boot-time marker read must not consume the Slack failure's warn.**
    /// The store marks and the API arms are different failures; a shared
    /// kind demoted the episode's only WARN to debug for the process
    /// lifetime.
    #[tokio::test]
    async fn a_failed_marker_read_does_not_demote_the_slack_warn() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        host.set_watermark("acme", "C1", "300.0");
        host.seed_history("C1", vec![]);
        host.follow_thread(
            "acme",
            "C1",
            "100.0",
            thread_owner("forge", Some("tester")),
            "1700000000.000000",
        );
        // Every sweep mark read fails first, then the walk's replies read
        // fails: two different failures that must each keep their own line.
        host.fail_sweep_marks();
        host.fail_replies_with(
            "C1",
            SlackError::Api {
                method: "conversations.replies".to_owned(),
                error: "internal_error".to_owned(),
                needed: None,
            },
        );

        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the pass");

        let log = String::from_utf8_lossy(&capture.0.lock().expect("lock")).into_owned();
        let warns = log
            .lines()
            .filter(|line| line.contains("WARN") && line.contains("slack_thread_walk_failed"))
            .count();
        assert_eq!(warns, 1, "the Slack failure's warn is not consumed by the marker read: {log}");
    }

    /// **A failed cursor-walk call charges the history slice.** That walk is
    /// a `conversations.history` call, and a failure that spends nothing
    /// lets a persistent error read every conversation twice over.
    #[tokio::test]
    async fn a_failed_cursor_walk_charges_the_history_slice() {
        let host = FakeHost::with_subscriptions(vec![
            sub_channel("acme", "C1", SlackWatchMode::All),
            sub_channel("acme", "C2", SlackWatchMode::All),
            sub_channel("acme", "C3", SlackWatchMode::All),
        ]);
        host.set_watermark("acme", "C1", "500.0");
        // The window returns the newest page, so the cursor walk runs.
        host.seed_history_pages(
            "C1",
            vec![
                vec![history_message("600.0", "U9", "newest")],
                vec![history_message("550.0", "U9", "behind it")],
            ],
        );
        // The window read lands; the cursor walk's first page fails.
        host.fail_history_call_at(1);
        for channel in ["C2", "C3"] {
            host.set_watermark("acme", channel, "050.0");
            host.seed_history(
                channel,
                vec![history_message("200.0", "U9", "news"), history_message("050.0", "U9", "old")],
            );
        }

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the pass");

        assert_eq!(
            host.history_calls(),
            3,
            "C1's window and failed walk, then C2's window; C3 waits behind the spent slice",
        );
        assert_eq!(
            host.conversation_mark("conversations").as_deref(),
            Some("C3"),
            "and the pass stops where the slice ran out",
        );
    }

    /// **A history backlog wider than the slice progresses instead of
    /// restarting.** The walk pages newest-first; when the slice runs out it
    /// delivers what it read, persists the page cursor and holds the
    /// conversation cursor, and the next pass reads the pages behind it. A
    /// walk that restarted at page one every pass would re-read the same
    /// leading page forever and never reach the older messages.
    #[tokio::test]
    async fn a_history_backlog_wider_than_the_slice_resumes_at_its_page() {
        let host =
            FakeHost::with_subscriptions(vec![sub_channel("acme", "C1", SlackWatchMode::All)]);
        host.set_watermark("acme", "C1", "100.0");
        // Four pages, newest first, all newer than the cursor. The window
        // read returns the newest page only, which does not reach back, so
        // the cursor walk is the one that reads the backlog.
        host.seed_history_pages(
            "C1",
            vec![
                vec![history_message("500.0", "U9", "newest")],
                vec![history_message("400.0", "U9", "second")],
                vec![history_message("300.0", "U9", "third")],
                vec![history_message("200.0", "U9", "oldest of the backlog")],
            ],
        );

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the first slice");

        let delivered: Vec<String> =
            host.delivered().into_iter().map(|message| message.text).collect();
        assert!(
            !delivered.contains(&"oldest of the backlog".to_owned()),
            "the slice stopped before the last page: {delivered:?}",
        );
        // The window read spends one of the three-call slice, so the cursor
        // walk gets two pages and resumes at the third.
        assert_eq!(
            host.history_resume("acme", "C1").expect("the resume mark"),
            Some("2".to_owned()),
            "the pass persisted the page it could not reach",
        );
        assert_eq!(
            host.watermark("acme", "C1").expect("watermark"),
            Some("100.0".to_owned()),
            "the cursor holds: advancing it would skip the unfetched older pages",
        );

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the resumed pass");

        let delivered: Vec<String> =
            host.delivered().into_iter().map(|message| message.text).collect();
        assert!(
            delivered.contains(&"oldest of the backlog".to_owned()),
            "the resumed pass reads the pages behind the first slice: {delivered:?}",
        );
        assert_eq!(
            host.history_resume("acme", "C1").expect("the resume mark"),
            None,
            "a completed walk clears its page cursor",
        );
    }

    /// **The window read cannot take the slice one call past its bound.**
    /// The allowance had a `.max(1)`, so a conversation whose window read
    /// spent the last unit still got a cursor-walk call beyond the slice.
    #[tokio::test]
    async fn the_history_slice_is_not_exceeded_by_a_window_read() {
        let host = FakeHost::with_subscriptions(
            (1..=3).map(|n| sub_channel("acme", &format!("C{n}"), SlackWatchMode::All)).collect(),
        );
        for n in 1..=3 {
            let channel = format!("C{n}");
            host.set_watermark("acme", &channel, "050.0");
        }
        // C1 and C2's window reaches back past the cursor, so each costs one
        // call and no cursor walk. C3's window does not, so it wants the
        // cursor walk - and the slice is already spent.
        for channel in ["C1", "C2"] {
            host.seed_history(
                channel,
                vec![history_message("200.0", "U9", "news"), history_message("050.0", "U9", "old")],
            );
        }
        host.seed_history("C3", vec![history_message("200.0", "U9", "news")]);

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the pass");

        assert_eq!(
            host.history_calls(),
            3,
            "three calls: two window reads and C3's - no cursor walk past the slice",
        );
        assert_eq!(
            host.conversation_mark("conversations").as_deref(),
            Some("C3"),
            "the pass stops at the conversation whose cursor walk the slice could not fund",
        );
    }

    /// **A backlog needing three resumed passes advances every pass.** The
    /// clear used to run whenever a stored cursor existed, so a resumed
    /// incomplete walk wrote its next cursor and deleted it in the same
    /// pass: the walk oscillated at its first pages forever and the
    /// conversations behind it were never swept.
    #[tokio::test]
    async fn a_six_page_backlog_advances_across_three_resumed_passes() {
        let host =
            FakeHost::with_subscriptions(vec![sub_channel("acme", "C1", SlackWatchMode::All)]);
        host.set_watermark("acme", "C1", "050.0");
        // Six pages, newest first. The window read returns the newest page
        // and spends one of the three-call slice; each cursor walk then gets
        // two pages.
        host.seed_history_pages(
            "C1",
            (0..6)
                .map(|n| vec![history_message(&format!("{}.0", 600 - n * 100), "U9", "page")])
                .collect(),
        );

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the first pass");
        assert_eq!(
            host.history_resume("acme", "C1").expect("the resume mark"),
            Some("2".to_owned()),
            "the first pass resumes at the third page",
        );

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the second pass");
        assert_eq!(
            host.history_resume("acme", "C1").expect("the resume mark"),
            Some("4".to_owned()),
            "the resumed pass advances beyond the cursor it just wrote",
        );

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the third pass");
        assert_eq!(
            host.history_resume("acme", "C1").expect("the resume mark"),
            None,
            "the last pass completes the backlog and clears the cursor",
        );
        let delivered: Vec<String> =
            host.delivered().into_iter().map(|message| message.ts).collect();
        assert!(
            delivered.contains(&"100.0".to_owned()),
            "the oldest page's message was delivered by the end: {delivered:?}",
        );
    }

    /// **A thread wider than the slice resumes its reply read at a page.**
    /// The read used to restart at page one every pass, so a thread with
    /// more pages than the slice never completed and the walk broke on it
    /// every pass, starving every thread behind it. The partial read's page
    /// cursor is persisted, and the next pass reads the pages behind it.
    #[tokio::test]
    async fn a_long_thread_resumes_its_reply_read_across_passes() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        host.set_watermark("acme", "C1", "050.0");
        host.seed_history("C1", vec![]);
        host.follow_thread("acme", "C1", "100.0", thread_owner("forge", Some("tester")), "050.0");
        host.mark_thread_participating("acme", "C1", "100.0");
        host.seed_replies_pages(
            "C1",
            "100.0",
            vec![
                vec![parent_with_replies("100.0", 5), reply("200.0", "100.0", "U8", "one")],
                vec![reply("300.0", "100.0", "U8", "two")],
                vec![reply("400.0", "100.0", "U8", "three")],
                vec![reply("500.0", "100.0", "U8", "four")],
                vec![reply("600.0", "100.0", "U8", "five")],
            ],
        );

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the first pass");
        assert_eq!(
            host.reply_resume("acme", "C1", "100.0").expect("the resume mark"),
            Some(reply_mark(REPLY_MARK_WHOLE, "3")),
            "the pass persisted the reply page it could not reach",
        );
        assert!(
            host.delivered().iter().any(|message| message.ts == "200.0"),
            "the pages the slice did read are handed over: {:?}",
            host.delivered(),
        );
        assert_eq!(
            host.thread_cursor("acme", "C1", "100.0").as_deref(),
            Some("050.0"),
            "and the delivery cursor holds below the pages it did not read",
        );
        assert!(
            !host.delivered().iter().any(|message| message.ts == "600.0"),
            "the slice stopped inside the thread: {:?}",
            host.delivered(),
        );

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the resumed pass");
        assert!(
            host.delivered().iter().any(|message| message.ts == "600.0"),
            "the resumed pass reads the pages behind the first slice: {:?}",
            host.delivered(),
        );
        assert_eq!(
            host.reply_resume("acme", "C1", "100.0").expect("the resume mark"),
            None,
            "a completed reply read clears its page cursor",
        );
    }

    /// **A completed backlog's page cursor is cleared only after the
    /// hand-off.** Clearing it before the batch was delivered left a failed
    /// delivery with no cursor to resume at; the retry must keep resuming
    /// until the pages reach every destination.
    #[tokio::test]
    async fn a_completed_backlog_keeps_its_page_cursor_until_the_hand_off() {
        let host =
            FakeHost::with_subscriptions(vec![sub_channel("acme", "C1", SlackWatchMode::All)]);
        host.set_watermark("acme", "C1", "050.0");
        host.seed_history_pages(
            "C1",
            vec![
                vec![history_message("500.0", "U9", "newest")],
                vec![history_message("400.0", "U9", "second")],
                vec![history_message("300.0", "U9", "third")],
                vec![history_message("200.0", "U9", "oldest")],
            ],
        );

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the first pass");
        assert_eq!(
            host.history_resume("acme", "C1").expect("the resume mark"),
            Some("2".to_owned()),
        );
        // The resumed pass completes the backlog but its hand-off fails.
        host.fail_delivery_at(1);
        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the failing completion");
        assert_eq!(
            host.history_resume("acme", "C1").expect("the resume mark"),
            Some("2".to_owned()),
            "a failed hand-off keeps the cursor for the retry",
        );

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the retry");
        assert_eq!(
            host.history_resume("acme", "C1").expect("the resume mark"),
            None,
            "the retry's successful completion clears it",
        );
    }

    /// **A completed backlog advances to the newest message READ, not the
    /// last page's.** An earlier pass delivered the newest of the backlog
    /// while the cursor held; the resumed pass's batch holds only the older
    /// pages it read, so advancing to that batch's maximum left the newest
    /// below the cursor and the next pass re-read and re-delivered it.
    #[tokio::test]
    async fn a_completed_backlog_advances_to_the_newest_message_read() {
        let host =
            FakeHost::with_subscriptions(vec![sub_channel("acme", "C1", SlackWatchMode::All)]);
        host.set_watermark("acme", "C1", "050.0");
        host.seed_history_pages(
            "C1",
            vec![
                vec![history_message("500.0", "U9", "newest")],
                vec![history_message("400.0", "U9", "second")],
                vec![history_message("300.0", "U9", "third")],
                vec![history_message("200.0", "U9", "oldest")],
            ],
        );

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the first pass");
        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the resumed pass");

        assert_eq!(
            host.watermark("acme", "C1").expect("watermark"),
            Some("500.0".to_owned()),
            "the advance names the newest message read across the whole backlog",
        );
    }

    /// **A failed hand-off does not advance the history page cursor.** The
    /// cursor was persisted before the delivery outcome was known, so a
    /// batch that failed to reach a destination still moved the next pass
    /// past those messages. The cursor now follows the hand-off: a failure
    /// clears it and the retry re-reads from the first page.
    #[tokio::test]
    async fn a_failed_history_hand_off_does_not_advance_the_page_cursor() {
        let host =
            FakeHost::with_subscriptions(vec![sub_channel("acme", "C1", SlackWatchMode::All)]);
        host.set_watermark("acme", "C1", "050.0");
        host.seed_history_pages(
            "C1",
            vec![
                vec![history_message("500.0", "U9", "newest")],
                vec![history_message("400.0", "U9", "second")],
                vec![history_message("300.0", "U9", "third")],
                vec![history_message("200.0", "U9", "oldest")],
            ],
        );
        host.fail_delivery_at(0);

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the failing pass");
        assert_eq!(
            host.history_resume("acme", "C1").expect("the resume mark"),
            None,
            "a failed hand-off leaves no page cursor to resume past its messages",
        );

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the retry");
        let delivered: Vec<String> =
            host.delivered().into_iter().map(|message| message.ts).collect();
        assert!(
            delivered.contains(&"500.0".to_owned()),
            "the retry re-reads and delivers the messages the failure held: {delivered:?}",
        );
    }

    /// **A reply in a thread the slice cut out arrives on the resumed
    /// pass.** A thread past the slice is not walked at all on that pass;
    /// its cursor holds, and the resumed pass reads it whole and delivers
    /// what it holds.
    #[tokio::test]
    async fn a_reply_in_a_sliced_out_thread_arrives_on_the_resumed_pass() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        host.set_watermark("acme", "C1", "050.0");
        host.seed_history("C1", vec![]);
        // Distinct ts per thread: a Slack ts identifies one message, and the
        // destination memory keys on it, so a shared fixture ts would read
        // as the same message in every thread.
        for (parent, own, answer) in [
            ("100.0", "110.1", "150.0"),
            ("200.0", "210.1", "250.0"),
            ("300.0", "310.1", "350.0"),
            ("400.0", "410.1", "450.0"),
        ] {
            host.follow_thread(
                "acme",
                "C1",
                parent,
                thread_owner("forge", Some("tester")),
                "050.0",
            );
            host.seed_replies(
                "C1",
                parent,
                vec![
                    parent_with_replies(parent, 2),
                    history_message(own, "U1", "the user's own reply"),
                    reply(answer, parent, "U8", "the answer"),
                ],
            );
        }

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the first slice");
        assert!(
            !host.delivered().iter().any(|message| message.conversation == "C1"
                && message.thread_ts.as_deref() == Some("400.0")),
            "the thread past the slice was not walked: {:?}",
            host.delivered(),
        );

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the resumed pass");
        assert!(
            host.delivered()
                .iter()
                .any(|message| message.ts == "450.0"
                    && message.thread_ts.as_deref() == Some("400.0")),
            "the resumed pass reads the sliced-out thread and delivers its answer: {:?}",
            host.delivered(),
        );
    }

    /// **A parent the batch could not read is anchored before the watermark
    /// moves past it, seeded at the conversation cursor.** The window
    /// anchor only reaches the newest 200; a parent from the cursor walk is
    /// outside it, so a deferred history parent's replies are lost for good
    /// unless the deferral leaves a thread row behind. Seeding that row at
    /// `latest_reply` skipped everything between the cursor and the newest
    /// reply - including the user's own earlier reply - so the seed is the
    /// conversation's read position and both replies arrive.
    #[tokio::test]
    async fn a_batch_deferred_history_parents_replies_arrive_on_the_next_pass() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        host.set_watermark("acme", "C1", "050.0");
        // The window does not reach back, so the batch also holds a history
        // parent, which the window anchor above never saw. It sorts after the
        // window parents, so the deferred pass's walk does not reach it.
        let window_parent = parent_with_replies("600.0", 2);
        let deferred = parent_with_latest_reply("900.0", 3, "950.0");
        host.seed_history_pages(
            "C1",
            vec![
                vec![window_parent.clone(), parent_with_replies("500.0", 2)],
                vec![deferred.clone()],
            ],
        );
        host.seed_replies(
            "C1",
            "900.0",
            vec![
                deferred,
                history_message("910.0", "U1", "the user's own reply"),
                reply("950.0", "900.0", "U8", "the answer"),
            ],
        );

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the deferring pass");
        assert!(
            host.thread_mark("conversations").is_some(),
            "the deferred history parent was anchored, and the slice stopped mid-set",
        );
        assert!(
            !host.delivered().iter().any(|message| message.ts == "950.0"),
            "the deferred pass's slice did not reach the anchored thread: {:?}",
            host.delivered(),
        );

        // The window moves on, so only the thread row can reach the reply.
        host.seed_history("C1", vec![]);
        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the next pass");

        assert!(
            host.delivered()
                .iter()
                .any(|message| message.ts == "950.0"
                    && message.thread_ts.as_deref() == Some("900.0")),
            "the deferred parent's answer arrives on the thread clock: {:?}",
            host.delivered(),
        );
        assert!(
            host.delivered()
                .iter()
                .any(|message| message.ts == "910.0"
                    && message.thread_ts.as_deref() == Some("900.0")),
            "so does the user's own earlier reply in the gap the batch skipped: {:?}",
            host.delivered(),
        );
    }

    /// **The anchor exists for the parent the batch never hands off.** The
    /// batch-deferred test above still passes with the anchor deleted,
    /// because the delivered parent's own follow anchors the thread. This is
    /// the case it is for: the deferred parent is the seat's own ledgered
    /// post, so nothing delivers it or anchors it, the window then moves on
    /// past it, and a reply arrives afterwards - only the row the deferral
    /// left behind can reach it.
    #[tokio::test]
    async fn a_batch_deferred_parent_that_was_never_handed_off_still_reaches_its_reply() {
        let owner = thread_owner("forge", Some("tester"));
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        host.set_watermark("acme", "C1", "050.0");
        // The window holds only the first parent, so the window anchor never
        // sees the second. The second comes from the cursor walk and is the
        // seat's own post, so the block refuses to hand it over and nothing
        // follows it from the delivery path either: only the deferral's
        // anchor can leave a row for it.
        let window_parent = parent_with_replies("600.0", 2);
        let deferred = parent_with_replies("900.0", 2);
        host.seed_history_pages("C1", vec![vec![window_parent], vec![deferred]]);
        host.seed_replies(
            "C1",
            "600.0",
            vec![parent_with_replies("600.0", 2), reply("650.0", "600.0", "U8", "an answer")],
        );
        // The user typed this one in the thread before the deferral, which
        // is what makes the thread theirs - the walk reads it off the
        // replies.
        host.seed_replies(
            "C1",
            "900.0",
            vec![
                parent_with_replies("900.0", 2),
                reply("910.0", "900.0", "U1", "the user's own reply"),
            ],
        );
        host.record_own_post("acme", "C1", "900.0", Some(owner));

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the deferring pass");
        assert!(
            host.thread_cursor("acme", "C1", "900.0").is_some(),
            "the deferral left a thread row for the parent nothing delivered",
        );
        assert!(
            !host.delivered().iter().any(|message| message.ts == "900.0"),
            "the parent itself was never handed over: {:?}",
            host.delivered(),
        );

        // The window moves on, and a reply arrives afterwards.
        host.seed_history("C1", vec![]);
        host.seed_replies(
            "C1",
            "900.0",
            vec![
                parent_with_replies("900.0", 3),
                reply("910.0", "900.0", "U1", "the user's own reply"),
                reply("920.0", "900.0", "U8", "a reply after the window moved"),
            ],
        );
        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the pass after the window moved");

        assert!(
            host.delivered()
                .iter()
                .any(|message| message.ts == "920.0"
                    && message.thread_ts.as_deref() == Some("900.0")),
            "the anchored row is the only path to the late reply: {:?}",
            host.delivered(),
        );
    }

    /// **A busy channel's batch cannot stop the followed walk advancing.**
    /// The batch parents draw on the same replies slice, and before the walk
    /// kept a floor they could spend all of it and break with the walk's
    /// mark at its old value - so the head was served again every pass.
    #[tokio::test]
    async fn a_busy_batch_cannot_starve_the_followed_walk() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        host.set_watermark("acme", "C1", "050.0");
        // A followed thread outside the window, sorted before the window's
        // parents, so the walk's floor is what reaches it.
        host.follow_thread("acme", "C1", "090.0", thread_owner("forge", Some("tester")), "050.0");
        host.seed_replies(
            "C1",
            "090.0",
            vec![parent_with_replies("090.0", 2), reply("095.0", "090.0", "U8", "the answer")],
        );
        // Six parents with replies in the window: the batch wants more calls
        // than the pass's slice, so it must defer and leave the walk its floor.
        let mut window = Vec::new();
        for parent in ["100.0", "110.0", "120.0", "130.0", "140.0", "150.0"] {
            window.push(parent_with_replies(parent, 2));
            host.seed_replies(
                "C1",
                parent,
                vec![parent_with_replies(parent, 2), reply("160.0", parent, "U8", "the answer")],
            );
        }
        host.seed_history("C1", window);

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the pass");

        let parents = host.replies_parents();
        assert!(
            parents.contains(&"090.0".to_owned()),
            "the followed walk spent its floor: {parents:?}",
        );
        assert!(
            host.thread_mark("conversations").is_some(),
            "the walk left a mark past the threads it completed",
        );

        // **The next pass advances past its mark.** Resuming ON the mark
        // re-walked the last thread the previous pass completed; with a busy
        // batch taking its share, the walk then served that same head every
        // pass and never reached the tail.
        let first_pass_calls = parents.len();
        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the next pass");
        let second = &host.replies_parents()[first_pass_calls..];
        assert!(
            !second.contains(&"090.0".to_owned()),
            "the busy batch does not re-serve the walk's head: {second:?}",
        );
        assert!(
            !second.is_empty(),
            "and the walk makes progress instead of spending its floor on the marked thread",
        );
    }

    /// **A finished walk that stops early leaves no mark.** Writing the
    /// set's last thread as the mark made the next pass find no key after
    /// it, so the walk started nowhere and counted a stall for a set it had
    /// already completed.
    #[tokio::test]
    async fn a_finished_walk_that_stops_early_leaves_no_mark() {
        let host = FakeHost::with_subscriptions(
            (1..=4).map(|n| sub_channel("acme", &format!("C{n}"), SlackWatchMode::All)).collect(),
        );
        for n in 1..=4 {
            let channel = format!("C{n}");
            host.set_watermark("acme", &channel, "050.0");
            host.seed_history(&channel, vec![history_message("200.0", "U9", "news")]);
        }
        host.follow_thread("acme", "C1", "100.0", thread_owner("forge", None), "050.0");
        host.seed_replies(
            "C1",
            "100.0",
            vec![parent_with_replies("100.0", 1), reply("150.0", "100.0", "U8", "an answer")],
        );

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the pass");

        assert!(
            host.conversation_mark("conversations").is_some(),
            "premise: the history slice stopped the pass early",
        );
        assert_eq!(
            host.thread_mark("conversations"),
            None,
            "the walk finished the set before the stop, so it leaves no mark",
        );
    }

    /// **A vanished resume key advances the walk to the next thread.** The
    /// exact-match resume skipped every thread when the marked row was
    /// pruned or left the scope, and kept the mark forever - a silent,
    /// durable wedge recoverable only by editing the store. Resuming at the
    /// first key at or after the mark steps over the vanished key.
    #[tokio::test]
    async fn a_vanished_resume_key_advances_the_walk_to_the_next_thread() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        host.set_watermark("acme", "C1", "050.0");
        host.seed_history("C1", vec![]);
        for parent in ["100.0", "200.0", "300.0"] {
            host.follow_thread(
                "acme",
                "C1",
                parent,
                thread_owner("forge", Some("tester")),
                "050.0",
            );
        }
        // The mark names a thread that is no longer followed, between the
        // second and the third.
        host.set_thread_resume("acme", "conversations", Some("C1\u{0}250.0"))
            .expect("seed the mark");

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the pass");

        assert_eq!(
            host.replies_parents(),
            vec!["300.0"],
            "the walk resumes at the first thread at or after the vanished key, not at the head \
             and not never",
        );
    }

    /// **A mark past the end of the set clears instead of wedging the
    /// walk.** Every key sorts before the mark, so no thread is walked this
    /// pass; that is the set finished from the mark's place, and the next
    /// pass starts at the head rather than skipping forever.
    #[tokio::test]
    async fn a_mark_past_the_end_clears_and_the_next_pass_walks_the_head() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        host.set_watermark("acme", "C1", "050.0");
        host.seed_history("C1", vec![]);
        host.follow_thread("acme", "C1", "100.0", thread_owner("forge", Some("tester")), "050.0");
        host.set_thread_resume("acme", "conversations", Some("C1\u{0}900.0"))
            .expect("seed the mark");

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the pass past the end");

        assert_eq!(
            host.thread_mark("conversations"),
            None,
            "nothing at or after the mark is left to serve, so the mark clears",
        );

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the next pass");
        assert_eq!(
            host.replies_parents(),
            vec!["100.0"],
            "the next pass starts at the head of the set",
        );
    }

    /// **A mark the walk cannot reach for a reason other than a vanished
    /// key is bounded.** A pass that keeps stopping before the walk (here a
    /// throttle every tick) never starts it; after
    /// `THREAD_RESUME_STALL_PASSES` the sweep says so and clears the mark
    /// rather than leaving a silent, durable wedge.
    #[tokio::test]
    async fn a_mark_the_walk_never_reaches_is_cleared_after_the_stall_bound() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        host.set_watermark("acme", "C1", "050.0");
        host.seed_history("C1", vec![history_message("200.0", "U9", "news")]);
        host.follow_thread("acme", "C1", "100.0", thread_owner("forge", Some("tester")), "050.0");
        host.set_thread_resume("acme", "conversations", Some("C1\u{0}100.0"))
            .expect("seed the mark");
        // Every window read is throttled, so the pass breaks before the walk
        // every tick and the mark is never reached.
        host.rate_limit_history_calls("C1", THREAD_RESUME_STALL_PASSES);

        // **A pass that stops before the walk keeps the mark.** Clearing it
        // on every early stop left the mark never advancing past the stop;
        // only the stall bound may clear an unreached mark.
        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the first stalled pass");
        assert_eq!(
            host.thread_mark("conversations"),
            Some(("C1".to_owned(), "100.0".to_owned())),
            "an early stop does not clear the mark it never reached",
        );

        for _ in 1..THREAD_RESUME_STALL_PASSES {
            sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
                .await
                .expect("a stalled pass");
        }

        assert_eq!(
            host.thread_mark("conversations"),
            None,
            "the stall bound clears a mark the walk cannot reach",
        );
    }

    /// **A quiet pass writes no mark.** Nothing changed, so both writes would
    /// store the value already there - two fsyncs per tick for nothing.
    #[tokio::test]
    async fn a_quiet_pass_writes_no_mark() {
        let host =
            FakeHost::with_subscriptions(vec![sub_channel("acme", "C1", SlackWatchMode::All)]);
        host.set_watermark("acme", "C1", "100.0");
        host.seed_history("C1", vec![history_message("100.0", "U9", "already delivered")]);
        let writes = host.sweep_mark_writes();

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the quiet pass");

        assert_eq!(host.sweep_mark_writes(), writes, "a pass that changed no mark spends no write");
    }

    /// **A mark that cannot be read logs once per kind, not once per pass.**
    /// The store call is retried either way; the line is the operator's read
    /// of a store that cannot answer.
    #[tokio::test]
    async fn a_failed_mark_read_logs_once_per_kind() {
        let host = FakeHost::with_subscriptions(vec![
            sub_channel("acme", "C1", SlackWatchMode::All),
            sub_channel("acme", "C2", SlackWatchMode::All),
            sub_dm("acme"),
        ]);
        host.set_watermark("acme", "C1", "100.0");
        host.seed_history("C1", vec![history_message("100.0", "U9", "already delivered")]);
        // C2's window does not reach back, so its cursor walk reads the
        // history page cursor - the read that fails here.
        host.set_watermark("acme", "C2", "100.0");
        host.seed_history("C2", vec![history_message("200.0", "U9", "news")]);
        // A DM conversation runs the scope whose pass instant is read.
        host.set_watermark("acme", "D1", "100.0");
        host.seed_history("D1", vec![history_message("100.0", "U9", "already delivered")]);
        host.fail_sweep_marks();

        let (outcomes, log) = captured(async {
            let first =
                sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
                    .await;
            let second =
                sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
                    .await;
            let dms = sweep_scope(
                &host,
                &host,
                "acme",
                SweepScope::DirectMessages,
                DEFAULT_DM_POLL_SECONDS,
            )
            .await;
            (first, second, dms)
        })
        .await;

        outcomes.0.expect("the first pass does not fail on a mark");
        outcomes.1.expect("the second pass does not fail on a mark");
        outcomes.2.expect("the DM pass does not fail on a mark");
        for kind in ["conversation-read", "thread-read", "history-read", "instant-read"] {
            assert!(
                log.contains(kind),
                "the line names the kind it could not read ({kind}): {log}",
            );
        }
        // One line per kind per scope across the passes, not one per pass.
        let lines_naming = |kind: &str, scope: &str| {
            log.lines()
                .filter(|line| {
                    line.contains(&format!("kind=\"{kind}\""))
                        && line.contains(&format!("scope=\"{scope}\""))
                })
                .count()
        };
        assert_eq!(
            lines_naming("conversation-read", "conversations"),
            1,
            "the conversation mark's line is once per process: {log}",
        );
        assert_eq!(
            lines_naming("instant-read", "dms"),
            1,
            "the pass instant's line is once per process: {log}",
        );
        assert_eq!(
            host.sweep_mark_writes(),
            0,
            "a mark that could not be read is not written over",
        );
    }

    /// **A pass that stopped in its batch reads no authors.** The author
    /// resolution ran after the batch path's 429 arm and spent users.info
    /// on a pass that stops before delivering anything.
    #[tokio::test]
    async fn a_batch_throttle_spends_no_author_lookup() {
        let host =
            FakeHost::with_subscriptions(vec![sub_channel("acme", "C1", SlackWatchMode::All)]);
        host.set_watermark("acme", "C1", "050.0");
        host.seed_history("C1", vec![parent_with_replies("100.0", 2)]);
        host.seed_replies(
            "C1",
            "100.0",
            vec![parent_with_replies("100.0", 2), reply("150.0", "100.0", "U8", "an answer")],
        );
        host.rate_limit_replies_at(0);
        let before = host.user_info_calls();

        let outcome =
            sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
                .await
                .expect("a 429 is not an error");

        assert_eq!(outcome.rate_limited, Some(Duration::from_secs(5)));
        assert_eq!(host.user_info_calls(), before, "the stopping pass resolves no authors");
    }

    /// **A throttled pass resumes at the conversation it stopped on.** A
    /// stable call order under a fixed budget serves the same prefix every
    /// pass and starves the tail, which is what #3191 measured; the mark
    /// makes the next pass start where the last one aborted.
    #[tokio::test]
    async fn a_throttled_pass_resumes_at_the_conversation_it_stopped_on() {
        let host = FakeHost::with_subscriptions(vec![
            sub_channel("acme", "A1", SlackWatchMode::All),
            sub_channel("acme", "B2", SlackWatchMode::All),
        ]);
        for channel in ["A1", "B2"] {
            host.set_watermark("acme", channel, "050.0");
            host.seed_history(channel, vec![history_message("200.0", "U9", "a message")]);
        }
        host.rate_limit_history_calls("B2", 1);

        let first =
            sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
                .await
                .expect("a throttle is not an error");
        assert_eq!(first.rate_limited, Some(Duration::from_secs(1)));
        assert_eq!(
            host.conversation_mark("conversations").as_deref(),
            Some("B2"),
            "the pass marks the conversation it stopped on",
        );

        // The mark is durable: a restart drops the process clocks, not the
        // place the walk stopped, or the same tail starves after every
        // restart a throttled pass precedes.
        host.restart();
        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the resumed pass");
        assert_eq!(
            host.history_order(),
            // The first pass: A1's window plus its cursor walk, then B2's
            // window read (429). The resumed pass: B2's window plus its
            // cursor walk, then A1's window alone - A1's cursor reached back
            // over its own news, so it costs one call.
            vec!["A1", "A1", "B2", "B2", "B2", "A1"],
            "the resumed pass starts at B2, not at the head of the listing",
        );
        assert_eq!(
            host.conversation_mark("conversations"),
            None,
            "a pass that finished clears the mark",
        );
    }

    /// **The cursor walk's throttle resumes at the conversation it stopped
    /// on.** The window read lands and the cursor walk is the call that
    /// throttles; the next pass starts there, not at the head of the listing.
    #[tokio::test]
    async fn a_throttled_cursor_walk_resumes_at_the_conversation_it_stopped_on() {
        let host =
            FakeHost::with_subscriptions(vec![sub_channel("acme", "C1", SlackWatchMode::All)]);
        host.set_watermark("acme", "C1", "050.0");
        // The window's oldest message is newer than the cursor, so the window
        // does not reach back and the cursor walk runs; the second history
        // call is that walk.
        host.seed_history("C1", vec![history_message("200.0", "U9", "news")]);
        host.rate_limit_history_at(1);

        let outcome =
            sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
                .await
                .expect("a 429 is not an error");

        assert_eq!(outcome.rate_limited, Some(Duration::from_secs(1)));
        assert_eq!(
            host.conversation_mark("conversations").as_deref(),
            Some("C1"),
            "the pass marks the conversation whose cursor walk throttled",
        );
    }

    /// **The batch replies read's throttle resumes at the conversation it
    /// stopped on**, so the parent's replies are re-read on the next pass
    /// rather than the listing being walked again from its head.
    #[tokio::test]
    async fn a_throttled_batch_replies_read_resumes_at_the_conversation_it_stopped_on() {
        let host =
            FakeHost::with_subscriptions(vec![sub_channel("acme", "C1", SlackWatchMode::All)]);
        host.set_watermark("acme", "C1", "050.0");
        let parent = parent_with_replies("100.0", 2);
        host.seed_history("C1", vec![parent.clone()]);
        host.seed_replies("C1", "100.0", vec![parent, reply("150.0", "100.0", "U8", "the answer")]);
        host.rate_limit_replies_at(0);

        let outcome =
            sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
                .await
                .expect("a 429 is not an error");

        assert_eq!(outcome.rate_limited, Some(Duration::from_secs(5)));
        assert_eq!(
            host.conversation_mark("conversations").as_deref(),
            Some("C1"),
            "the pass marks the conversation whose replies read throttled",
        );
    }

    /// **The author lookup's throttle resumes at the conversation it stopped
    /// on.** The batch is read and the `users.info` call behind its block is
    /// the one that throttles, which is the arm that had no mark at all.
    #[tokio::test]
    async fn a_throttled_author_lookup_resumes_at_the_conversation_it_stopped_on() {
        let host =
            FakeHost::with_subscriptions(vec![sub_channel("acme", "C1", SlackWatchMode::All)]);
        host.set_watermark("acme", "C1", "050.0");
        let parent = parent_with_replies("100.0", 2);
        host.seed_history("C1", vec![parent.clone()]);
        host.seed_replies("C1", "100.0", vec![parent, reply("150.0", "100.0", "U8", "the answer")]);
        host.rate_limit_user_info(Duration::from_secs(7));

        let outcome =
            sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
                .await
                .expect("a 429 is not an error");

        assert_eq!(outcome.rate_limited, Some(Duration::from_secs(7)));
        assert_eq!(
            host.conversation_mark("conversations").as_deref(),
            Some("C1"),
            "the pass marks the conversation whose author lookup throttled",
        );
    }

    /// **Both clocks share one directory walk, and a tool call inside the
    /// TTL pays none.** The audit measured a walk per scope per pass plus
    /// one per tool call; the shared listing is the cut.
    #[tokio::test]
    async fn both_sweep_scopes_share_one_users_conversations_walk() {
        let host = FakeHost::with_subscriptions(vec![
            sub_dm("acme"),
            sub_channel("acme", "C1", SlackWatchMode::All),
        ]);
        for channel in ["D1", "C1"] {
            host.set_watermark("acme", channel, "050.0");
            host.seed_history(channel, vec![history_message("200.0", "U9", "a message")]);
        }

        sweep(&host, &host, "acme").await.expect("both scopes");

        assert_eq!(host.list_calls(), 1, "both clocks read the one walk");

        // A second pass inside the TTL spends no `users.conversations` walk
        // at all: the directory both scopes read is the cached one.
        sweep(&host, &host, "acme").await.expect("a cached pass");
        assert_eq!(host.list_calls(), 1, "a cached pass counts zero walks");

        // The tool path's resolution shares it too.
        let api: &dyn SlackApi = &host;
        let walk = host.list_conversations_cached(api, "acme").await.expect("cached");
        assert_eq!(walk.pages, 0, "a tool call inside the TTL walks nothing");
        assert_eq!(host.list_calls(), 1);

        host.age_conversation_cache(Duration::from_secs(61));
        let walk = host.list_conversations_cached(api, "acme").await.expect("walk again");
        assert_eq!(walk.pages, 1, "past the TTL the next read walks");
        assert_eq!(host.list_calls(), 2);
    }

    /// A throttled first walk keeps its mark: losing it would replay edits
    /// the previous row already handed over.
    #[tokio::test]
    async fn a_throttled_first_walk_keeps_the_replay_guard() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        host.set_watermark("acme", "C1", "300.0");
        host.seed_history("C1", vec![]);
        let parent = parent_with_latest_reply("100.0", 2, "200.0");
        let mut corrected = reply("150.0", "100.0", "U8", "the answer, corrected");
        corrected.edited = Some("990.0".to_owned());
        host.seed_replies("C1", "100.0", vec![parent, corrected]);
        host.follow_thread("acme", "C1", "100.0", thread_owner("forge", Some("tester")), "200.0");
        host.mark_thread_participating("acme", "C1", "100.0");
        host.rate_limit_replies_at(0);

        let first = sweep(&host, &host, "acme").await.expect("a 429 is not an error");
        assert_eq!(first.rate_limited, Some(Duration::from_secs(5)));
        assert!(
            host.thread_first_walks.lock().expect("lock").contains("acme/C1/100.0"),
            "the first-walk mark survives the 429",
        );

        host.age_thread_full_read("acme", "C1", "100.0", Duration::from_secs(601));
        sweep(&host, &host, "acme").await.expect("the retry");
        assert!(
            !host.delivered().iter().any(|message| message.ts == "150.0"),
            "the retried first walk still filters by ts: {:?}",
            host.delivered(),
        );
    }

    /// **A 429 inside a thread stops the slice at its mark.** The author
    /// lookup behind the first thread's block is the call that throttles;
    /// the rest of the slice would answer 429 too, so the walk stops rather
    /// than spending it, and the resumed pass starts at the mark.
    #[tokio::test]
    async fn a_throttled_author_lookup_inside_a_thread_stops_the_slice() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        host.set_watermark("acme", "C1", "300.0");
        host.seed_history("C1", vec![]);
        host.set_user_name("acme", "U9", "colleague");
        host.seed_replies("C1", "100.0", vec![reply("150.0", "100.0", "U8", "the answer")]);
        host.seed_replies("C1", "200.0", vec![reply("250.0", "200.0", "U9", "the other answer")]);
        for parent in ["100.0", "200.0"] {
            host.follow_thread(
                "acme",
                "C1",
                parent,
                thread_owner("forge", Some("tester")),
                "050.0",
            );
            host.mark_thread_participating("acme", "C1", parent);
        }
        host.rate_limit_user_info(Duration::from_secs(7));

        let outcome =
            sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
                .await
                .expect("a 429 is not an error");

        assert_eq!(
            outcome.rate_limited,
            Some(Duration::from_secs(7)),
            "the throttle reaches the pump",
        );
        assert_eq!(
            host.replies_calls(),
            1,
            "the slice stopped on its first 429 instead of spending its rest",
        );
        // The throttled thread completed nothing, so the mark is clear and
        // the resumed pass starts at the head - reaching the very thread the
        // 429 stopped on.
        assert_eq!(
            host.thread_mark("conversations"),
            None,
            "no thread completed, so the mark does not skip the throttled one",
        );
        assert!(
            host.delivered().is_empty(),
            "nothing behind the 429 was handed over: {:?}",
            host.delivered(),
        );
    }

    /// **A thread wider than the slice resumes by page.** It used to restart
    /// at page one every pass and be refused at the page cap, backing off for
    /// ten minutes without ever completing; the reply page cursor makes
    /// progress instead, holding the delivery cursor until the whole read
    /// finishes.
    #[tokio::test]
    async fn a_thread_wider_than_the_slice_resumes_without_advancing_its_cursor() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        host.set_watermark("acme", "C1", "300.0");
        host.seed_history("C1", vec![]);
        let pages: Vec<Vec<SlackHistoryMessage>> = (0..=MAX_REPLY_PAGES)
            .map(|n| vec![reply(&format!("{}.0", 200 + n), "100.0", "U8", "a reply")])
            .collect();
        host.seed_replies_pages("C1", "100.0", pages);
        host.follow_thread("acme", "C1", "100.0", thread_owner("forge", Some("tester")), "050.0");
        host.mark_thread_participating("acme", "C1", "100.0");

        sweep(&host, &host, "acme").await.expect("a sliced walk is not a sweep error");

        assert_eq!(
            host.thread_cursor("acme", "C1", "100.0").as_deref(),
            Some("050.0"),
            "a partial read cannot advance the delivery cursor",
        );
        assert!(
            host.delivered().iter().any(|message| message.ts == "200.0"),
            "the partial read's news is handed over rather than dropped: {:?}",
            host.delivered(),
        );
        assert!(
            host.thread_first_walks.lock().expect("lock").contains("acme/C1/100.0"),
            "and the first walk is not spent on a partial read",
        );
        assert!(
            host.thread_full_read_at("acme", "C1", "100.0").is_none(),
            "an unfinished whole read is not stamped, or it would back off without ever finishing",
        );
        assert_eq!(
            host.reply_resume("acme", "C1", "100.0").expect("the resume mark"),
            Some(reply_mark(REPLY_MARK_WHOLE, "3")),
            "the pass persisted the reply page it could not reach",
        );

        // The next tick resumes from the page cursor rather than page one.
        let calls = host.replies_calls();
        sweep(&host, &host, "acme").await.expect("the tick after the slice");
        assert!(
            host.replies_calls() > calls,
            "the resumed read continues past the pages it already read",
        );
        assert_eq!(
            host.thread_cursor("acme", "C1", "100.0").as_deref(),
            Some("050.0"),
            "and the delivery cursor still holds until the whole thread is read",
        );
    }

    /// **A partial read whose hand-off failed re-reads from the first page.**
    /// The page cursor is the walk's progress, and a failed hand-off means
    /// the pages just read never reached their destinations: keeping the
    /// cursor would resume behind the undelivered replies and lose them.
    #[tokio::test]
    async fn a_failed_hand_off_clears_the_reply_page_cursor_and_re_reads_page_one() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        host.set_watermark("acme", "C1", "300.0");
        host.seed_history("C1", vec![]);
        let pages: Vec<Vec<SlackHistoryMessage>> = (0..10)
            .map(|n| vec![reply(&format!("{}.0", 200 + n), "100.0", "U8", "a reply")])
            .collect();
        host.seed_replies_pages("C1", "100.0", pages);
        host.follow_thread("acme", "C1", "100.0", thread_owner("forge", Some("tester")), "050.0");
        host.mark_thread_participating("acme", "C1", "100.0");
        host.fail_delivery_at(0);

        sweep(&host, &host, "acme").await.expect("the first pass");
        assert!(
            host.delivered().is_empty(),
            "the failed hand-off delivered nothing: {:?}",
            host.delivered(),
        );
        assert_eq!(
            host.reply_resume("acme", "C1", "100.0").expect("the resume mark"),
            None,
            "a failed hand-off clears the page cursor instead of advancing it",
        );
        assert_eq!(
            host.thread_cursor("acme", "C1", "100.0").as_deref(),
            Some("050.0"),
            "and the delivery cursor holds",
        );

        let before = host.replies_calls();
        sweep(&host, &host, "acme").await.expect("the retry pass");
        assert!(
            host.delivered().iter().any(|message| message.ts == "200.0"),
            "the retry re-reads from page one and hands its news over: {:?}",
            host.delivered(),
        );
        assert_eq!(
            host.reply_resume("acme", "C1", "100.0").expect("the resume mark"),
            Some(reply_mark(REPLY_MARK_WHOLE, "3")),
            "the retry's own partial read persists behind the pages it delivered",
        );
        assert_eq!(
            host.replies_calls() - before,
            thread_walk_budget(5, SweepScope::Conversations),
            "the retry spends the slice from page one, not behind the cleared cursor",
        );
    }

    /// **A non-participating thread wider than the slice keeps its page
    /// cursor and stops the walk on it.** The thread delivers nothing, so
    /// its partial read is not handed over - but the pages still cost the
    /// slice, and without the persisted cursor the walk would re-read page
    /// one every pass and never reach the end.
    #[tokio::test]
    async fn a_non_participating_thread_wider_than_the_slice_persists_its_page_and_stops() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        host.set_watermark("acme", "C1", "300.0");
        host.seed_history("C1", vec![]);
        let pages: Vec<Vec<SlackHistoryMessage>> = (0..10)
            .map(|n| vec![reply(&format!("{}.0", 200 + n), "100.0", "U8", "a reply")])
            .collect();
        host.seed_replies_pages("C1", "100.0", pages);
        host.follow_thread("acme", "C1", "100.0", thread_owner("forge", Some("tester")), "050.0");

        sweep(&host, &host, "acme").await.expect("the sliced pass");

        assert!(
            host.delivered().is_empty(),
            "a thread the user is not in delivers nothing: {:?}",
            host.delivered(),
        );
        assert_eq!(
            host.reply_resume("acme", "C1", "100.0").expect("the resume mark"),
            Some(reply_mark(REPLY_MARK_WHOLE, "3")),
            "the pass persisted the page it could not reach",
        );
        assert_eq!(
            host.thread_cursor("acme", "C1", "100.0").as_deref(),
            Some("050.0"),
            "the partial read does not advance the delivery cursor",
        );
        assert_eq!(
            host.replies_calls(),
            thread_walk_budget(5, SweepScope::Conversations),
            "the walk stops on the thread when the slice runs out",
        );

        let before = host.replies_calls();
        sweep(&host, &host, "acme").await.expect("the resumed pass");
        assert_eq!(
            host.reply_resume("acme", "C1", "100.0").expect("the resume mark"),
            Some(reply_mark(REPLY_MARK_WHOLE, "6")),
            "the next pass resumes from the persisted page, not page one",
        );
        assert_eq!(
            host.replies_calls() - before,
            thread_walk_budget(5, SweepScope::Conversations),
            "and spends only its slice behind that page",
        );
    }

    /// The mention sweep's own-name lookup is a call like any other: a 429
    /// arms the pump's backoff rather than delivering the app's name.
    #[tokio::test]
    async fn a_throttled_own_name_in_the_mention_sweep_backs_off() {
        let host = FakeHost::with_subscriptions(vec![sub_mentions("acme")]);
        let mut hit = search_match("200.1", "C1", "note to self <@U1>");
        hit.user = Some("U1".to_owned());
        hit.username = Some("Forge".to_owned());
        host.seed_search(vec![hit]);
        host.rate_limit_auth_test(Duration::from_secs(9));

        let outcome = sweep_mentions(&host, &host, "acme").await.expect("a 429 is not an error");

        assert_eq!(
            outcome.rate_limited,
            Some(Duration::from_secs(9)),
            "the throttle reaches the pump",
        );
        assert!(host.delivered().is_empty(), "nothing is delivered without the name");
    }

    /// The pin that would have caught the original Critical: the trigger
    /// sweep delivers a parent, and a reply that arrives on a LATER sweep
    /// still reaches the owning session - the parent has aged past the
    /// conversation watermark by then, so only the thread cursor reaches
    /// it.
    #[tokio::test]
    async fn a_reply_arriving_on_the_sweep_after_the_trigger_delivers_to_the_owning_session() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        let parent = parent_with_replies("100.0", 2);
        host.set_watermark("acme", "C1", "050.0");
        host.seed_history("C1", vec![parent.clone()]);
        seed_user_participation(&host, &parent);

        sweep(&host, &host, "acme").await.expect("trigger sweep");
        assert_eq!(host.delivered()[0].ts, "100.0", "the trigger itself is delivered");
        assert_eq!(
            host.thread_cursor("acme", "C1", "100.0"),
            Some("105.0".to_owned()),
            "and the walk has read their own reply, so the cursor is past it",
        );

        // The reply arrives afterwards, already carrying an edit: a
        // correction made before the sweep ever read the reply. History
        // has nothing new; only the followed thread's own walk can reach
        // it.
        let mut arriving = history_message("150.0", "U8", "the reply");
        arriving.edited = Some("160.0".to_owned());
        host.seed_replies(
            "C1",
            "100.0",
            vec![parent, history_message("105.0", "U1", "the user's own reply"), arriving],
        );
        sweep(&host, &host, "acme").await.expect("follow-up sweep");

        let delivered = host.delivered();
        let replies: Vec<&SlackMessage> =
            delivered.iter().filter(|message| message.ts == "150.0").collect();
        assert_eq!(replies.len(), 1, "the reply is delivered once");
        assert_eq!(replies[0].thread_ts.as_deref(), Some("100.0"), "as a reply of its thread");
        assert_eq!(
            replies[0].edited.as_deref(),
            Some("160.0"),
            "and the walk's delivery carries the edit ts",
        );
        assert_eq!(
            host.delivered_owners().last().map(|owner| owner.team_role.clone()),
            Some(Some("tester".to_owned())),
            "the reply reaches the OWNING session",
        );
        assert_eq!(
            delivered.iter().filter(|message| message.ts == "100.0").count(),
            1,
            "the repeated parent is deduped",
        );
        assert_eq!(
            host.thread_cursor("acme", "C1", "100.0"),
            Some("150.0".to_owned()),
            "the cursor is the reply's ts, never the edit stamp above it",
        );
        assert_eq!(
            host.thread_edit_watermark("acme", "C1", "100.0").as_deref(),
            Some("160.0"),
            "the edit watermark clears the delivered reply's correction",
        );
    }

    /// Fan-out on threads delivers to every owner in the record, the way
    /// a conversation's batch delivers to every matching subscription -
    /// and one owner's failed delivery holds the cursor below the reply
    /// instead of losing it.
    #[tokio::test]
    async fn every_owner_gets_a_thread_reply_and_a_failure_holds_the_cursor() {
        let host = FakeHost::with_subscriptions(vec![
            sub_conversation_owned_by("acme", "forge", Some("a"), "C1"),
            sub_conversation_owned_by("acme", "forge", Some("b"), "C1"),
        ]);
        let parent = parent_with_replies("100.0", 1);
        host.set_watermark("acme", "C1", "050.0");
        host.seed_history("C1", vec![parent.clone()]);
        seed_user_participation(&host, &parent);
        sweep(&host, &host, "acme").await.expect("trigger sweep");
        assert_eq!(
            host.followed_threads("acme", "C1").first().map(|thread| thread.owners.len()),
            Some(2),
            "both sessions own the thread after both were delivered the trigger",
        );

        host.seed_replies(
            "C1",
            "100.0",
            vec![
                parent,
                history_message("105.0", "U1", "the user's own reply"),
                history_message("150.0", "U8", "the reply"),
            ],
        );
        // Attempts so far: the parent went to a then b. The reply's FIRST
        // owner delivery (a) fails, so the cursor must not advance even
        // though b receives it.
        host.fail_delivery_at(2);
        sweep(&host, &host, "acme").await.expect("follow-up sweep");

        assert_eq!(
            host.delivered().iter().filter(|message| message.ts == "150.0").count(),
            1,
            "the owner whose delivery succeeded still received the reply",
        );
        assert_eq!(
            host.thread_cursor("acme", "C1", "100.0"),
            Some("105.0".to_owned()),
            "the cursor stays below a reply that did not reach every owner",
        );
    }

    /// **Only an all-replies subscription keeps a block high-water.** A
    /// mention-mode subscription's delivered mention set the destination's
    /// thread high-water, and the thread walk then skipped every
    /// non-mention reply below that mention.
    #[tokio::test]
    async fn a_mentions_only_subscription_keeps_no_block_high_water() {
        let mut mentions_only = sub_for(SlackSubscriptionTarget::Conversation {
            id: "C1".to_owned(),
            name: None,
            mode: SlackWatchMode::MentionsOnly,
        });
        mentions_only.project = "mentions-project".to_owned();
        let host = FakeHost::with_subscriptions(vec![
            sub_channel("acme", "C1", SlackWatchMode::All),
            mentions_only,
        ]);
        host.set_watermark("acme", "C1", "050.0");
        let parent = parent_with_replies("100.0", 1);
        host.seed_history("C1", vec![parent.clone()]);
        host.seed_replies("C1", "100.0", vec![parent, reply("500.0", "100.0", "U8", "ping <@U1>")]);

        sweep(&host, &host, "acme").await.expect("the pass");

        assert_eq!(
            host.thread_delivery("acme", "C1", "100.0", &thread_owner("forge", None)),
            Some("500.0".to_owned()),
            "the all-replies subscriber's high-water moves with its block",
        );
        assert_eq!(
            host.thread_delivery("acme", "C1", "100.0", &thread_owner("mentions-project", None)),
            None,
            "the mention subscriber's high-water does not: it only saw the mention",
        );
    }

    /// A `mentions`-mode subscription asked to be told when it is named. It
    /// does not own the threads the sweep anchors - or every reply in every
    /// thread of that channel would arrive at a session that asked for
    /// mentions, and the match that decides a delivery would never be asked.
    #[tokio::test]
    async fn a_mentions_only_subscription_owns_no_thread() {
        let host =
            FakeHost::with_subscriptions(vec![sub_for(SlackSubscriptionTarget::Conversation {
                id: "C1".to_owned(),
                name: None,
                mode: SlackWatchMode::MentionsOnly,
            })]);
        let parent = parent_with_replies("100.0", 2);
        host.set_watermark("acme", "C1", "050.0");
        host.seed_history("C1", vec![parent.clone()]);
        host.seed_replies(
            "C1",
            "100.0",
            vec![parent.clone(), history_message("105.0", "U1", "the user's own reply")],
        );
        sweep(&host, &host, "acme").await.expect("trigger sweep");

        assert!(
            host.followed_threads("acme", "C1").is_empty(),
            "the mentions subscription owns no thread",
        );

        host.seed_history("C1", vec![]);
        host.seed_replies(
            "C1",
            "100.0",
            vec![
                parent,
                history_message("105.0", "U1", "the user's own reply"),
                reply("150.0", "100.0", "U8", "an answer"),
            ],
        );
        sweep(&host, &host, "acme").await.expect("follow-up sweep");

        assert!(
            !host.delivered().iter().any(|message| message.ts == "150.0"),
            "and a reply in it reaches nobody who asked for mentions only: {:?}",
            host.delivered(),
        );
    }

    /// A thread's new replies arrive as one block per owner, the shape the
    /// conversation batch delivers, so a live thread and a sleeping session's
    /// regrouped block read the same way.
    #[tokio::test]
    async fn a_thread_walks_replies_arrive_as_one_block_per_owner() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        let parent = parent_with_replies("100.0", 3);
        host.set_watermark("acme", "C1", "050.0");
        host.seed_history("C1", vec![parent.clone()]);
        seed_user_participation(&host, &parent);
        sweep(&host, &host, "acme").await.expect("trigger sweep");
        let blocks_before = host.batches().len();

        host.seed_replies(
            "C1",
            "100.0",
            vec![
                parent,
                history_message("105.0", "U1", "the user's own reply"),
                reply("150.0", "100.0", "U8", "one"),
                reply("160.0", "100.0", "U8", "two"),
                reply("170.0", "100.0", "U8", "three"),
            ],
        );
        sweep(&host, &host, "acme").await.expect("follow-up sweep");

        let batches = host.batches();
        assert_eq!(batches.len(), blocks_before + 1, "one block, never one per reply");
        assert_eq!(batches.last().map(Vec::len), Some(3), "holding every reply the walk had");
    }

    /// Being named in a thread puts the user in it, without a reply of their
    /// own: that is the other half of the spec's rule, and the half a later
    /// reader is likeliest to simplify away.
    #[tokio::test]
    async fn a_thread_the_user_is_only_mentioned_in_delivers() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        let parent = parent_with_latest_reply("100.0", 2, "150.0");
        host.set_watermark("acme", "C1", "050.0");
        host.seed_history("C1", vec![parent.clone()]);
        host.seed_replies(
            "C1",
            "100.0",
            vec![
                parent,
                history_message("105.0", "U9", "hey <@U1>, look at this"),
                reply("150.0", "100.0", "U8", "the answer"),
            ],
        );

        sweep(&host, &host, "acme").await.expect("sweep");

        assert!(
            host.delivered().iter().any(|message| message.ts == "150.0"),
            "a thread they are named in delivers what follows: {:?}",
            host.delivered(),
        );
    }

    /// A subscription starts at its cursor; the thread anchor must not start
    /// below it. A thread first followed on that sweep seeds its newest reply,
    /// which can predate the subscription, and the thread walk filters by that
    /// cursor alone - so the reply lands though the channel read had already
    /// passed it. The floor must not stop the thread delivering once it moves.
    #[tokio::test]
    async fn a_thread_first_followed_does_not_start_below_the_conversation_cursor() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        let parent = parent_with_latest_reply("100.0", 2, "150.0");
        host.set_watermark("acme", "C1", "200.0");
        host.seed_history("C1", vec![parent.clone()]);
        host.seed_replies(
            "C1",
            "100.0",
            vec![
                parent.clone(),
                history_message("120.0", "U1", "the user's own reply"),
                reply("150.0", "100.0", "U8", "posted before the subscription"),
            ],
        );

        sweep(&host, &host, "acme").await.expect("sweep");

        assert!(
            !host.delivered().iter().any(|message| message.ts == "150.0"),
            "a reply older than the conversation cursor is not news: {:?}",
            host.delivered(),
        );
        assert!(
            host.thread_cursor("acme", "C1", "100.0")
                .as_deref()
                .is_some_and(|cursor| cursor == "200.0"),
            "the first follow never starts below the conversation cursor: {:?}",
            host.thread_cursor("acme", "C1", "100.0"),
        );

        // The thread moves past the cursor: the walk runs and must deliver the
        // newest reply, while the reply behind the cursor stays out.
        let moved = parent_with_latest_reply("100.0", 3, "250.0");
        host.seed_history("C1", vec![moved.clone()]);
        host.seed_replies(
            "C1",
            "100.0",
            vec![
                moved,
                history_message("120.0", "U1", "the user's own reply"),
                reply("150.0", "100.0", "U8", "posted before the subscription"),
                reply("250.0", "100.0", "U8", "posted after the subscription"),
            ],
        );

        sweep(&host, &host, "acme").await.expect("moved sweep");

        let delivered = host.delivered();
        assert!(
            delivered.iter().any(|message| message.ts == "250.0"),
            "the first follow still delivers a thread that moves: {delivered:?}",
        );
        assert!(
            !delivered.iter().any(|message| message.ts == "150.0"),
            "the reply behind the cursor stays out: {delivered:?}",
        );
    }

    /// The floor is a floor, not a replacement: a thread whose newest reply
    /// is above the conversation cursor still starts below that reply, so the
    /// reply that brought it in is delivered and older ones are not.
    #[tokio::test]
    async fn a_thread_first_followed_above_the_cursor_seeds_below_its_newest_reply() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        let parent = parent_with_latest_reply("100.0", 3, "250.0");
        host.set_watermark("acme", "C1", "150.0");
        host.seed_history("C1", vec![parent.clone()]);
        host.seed_replies(
            "C1",
            "100.0",
            vec![
                parent,
                history_message("200.0", "U1", "the user's own reply"),
                reply("230.0", "100.0", "U8", "older than the newest reply"),
                reply("250.0", "100.0", "U8", "the reply that brought the thread in"),
            ],
        );

        sweep(&host, &host, "acme").await.expect("sweep");

        let delivered_messages = host.delivered();
        let delivered: Vec<&str> =
            delivered_messages.iter().map(|message| message.ts.as_str()).collect();
        assert!(delivered.contains(&"250.0"), "the newest reply is delivered: {delivered:?}");
        assert!(
            !delivered.contains(&"230.0"),
            "a reply below the newest reply is not news on a first follow: {delivered:?}",
        );
    }

    /// The seed only decides where a NEW row starts. A thread already followed
    /// keeps the cursor it has, so a reply between that cursor and the
    /// conversation cursor is still delivered.
    #[tokio::test]
    async fn an_existing_thread_keeps_its_cursor_when_the_conversation_moves() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        let parent = parent_with_latest_reply("100.0", 2, "250.0");
        host.set_watermark("acme", "C1", "300.0");
        host.seed_history("C1", vec![parent.clone()]);
        host.seed_replies(
            "C1",
            "100.0",
            vec![
                parent,
                history_message("160.0", "U1", "the user's own reply"),
                reply("170.0", "100.0", "U8", "between the thread and conversation cursors"),
                reply("250.0", "100.0", "U8", "the newest reply"),
            ],
        );
        host.follow_thread("acme", "C1", "100.0", thread_owner("forge", Some("tester")), "150.0");
        host.mark_thread_participating("acme", "C1", "100.0");

        sweep(&host, &host, "acme").await.expect("sweep");

        let delivered = host.delivered();
        assert!(
            delivered.iter().any(|message| message.ts == "170.0"),
            "the row's own cursor governs, not the conversation's: {delivered:?}",
        );
        assert!(
            delivered.iter().any(|message| message.ts == "250.0"),
            "and the thread keeps delivering: {delivered:?}",
        );
    }

    /// **Every DM-thread reply lands, whoever started the thread.** In a 1:1
    /// DM the other person's thread reply carries no mention and no user
    /// message, which the participation gate reads as a thread they are not
    /// in; the DM half of the definition says every DM, so the gate is
    /// bypassed for `is_im`/`is_mpim` on both the batch and the thread walk.
    #[tokio::test]
    async fn a_dm_thread_the_other_person_starts_is_delivered() {
        let host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);
        host.set_watermark("acme", "D1", "050.0");
        let parent = parent_with_latest_reply("100.0", 2, "150.0");
        host.seed_history("D1", vec![parent.clone()]);
        host.seed_replies("D1", "100.0", vec![parent, reply("150.0", "100.0", "U8", "the answer")]);

        let outcome =
            sweep_scope(&host, &host, "acme", SweepScope::DirectMessages, DEFAULT_DM_POLL_SECONDS)
                .await
                .expect("the DM pass");

        assert!(
            host.delivered().iter().any(|message| message.ts == "150.0"),
            "the other person's DM-thread reply arrives: {:?}",
            host.delivered(),
        );
        assert_eq!(
            host.delivered().iter().filter(|message| message.ts == "150.0").count(),
            1,
            "the batch and the thread walk do not hand it over twice",
        );
        assert_eq!(outcome.delivered, 1, "one block, not one per path");
    }

    /// **The DM rule is a delivery predicate, not the row's participation
    /// flag.** A DM thread row that already exists, its parent long gone
    /// from the newest window, and a reply from the other person with the
    /// user absent from every reply: the thread walk is the only path that
    /// can see it, and the DM branch is the only reason it delivers.
    /// Persisting the DM decision as `participating` instead would exempt
    /// the row from the idle prune forever and grow the followed set without
    /// bound.
    #[tokio::test]
    async fn a_dm_thread_row_outside_the_window_delivers_a_reply_without_the_user() {
        let host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);
        host.set_watermark("acme", "D1", "300.0");
        // The window holds nothing: the parent is outside the newest page.
        host.seed_history("D1", vec![]);
        host.seed_replies(
            "D1",
            "100.0",
            vec![reply("250.0", "100.0", "U8", "from the other person")],
        );
        host.seed_thread(
            "acme",
            "D1",
            "100.0",
            "050.0",
            vec![thread_owner("forge", None)],
            Vec::new(),
        );

        sweep_scope(&host, &host, "acme", SweepScope::DirectMessages, DEFAULT_DM_POLL_SECONDS)
            .await
            .expect("the DM pass");

        assert!(
            host.delivered().iter().any(|message| message.ts == "250.0"),
            "the DM rule delivers the reply with the user absent: {:?}",
            host.delivered(),
        );
        assert!(
            !host
                .threads
                .lock()
                .expect("lock")
                .get("acme/D1/100.0")
                .expect("the row survives")
                .participating,
            "the DM delivery did not persist the user as in the thread",
        );
    }

    /// **A participating thread kept past the idle window still delivers
    /// (#3192.3).** The cursor is far past the workspace's idle window and
    /// the parent is outside the newest page, so the old prune dropped the
    /// row and nothing could re-anchor it: a later reply was invisible. The
    /// fake mirrors the idle prune here, so this exercises the survival, not
    /// just the tail read; the follow survives on the thread clock and the
    /// walk's tail read delivers the reply.
    #[tokio::test]
    async fn a_participating_thread_kept_past_the_idle_window_delivers_its_reply() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        // The row's cursor is sixty days old: past even four idle windows.
        let idle_cursor = slack_ts_ago(60 * 24 * 60 * 60);
        let later = slack_ts_ago(1);
        // The window holds nothing: the parent is outside the newest page.
        host.seed_history("C1", vec![]);
        host.seed_replies("C1", "100.0", vec![reply(&later, "100.0", "U8", "later reply")]);
        host.seed_thread(
            "acme",
            "C1",
            "100.0",
            &idle_cursor,
            vec![thread_owner("forge", Some("tester"))],
            Vec::new(),
        );
        host.mark_thread_participating("acme", "C1", "100.0");
        host.mirror_idle_prune();

        sweep(&host, &host, "acme").await.expect("the sweep");

        assert!(
            host.delivered().iter().any(|message| message.ts == later),
            "the reply reaches the row's owner: {:?}",
            host.delivered(),
        );
    }

    /// **The DM verdict travels with the thread, not with what the window
    /// pass reached.** A history slice can stop a DM pass before a
    /// conversation's turn, and that conversation then has no window
    /// context at all. Reading the class from that map made its followed
    /// thread walk as a channel: the non-participating thread was treated
    /// as undeliverable and its cursor advanced over the reply, so the
    /// exact DM case the class rule exists for was never delivered.
    #[tokio::test]
    async fn a_followed_thread_in_an_unreached_dm_still_delivers_its_reply() {
        let host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);
        // Thirteen DMs against a twelve-call DM pass: the listing sorts by
        // id, so the zero-padded D13 is the thirteenth and its window read
        // - and the walk context it used to fill - never happens this tick.
        for n in 1..=13 {
            let id = format!("D{n:02}");
            host.set_watermark("acme", &id, "050.0");
            host.seed_history(&id, vec![history_message(&format!("100.{n}"), "U9", "a message")]);
        }
        host.seed_replies("D13", "200.0", vec![reply("250.0", "200.0", "U8", "the answer")]);
        host.follow_thread("acme", "D13", "200.0", thread_owner("forge", None), "050.0");

        sweep_scope(&host, &host, "acme", SweepScope::DirectMessages, DEFAULT_DM_POLL_SECONDS)
            .await
            .expect("the DM pass");

        assert!(
            !host
                .delivered()
                .iter()
                .any(|message| message.conversation == "D13" && message.ts == "100.13"),
            "the history slice stopped before D13's window read: {:?}",
            host.delivered(),
        );
        assert!(
            host.delivered()
                .iter()
                .any(|message| message.conversation == "D13" && message.ts == "250.0"),
            "the unreached DM's followed-thread reply still lands: {:?}",
            host.delivered(),
        );
        assert_eq!(
            host.delivered()
                .iter()
                .find(|message| message.conversation == "D13" && message.ts == "250.0")
                .map(|message| message.conversation_label.as_str()),
            Some("U9"),
            "the reply carries the listing's DM-partner label, not the conversation id",
        );
        assert_eq!(
            host.thread_cursor("acme", "D13", "200.0").as_deref(),
            Some("250.0"),
            "and the cursor advances over what was handed over",
        );
    }

    /// **An unnamed conversation's class is unknown, not "channel".** A DM
    /// created since the last directory fill is followed by its thread row
    /// but absent from the cached listing. Walking it as a channel used to
    /// take the non-delivering arm and advance its cursor over the reply,
    /// so the next listing's DM verdict could not recover it. The walk must
    /// leave the thread untouched until a listing names the class, then
    /// deliver from the cursor it held.
    #[tokio::test]
    async fn a_followed_dm_absent_from_the_listing_keeps_its_cursor_until_listed() {
        // A DM-class subscription keeps the followed row alive (an owner with
        // no remaining subscription is pruned on the listing) without naming
        // D9, which the directory does not carry yet. The ts values are
        // ten-digit on purpose: `just_below` re-prints seconds without their
        // padding, and a short fixture ts then sorts below its own floor.
        let host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);
        host.seed_history_unlisted("D9", vec![]);
        host.seed_replies(
            "D9",
            "1700000200.0",
            vec![reply("1700000250.0", "1700000200.0", "U8", "the answer")],
        );
        host.follow_thread(
            "acme",
            "D9",
            "1700000200.0",
            thread_owner("forge", None),
            "1700000050.0",
        );

        sweep(&host, &host, "acme").await.expect("the unlisted pass");
        assert!(
            host.delivered().is_empty(),
            "nothing is delivered on a guess: {:?}",
            host.delivered(),
        );
        assert_eq!(
            host.thread_cursor("acme", "D9", "1700000200.0").as_deref(),
            Some("1700000050.0"),
            "the cursor does not advance over a thread whose class is unknown",
        );
        assert_eq!(host.replies_calls(), 1, "the thread is fetched once to judge it");
        assert_eq!(
            host.threads
                .lock()
                .expect("lock")
                .get("acme/D9/1700000200.0")
                .expect("the row survives")
                .dm_class,
            None,
            "and no class is learned from its absence in the listing",
        );

        // The next directory fill names the DM: the same cursor classifies,
        // fetches, and delivers.
        host.seed_history("D9", vec![]);
        *host.conversations_cache.lock().expect("lock") = None;
        sweep_scope(&host, &host, "acme", SweepScope::DirectMessages, DEFAULT_DM_POLL_SECONDS)
            .await
            .expect("the classified pass");
        assert!(
            host.delivered()
                .iter()
                .any(|message| message.conversation == "D9" && message.ts == "1700000250.0"),
            "the reply lands once the listing names the DM: {:?}",
            host.delivered(),
        );
        assert_eq!(
            host.threads
                .lock()
                .expect("lock")
                .get("acme/D9/1700000200.0")
                .expect("the row")
                .dm_class,
            Some(true),
            "and the listing's verdict is written on the row, so a later cache gap cannot unlearn it",
        );
    }

    /// **A partial read of an unclassified thread holds every cursor.** The
    /// first walk is cut by the replies slice before any listing names the
    /// class: nothing is handed over, and neither the delivery cursor nor a
    /// page cursor may move - a page cursor would resume behind replies that
    /// still have no class verdict.
    #[tokio::test]
    async fn a_first_walk_cut_before_the_class_is_known_writes_no_page_cursor() {
        let host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);
        host.seed_history_unlisted("D9", vec![]);
        let pages: Vec<Vec<SlackHistoryMessage>> = (0..10)
            .map(|n| vec![reply(&format!("{}.0", 200 + n), "1700000200.0", "U8", "a reply")])
            .collect();
        host.seed_replies_pages("D9", "1700000200.0", pages);
        host.follow_thread(
            "acme",
            "D9",
            "1700000200.0",
            thread_owner("forge", None),
            "1700000050.0",
        );

        sweep(&host, &host, "acme").await.expect("the unclassified pass");

        assert!(host.delivered().is_empty(), "nothing is delivered on a guess");
        assert_eq!(
            host.reply_resume("acme", "D9", "1700000200.0").expect("the resume mark"),
            None,
            "no page cursor is written before the class is known",
        );
        assert_eq!(
            host.replies_calls(),
            thread_walk_budget(5, SweepScope::Conversations),
            "the slice bounds the read",
        );
    }

    /// **The unclassified hold is bounded by the listing's TTL.** A
    /// conversation the directory has not named for a whole TTL is not a DM
    /// it would have carried, so the page cursor persists as a channel's
    /// would instead of the walk re-reading the same slice every cycle.
    #[tokio::test]
    async fn an_unclassified_partial_read_persists_after_the_listing_ttl() {
        let host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);
        host.seed_history_unlisted("D9", vec![]);
        let pages: Vec<Vec<SlackHistoryMessage>> = (0..10)
            .map(|n| vec![reply(&format!("{}.0", 200 + n), "1700000200.0", "U8", "a reply")])
            .collect();
        host.seed_replies_pages("D9", "1700000200.0", pages);
        host.follow_thread(
            "acme",
            "D9",
            "1700000200.0",
            thread_owner("forge", None),
            "1700000050.0",
        );
        host.unclassified.lock().expect("lock").insert(
            "acme/D9/1700000200.0".to_owned(),
            std::time::Instant::now()
                .checked_sub(CONVERSATION_TTL + Duration::from_secs(1))
                .expect("the clock is past the TTL"),
        );

        sweep(&host, &host, "acme").await.expect("the bounded pass");

        assert!(host.delivered().is_empty(), "the thread still delivers nothing");
        assert_eq!(
            host.reply_resume("acme", "D9", "1700000200.0").expect("the resume mark"),
            Some(reply_mark(REPLY_MARK_WHOLE, "3")),
            "past the TTL the page cursor persists and the walk stops re-reading it",
        );
    }

    /// **A follow that lands mid-walk holds the cursor for the next pass.**
    /// The destination set is snapshotted before the fetch; an owner added
    /// from the mention pump while the walk delivers has no high-water, so
    /// advancing the shared cursor would put these replies above it forever.
    #[tokio::test]
    async fn a_follow_landing_mid_walk_holds_the_cursor_for_the_next_pass() {
        let host = FakeHost::with_subscriptions(vec![
            sub_conversation_owned_by("acme", "forge", Some("tester"), "C1"),
            sub_conversation_owned_by("acme", "forge", Some("thread"), "C1"),
        ]);
        host.set_watermark("acme", "C1", "300.0");
        host.seed_history("C1", vec![]);
        host.seed_replies(
            "C1",
            "1700000200.0",
            vec![reply("1700000250.0", "1700000200.0", "U8", "the answer")],
        );
        host.follow_thread(
            "acme",
            "C1",
            "1700000200.0",
            thread_owner("forge", Some("tester")),
            "1700000050.0",
        );
        host.mark_thread_participating("acme", "C1", "1700000200.0");
        let late = thread_owner("forge", Some("thread"));
        *host.follow_on_deliver.lock().expect("lock") =
            Some(("acme/C1/1700000200.0".to_owned(), late.clone()));

        sweep(&host, &host, "acme").await.expect("the walk with a late follow");
        assert!(
            host.delivered().iter().any(|message| message.ts == "1700000250.0"),
            "the owning seat receives the block: {:?}",
            host.delivered(),
        );
        assert_eq!(
            host.thread_cursor("acme", "C1", "1700000200.0").as_deref(),
            Some("1700000050.0"),
            "the cursor holds because a follower was added mid-walk",
        );
        assert_eq!(
            host.thread_delivery(
                "acme",
                "C1",
                "1700000200.0",
                &thread_owner("forge", Some("tester")),
            ),
            Some("1700000250.0".to_owned()),
            "the walk's delivery high-water landed on the row it listed",
        );

        host.delivered.lock().expect("lock").clear();
        host.delivered_owners.lock().expect("lock").clear();
        sweep(&host, &host, "acme").await.expect("the next pass");
        let delivered = host.delivered();
        let owners = host.delivered_owners();
        let late_got = delivered
            .iter()
            .zip(owners.iter())
            .any(|(message, owner)| message.ts == "1700000250.0" && owner == &late);
        assert!(late_got, "the late follower receives the block on the next pass: {owners:?}");
        assert_eq!(
            host.thread_cursor("acme", "C1", "1700000200.0").as_deref(),
            Some("1700000250.0"),
            "and only then does the cursor advance",
        );
    }

    /// **A participating thread in an unnamed conversation clears its page
    /// cursor while the class is unknown.** The pages read are handed to the
    /// participating owner, but a DM subscriber may still be owed them, so
    /// inside the listing's TTL the page position is not persisted.
    #[tokio::test]
    async fn a_participating_unlisted_thread_over_the_slice_clears_its_page_cursor() {
        let host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);
        host.seed_history_unlisted("D9", vec![]);
        let pages: Vec<Vec<SlackHistoryMessage>> = (0..10)
            .map(|n| {
                vec![reply(&format!("{}.0", 1_700_000_201 + n), "1700000200.0", "U8", "a reply")]
            })
            .collect();
        host.seed_replies_pages("D9", "1700000200.0", pages);
        host.follow_thread(
            "acme",
            "D9",
            "1700000200.0",
            thread_owner("forge", None),
            "1700000050.0",
        );
        host.mark_thread_participating("acme", "D9", "1700000200.0");

        sweep(&host, &host, "acme").await.expect("the held pass");

        assert!(
            host.delivered().iter().any(|message| message.ts == "1700000201.0"),
            "the participating thread's pages are handed over: {:?}",
            host.delivered(),
        );
        assert_eq!(
            host.reply_resume("acme", "D9", "1700000200.0").expect("the resume mark"),
            None,
            "inside the TTL the unnamed class still clears the page cursor",
        );
    }

    /// **The delivering arm's unnamed-class hold is bounded too.** Past the
    /// listing's TTL a participating thread in a conversation the directory
    /// never names persists its page cursor and progresses, so the threads
    /// behind it are reached instead of the walk re-reading this slice
    /// forever.
    #[tokio::test]
    async fn a_participating_unlisted_thread_progresses_past_the_ttl() {
        let host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);
        host.seed_history_unlisted("D9", vec![]);
        let pages: Vec<Vec<SlackHistoryMessage>> = (0..7)
            .map(|n| {
                vec![reply(&format!("{}.0", 1_700_000_201 + n), "1700000200.0", "U8", "a reply")]
            })
            .collect();
        host.seed_replies_pages("D9", "1700000200.0", pages);
        host.seed_replies(
            "D9",
            "1700000300.0",
            vec![reply("1700000301.0", "1700000300.0", "U8", "the later thread")],
        );
        host.follow_thread(
            "acme",
            "D9",
            "1700000200.0",
            thread_owner("forge", None),
            "1700000050.0",
        );
        host.follow_thread(
            "acme",
            "D9",
            "1700000300.0",
            thread_owner("forge", None),
            "1700000050.0",
        );
        host.mark_thread_participating("acme", "D9", "1700000200.0");
        host.mark_thread_participating("acme", "D9", "1700000300.0");
        host.unclassified.lock().expect("lock").insert(
            "acme/D9/1700000200.0".to_owned(),
            std::time::Instant::now()
                .checked_sub(CONVERSATION_TTL + Duration::from_secs(1))
                .expect("the clock is past the TTL"),
        );

        sweep(&host, &host, "acme").await.expect("the first pass");
        assert_eq!(
            host.reply_resume("acme", "D9", "1700000200.0").expect("the resume mark"),
            Some(reply_mark(REPLY_MARK_WHOLE, "3")),
            "past the TTL the page cursor persists instead of clearing",
        );

        let mut later_delivered = false;
        for _ in 0..6 {
            sweep(&host, &host, "acme").await.expect("a resuming pass");
            if host.delivered().iter().any(|message| message.ts == "1700000301.0") {
                later_delivered = true;
                break;
            }
        }
        assert!(
            later_delivered,
            "the walk progresses past the thread and reaches the one behind it: {:?}",
            host.delivered(),
        );
        assert!(
            host.thread_cursor("acme", "D9", "1700000200.0")
                .is_some_and(|cursor| cursor.as_str() > "1700000200.0"),
            "past the TTL the shared cursor advances, so the idle prune sees the thread as live: \
             {:?}",
            host.thread_cursor("acme", "D9", "1700000200.0"),
        );
    }

    /// **A failed thread-generation read names its cause and repeats at
    /// debug.** The batch's high-water and edit writes bind to the row
    /// through that read, and a store error must not read as "no row".
    #[tokio::test]
    async fn a_failed_generation_read_warns_once_and_repeats_at_debug() {
        let host =
            FakeHost::with_subscriptions(vec![sub_channel("acme", "C1", SlackWatchMode::All)]);
        host.set_watermark("acme", "C1", "050.0");
        let root =
            SlackHistoryMessage { text: "root".to_owned(), ..parent_with_replies("100.0", 2) };
        host.seed_history("C1", vec![root.clone()]);
        let mut corrected = reply("200.1", "100.0", "U8", "a reply");
        corrected.edited = Some("200.5".to_owned());
        host.seed_replies(
            "C1",
            "100.0",
            vec![
                root,
                // The user's own reply makes the thread theirs, which is what
                // lets the batch carry its replies to the subscription; the
                // edited reply drives the batch's edit-stamp arm too.
                history_message("150.0", "U1", "the user's own reply"),
                corrected,
            ],
        );
        host.fail_thread_generation.store(true, std::sync::atomic::Ordering::SeqCst);

        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        sweep(&host, &host, "acme").await.expect("the first pass");
        // The second pass counts on its own: the first pass's second arm
        // already emits a debug line, so an unqualified count would pass
        // with the repeat silent.
        let first_pass_len = capture.0.lock().expect("lock").len();
        // Reset the window so the batch path runs again and the repeat shows,
        // and let the delivery memory lapse: the failed generation read wrote
        // no high-water, so a later run really does re-attempt both writes.
        host.set_watermark("acme", "C1", "050.0");
        host.forget_deliveries();
        sweep(&host, &host, "acme").await.expect("the second pass");

        let bytes = capture.0.lock().expect("lock");
        let log = String::from_utf8_lossy(&bytes).into_owned();
        let second =
            String::from_utf8_lossy(&bytes[first_pass_len.min(bytes.len())..]).into_owned();
        let level_lines = |level: &str| {
            log.lines()
                .filter(|line| {
                    line.contains(level) && line.contains("slack_thread_generation_read_failed")
                })
                .count()
        };
        assert_eq!(level_lines("WARN"), 1, "one warn across two failing passes: {log}");
        let second_debug = second
            .lines()
            .filter(|line| {
                line.contains("DEBUG") && line.contains("slack_thread_generation_read_failed")
            })
            .count();
        // The first pass attempted both arms. The walk's own advance then
        // moved the edit mark, so the second pass has nothing left to
        // advance there and reads no generation for it; the delivery arm
        // still re-attempts its write and repeats at debug.
        assert_eq!(second_debug, 1, "the still-due arm repeats at debug: {second}");
        assert!(log.contains("conversation=C1"), "the line names the conversation: {log}");
        assert!(log.contains("parent=100.0"), "and the thread: {log}");
        assert!(
            log.contains("its delivery high-water is not advanced"),
            "the delivery arm is exercised: {log}",
        );
        assert!(
            log.contains("its edit stamp is not advanced"),
            "the edit-stamp arm is exercised too: {log}",
        );
    }

    /// **The unnamed-class wait is named once per thread, on the target the
    /// operator's per-pass read carries.** The defaults drop the plain
    /// crate target's debug lines; the budget target is where the sweep's
    /// arithmetic is read.
    #[tokio::test]
    async fn the_unclassified_wait_is_named_once_per_thread() {
        let host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);
        host.seed_history_unlisted("D9", vec![]);
        host.seed_replies(
            "D9",
            "1700000200.0",
            vec![reply("1700000250.0", "1700000200.0", "U8", "a reply")],
        );
        host.follow_thread(
            "acme",
            "D9",
            "1700000200.0",
            thread_owner("forge", None),
            "1700000050.0",
        );
        // Participating, so the delivering arm the line moved to runs too.
        host.mark_thread_participating("acme", "D9", "1700000200.0");

        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        sweep(&host, &host, "acme").await.expect("the first pass");
        sweep(&host, &host, "acme").await.expect("the second pass");

        let log = String::from_utf8_lossy(&capture.0.lock().expect("lock")).into_owned();
        let lines: Vec<&str> =
            log.lines().filter(|line| line.contains("slack_thread_unclassified")).collect();
        assert_eq!(lines.len(), 1, "the wait is named once per thread: {log}");
        let line = lines.first().expect("the named line");
        assert!(line.contains("DEBUG"), "the line is emitted at debug: {line}");
        assert!(
            line.contains("forge_tools::slack::budget"),
            "on the target the default filter carries: {line}",
        );
        assert!(line.contains("workspace=\"acme\""), "the line names the workspace: {line}");
        assert!(line.contains("conversation=D9"), "the line names the conversation: {line}");
        assert!(line.contains("parent=1700000200.0"), "and the thread: {line}");
        assert!(line.contains("hold_secs=60"), "and states the hold's bound: {line}");
    }

    /// **A parked socket event still anchors its thread.** The reply's
    /// parent is outside the newest history page, so the sweep's window
    /// never sees it; the event is the only path. A delivery that answers
    /// Held (a park, or a routed prompt) must still write the row, or every
    /// later reply in the thread is invisible (#3284, judge L1).
    #[tokio::test]
    async fn a_parked_socket_reply_anchors_a_parent_outside_the_page() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        host.set_user_id(Some("U-me".to_owned()));
        host.delivery_held.store(true, std::sync::atomic::Ordering::SeqCst);
        let mut reply = socket_message("C1", "channel", "100.1", "U9", "in the thread");
        reply.thread_ts = Some("90.0".to_owned());

        let handed =
            handle_event(&host, &host, "acme", SocketEvent::Message(reply)).await.expect("handled");

        assert_eq!(handed, 1, "a parked destination is handed the event now");
        assert!(
            host.threads.lock().expect("lock").contains_key("acme/C1/90.0"),
            "the held reply's thread is anchored for the walk",
        );
    }

    /// **The pass hands the claim the thread's outstanding corrections.** A
    /// claim settles a thread's shared edit mark only over the whole
    /// outstanding set, so the pump must carry every correction its
    /// read-through threads owe - not just the replies this block hands
    /// over (#3284).
    #[tokio::test]
    async fn a_sweep_carries_the_outstanding_corrections_on_the_delivery() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        host.set_user_id(Some("U-me".to_owned()));
        host.set_watermark("acme", "C1", "300.0");
        host.seed_history("C1", vec![parent_with_replies("400.0", 1)]);
        // The user is in the thread, so the batch reads it through - the
        // read-through both collects the corrections and proves the block
        // carried every reply. The edited reply is a ledgered own post, so
        // the block refuses to deliver it back while the correction stays
        // in the read-through set.
        let mut fixed = reply("420.0", "400.0", "U8", "the fix");
        fixed.edited = Some("430.0".to_owned());
        let mine = reply("425.0", "400.0", "U-me", "mine");
        host.seed_replies("C1", "400.0", vec![fixed, mine]);
        host.record_own_post("acme", "C1", "420.0", Some(thread_owner("forge", Some("tester"))));

        sweep(&host, &host, "acme").await.expect("the sweep");

        let carried = host.delivery_corrections();
        assert_eq!(carried.len(), 1, "one block was delivered");
        assert!(
            carried[0].iter().any(|correction| correction.parent_ts == "400.0"
                && correction.reply_ts == "420.0"
                && correction.edit_ts == "430.0"),
            "the outstanding correction is carried on the claim: {carried:?}",
        );
        // **The carried set is the pump's thread_corrections, not the
        // block's own messages.** The edited reply is the user's own post,
        // which the batch refuses to deliver back: it is absent from the
        // delivered block while its correction is still carried, so a
        // settlement reading only `edit_corrections(&messages)` would miss
        // it.
        assert!(
            host.delivered().iter().all(|message| message.ts != "420.0"),
            "the destination's own post is not delivered: {:?}",
            host.delivered(),
        );
    }

    /// **A parked delete and reaction are handed now.** The event count is
    /// the destinations handed the notice (a Held park counts, an
    /// already-delivered duplicate does not), on the delete and reaction
    /// paths as on a message (#3284).
    #[tokio::test]
    async fn a_parked_delete_and_reaction_are_handed_now() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        host.set_user_id(Some("U-me".to_owned()));
        host.delivery_held.store(true, std::sync::atomic::Ordering::SeqCst);

        let handed = handle_event(
            &host,
            &host,
            "acme",
            SocketEvent::Deleted {
                channel: "C1".to_owned(),
                ts: "100.1".to_owned(),
                previous: None,
            },
        )
        .await
        .expect("handled");
        assert_eq!(handed, 1, "a parked delete is handed to its destination now");

        let handed = handle_event(
            &host,
            &host,
            "acme",
            SocketEvent::Reaction {
                channel: "C1".to_owned(),
                ts: "100.1".to_owned(),
                name: "eyes".to_owned(),
                actor: Some("U9".to_owned()),
                added: true,
            },
        )
        .await
        .expect("handled");
        assert_eq!(handed, 1, "a parked reaction is handed to its destination now");
    }

    /// **A held block still anchors its thread.** The anchor used to be
    /// gated on `dispatched`, which is empty for every production answer (a
    /// park, or a routed prompt waiting to start), so a reply whose parent
    /// sits outside the newest history page wrote no thread row - and later
    /// replies in that thread were never walked (#3284, judge L1).
    #[tokio::test]
    async fn a_held_block_anchors_a_parent_outside_the_history_page() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        host.set_watermark("acme", "C1", "300.0");
        host.seed_history("C1", vec![reply("400.0", "100.0", "U8", "a reply")]);
        host.delivery_held.store(true, std::sync::atomic::Ordering::SeqCst);

        sweep(&host, &host, "acme").await.expect("the held pass");

        assert!(
            host.threads.lock().expect("lock").contains_key("acme/C1/100.0"),
            "the held reply's thread is followed even though its parent is not in the page",
        );
        assert!(host.delivered().is_empty(), "and nothing was handed over yet");
    }

    /// **A message another hand-off holds in flight is not a delivery.** The
    /// walk must hold the shared cursor over it even when this call
    /// dispatched part of the block, or the message the other hand-off may
    /// still fail to deliver sits below the cursor forever.
    #[tokio::test]
    async fn a_claim_held_elsewhere_holds_the_thread_cursor() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        host.set_watermark("acme", "C1", "300.0");
        host.seed_history("C1", vec![]);
        host.seed_replies(
            "C1",
            "1700000200.0",
            vec![reply("1700000250.0", "1700000200.0", "U8", "the answer")],
        );
        host.follow_thread(
            "acme",
            "C1",
            "1700000200.0",
            thread_owner("forge", Some("tester")),
            "1700000050.0",
        );
        host.mark_thread_participating("acme", "C1", "1700000200.0");
        host.delivery_held.store(true, std::sync::atomic::Ordering::SeqCst);

        sweep(&host, &host, "acme").await.expect("the held pass");
        assert_eq!(
            host.thread_cursor("acme", "C1", "1700000200.0").as_deref(),
            Some("1700000050.0"),
            "the claimed-elsewhere block holds the shared cursor",
        );

        host.delivery_held.store(false, std::sync::atomic::Ordering::SeqCst);
        sweep(&host, &host, "acme").await.expect("the committed pass");
        assert_eq!(
            host.thread_cursor("acme", "C1", "1700000200.0").as_deref(),
            Some("1700000250.0"),
            "once the claim is a committed delivery, the cursor advances",
        );
    }

    /// **A reply another hand-off holds caps this owner's high-water below
    /// it.** The block dispatches the replies below the claim and holds the
    /// ones at or above it; recording a high-water above a held reply would
    /// filter that reply out of every later walk if the holding hand-off
    /// failed with its own retry gone.
    #[tokio::test]
    async fn a_held_reply_caps_the_owners_high_water_below_it() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        host.set_watermark("acme", "C1", "300.0");
        host.seed_history("C1", vec![]);
        host.seed_replies(
            "C1",
            "1700000200.0",
            vec![
                reply("1700000250.0", "1700000200.0", "U8", "dispatched"),
                reply("1700000260.0", "1700000200.0", "U8", "held elsewhere"),
                reply("1700000270.0", "1700000200.0", "U8", "held elsewhere too"),
            ],
        );
        host.follow_thread(
            "acme",
            "C1",
            "1700000200.0",
            thread_owner("forge", Some("tester")),
            "1700000050.0",
        );
        host.mark_thread_participating("acme", "C1", "1700000200.0");
        // The claim sits in the middle of the block: the newest dispatched
        // reply is above it, which is the shape a floor cannot express.
        *host.held_ts.lock().expect("lock") = Some("1700000260.0".to_owned());

        sweep(&host, &host, "acme").await.expect("the partially held pass");

        assert_eq!(
            host.thread_delivery(
                "acme",
                "C1",
                "1700000200.0",
                &thread_owner("forge", Some("tester")),
            )
            .as_deref(),
            Some("1700000250.0"),
            "the high-water stops below the reply another hand-off holds",
        );
        assert_eq!(
            host.thread_cursor("acme", "C1", "1700000200.0").as_deref(),
            Some("1700000050.0"),
            "and the shared cursor holds over the claim",
        );

        // The holding hand-off failed and its retry is gone: the next walk
        // is the only path left to the held reply.
        *host.held_ts.lock().expect("lock") = None;
        sweep(&host, &host, "acme").await.expect("the released pass");

        for ts in ["1700000260.0", "1700000270.0"] {
            assert!(
                host.delivered().iter().any(|message| message.ts == ts),
                "the held reply {ts} is re-offered and delivered: {:?}",
                host.delivered(),
            );
        }
        assert_eq!(
            host.thread_cursor("acme", "C1", "1700000200.0").as_deref(),
            Some("1700000270.0"),
            "the cursor advances once the whole block is committed",
        );
    }

    /// **A partial read whose destination set grew mid-read clears its page
    /// cursor.** The late follower has no high-water, so a page cursor kept
    /// here would resume behind pages it never received.
    #[tokio::test]
    async fn a_partial_read_with_a_mid_walk_follow_clears_its_page_cursor() {
        let host = FakeHost::with_subscriptions(vec![
            sub_conversation_owned_by("acme", "forge", Some("tester"), "C1"),
            sub_conversation_owned_by("acme", "forge", Some("thread"), "C1"),
        ]);
        host.set_watermark("acme", "C1", "300.0");
        host.seed_history("C1", vec![]);
        let pages: Vec<Vec<SlackHistoryMessage>> = (0..10)
            .map(|n| {
                vec![reply(&format!("{}.0", 1_700_000_201 + n), "1700000200.0", "U8", "a reply")]
            })
            .collect();
        host.seed_replies_pages("C1", "1700000200.0", pages);
        host.follow_thread(
            "acme",
            "C1",
            "1700000200.0",
            thread_owner("forge", Some("tester")),
            "1700000050.0",
        );
        host.mark_thread_participating("acme", "C1", "1700000200.0");
        *host.follow_on_deliver.lock().expect("lock") =
            Some(("acme/C1/1700000200.0".to_owned(), thread_owner("forge", Some("thread"))));

        sweep(&host, &host, "acme").await.expect("the partial pass");

        assert!(
            host.delivered().iter().any(|message| message.ts == "1700000201.0"),
            "the pages read are handed over: {:?}",
            host.delivered(),
        );
        assert_eq!(
            host.reply_resume("acme", "C1", "1700000200.0").expect("the resume mark"),
            None,
            "the mid-walk follower clears the page cursor",
        );
    }

    /// **A DirectMessages subscriber is a destination of every DM thread.**
    /// A DM row anchored by a mention's follow carries only the mention
    /// owner; the walk routes by owners ∪ participants, so without unioning
    /// the DM class in, the subscriber that asked for every DM would never
    /// see the thread's replies.
    #[tokio::test]
    async fn a_dm_class_subscriber_receives_a_thread_row_anchored_by_a_mention() {
        let mut mention_owner = sub_mentions("acme");
        mention_owner.project = "mentions-project".to_owned();
        let host = FakeHost::with_subscriptions(vec![mention_owner, sub_dm("acme")]);
        host.set_watermark("acme", "D1", "300.0");
        host.seed_history("D1", vec![]);
        host.seed_replies("D1", "100.0", vec![reply("250.0", "100.0", "U8", "a reply")]);
        host.seed_thread(
            "acme",
            "D1",
            "100.0",
            "050.0",
            vec![thread_owner("mentions-project", None)],
            Vec::new(),
        );

        sweep_scope(&host, &host, "acme", SweepScope::DirectMessages, DEFAULT_DM_POLL_SECONDS)
            .await
            .expect("the DM pass");

        let owners = host.delivered_owners();
        assert!(
            owners.iter().any(|owner| owner.project == "forge" && owner.team_role.is_none()),
            "the DM subscriber receives the thread even though it owns no row: {owners:?}",
        );
    }

    /// Delivering every thread that had a message would deliver replies from
    /// threads the user is not in - which is every thread in the workspace.
    #[tokio::test]
    async fn a_thread_the_user_is_absent_from_delivers_nothing() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        let parent = parent_with_replies("100.0", 2);
        host.set_watermark("acme", "C1", "050.0");
        host.seed_history("C1", vec![parent.clone()]);
        sweep(&host, &host, "acme").await.expect("trigger sweep");

        host.seed_history("C1", vec![]);
        host.seed_replies(
            "C1",
            "100.0",
            vec![
                parent,
                history_message("105.0", "U9", "one"),
                reply("150.0", "100.0", "U8", "two"),
            ],
        );
        sweep(&host, &host, "acme").await.expect("follow-up sweep");

        assert!(
            !host.delivered().iter().any(|message| message.ts == "150.0"),
            "a thread the user is not in stays silent: {:?}",
            host.delivered(),
        );
    }

    /// Their own reply is usually BEHIND the thread's cursor by the time
    /// anyone answers them, which is why the walk reads the whole thread
    /// rather than only the page after the cursor.
    #[tokio::test]
    async fn a_user_reply_behind_the_thread_cursor_still_marks_the_thread() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        let parent = parent_with_replies("100.0", 2);
        host.set_watermark("acme", "C1", "050.0");
        host.seed_history("C1", vec![parent.clone()]);
        sweep(&host, &host, "acme").await.expect("trigger sweep");

        // The thread has moved on since, so the cursor is past their reply.
        // The thread is not yet known to be one they are in, so it is
        // tail-read between whole reads; the interval's whole read is the
        // pass that sees the reply behind the cursor and marks the thread.
        host.advance_thread_cursor("acme", "C1", "100.0", "140.0");
        host.seed_history("C1", vec![]);
        host.seed_replies(
            "C1",
            "100.0",
            vec![
                parent,
                history_message("105.0", "U1", "the user's own reply"),
                reply("150.0", "100.0", "U8", "what was said next"),
            ],
        );
        host.age_thread_full_read("acme", "C1", "100.0", Duration::from_secs(601));
        sweep(&host, &host, "acme").await.expect("follow-up sweep");

        assert!(
            host.delivered().iter().any(|message| message.ts == "150.0"),
            "their reply behind the cursor still puts them in the thread: {:?}",
            host.delivered(),
        );
    }

    /// The sequence that actually happens: a root lands, the user replies in
    /// it from the Slack app minutes later, and someone answers them.
    ///
    /// Nothing anchors the thread on the tick that delivers the root - it has
    /// no replies yet - and history never returns a reply, so by the time they
    /// replies the root is behind the cursor for good. The only place the
    /// thread is visible again is its parent reappearing in the window with
    /// `latest_reply` set, which is what the sweep now reads.
    #[tokio::test]
    async fn an_answer_to_a_root_that_had_no_replies_yet_is_delivered() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        host.set_watermark("acme", "C1", "050.0");
        let root = history_message("100.0", "U1", "deploy is green");
        host.seed_history("C1", vec![root]);
        sweep(&host, &host, "acme").await.expect("the root's sweep");
        assert_eq!(
            host.delivered().first().map(|message| message.ts.as_str()),
            Some("100.0"),
            "their own message is delivered: it is their side of the thread",
        );
        assert!(
            host.followed_threads("acme", "C1").is_empty(),
            "a message with no replies anchors nothing",
        );

        // They reply, and someone answers them.
        let parent = parent_with_latest_reply("100.0", 2, "150.0");
        host.seed_history("C1", vec![parent.clone()]);
        host.seed_replies(
            "C1",
            "100.0",
            vec![
                parent,
                history_message("105.0", "U1", "my own reply"),
                reply("150.0", "100.0", "U8", "the answer"),
            ],
        );
        sweep(&host, &host, "acme").await.expect("the answer's sweep");

        assert!(
            host.delivered().iter().any(|message| message.ts == "150.0"),
            "the answer to their own reply is delivered: {:?}",
            host.delivered(),
        );

        // A thread the user is in is read whole on its own clock, not every
        // tick: an edit moves nothing, so the interval's whole read is the
        // pass that finds one, and between whole reads the window proof
        // spares a quiet thread - the exclusion this change removes was one
        // replies call per participating thread per pass.
        let calls = host.replies_calls();
        sweep(&host, &host, "acme").await.expect("a quiet sweep");
        assert_eq!(
            host.replies_calls(),
            calls,
            "a quiet participating thread costs no call between whole reads",
        );
        host.age_thread_full_read("acme", "C1", "100.0", Duration::from_secs(601));
        sweep(&host, &host, "acme").await.expect("the whole read's sweep");
        assert_eq!(host.replies_calls(), calls + 1, "and the interval's whole read still runs");

        // A later reply still arrives. The whole thread comes back, their own
        // reply included - the thread is known to be one they are in, and that
        // has to be what decides.
        let parent = parent_with_latest_reply("100.0", 3, "170.0");
        host.seed_history("C1", vec![parent.clone()]);
        host.seed_replies(
            "C1",
            "100.0",
            vec![parent, reply("170.0", "100.0", "U8", "the next one")],
        );
        sweep(&host, &host, "acme").await.expect("another sweep");

        assert!(
            host.delivered().iter().any(|message| message.ts == "170.0"),
            "a thread the user is already known to be in keeps delivering: {:?}",
            host.delivered(),
        );
    }

    /// A thread the user started is one they are in, and Slack subscribes them
    /// to its replies. Their own message is delivered now, and the colleague
    /// answering it must arrive too.
    #[tokio::test]
    async fn a_colleagues_reply_under_the_users_own_message_is_delivered() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        let mut mine = parent_with_replies("100.0", 1);
        mine.user = Some("U1".to_owned());
        host.set_watermark("acme", "C1", "050.0");
        host.seed_history("C1", vec![mine.clone()]);
        sweep(&host, &host, "acme").await.expect("trigger sweep");
        assert_eq!(
            host.delivered().first().map(|message| message.ts.as_str()),
            Some("100.0"),
            "their own message is delivered",
        );

        host.seed_history("C1", vec![]);
        host.seed_replies("C1", "100.0", vec![mine, reply("150.0", "100.0", "U8", "the answer")]);
        sweep(&host, &host, "acme").await.expect("follow-up sweep");

        assert!(
            host.delivered().iter().any(|message| message.ts == "150.0"),
            "the answer to their own message arrives: {:?}",
            host.delivered(),
        );
    }

    /// An author Slack knows nothing about is asked about once, not once per
    /// message: that answer is settled, so it is worth keeping.
    #[tokio::test]
    async fn a_settled_absent_author_is_looked_up_once() {
        let host =
            FakeHost::with_subscriptions(vec![sub_channel("acme", "C1", SlackWatchMode::All)]);
        host.set_watermark("acme", "C1", "050.0");
        host.seed_history("C1", vec![history_message("200.0", "U9", "first")]);
        sweep(&host, &host, "acme").await.expect("first sweep");
        assert_eq!(host.user_info_calls(), 1, "one author, one lookup");

        host.seed_history("C1", vec![history_message("400.0", "U9", "a later one")]);
        sweep(&host, &host, "acme").await.expect("second sweep");
        assert_eq!(
            host.user_info_calls(),
            1,
            "and the settled answer is kept, or every message from them costs a call",
        );
    }

    /// A lookup that failed for any reason but a settled one says nothing
    /// about the user, so nothing is kept and the next sweep asks again.
    #[tokio::test]
    async fn a_transient_author_lookup_failure_is_retried_not_kept() {
        let host =
            FakeHost::with_subscriptions(vec![sub_channel("acme", "C1", SlackWatchMode::All)]);
        host.set_watermark("acme", "C1", "050.0");
        host.seed_history("C1", vec![history_message("200.0", "U9", "first")]);
        host.fail_user_info_transiently();

        sweep(&host, &host, "acme").await.expect("a failed lookup is not a failed sweep");
        assert_eq!(host.user_info_calls(), 1, "the author is asked about");
        assert!(
            host.resolved_names().is_empty(),
            "and nothing about them is remembered: {:?}",
            host.resolved_names(),
        );

        host.seed_history("C1", vec![history_message("400.0", "U9", "a later one")]);
        sweep(&host, &host, "acme").await.expect("the next sweep");
        assert_eq!(host.user_info_calls(), 2, "so the next sweep asks again");
    }

    /// Two messages from one author in one tick cost one lookup, failing or
    /// not: the sweep's own memo is what keeps a broken lookup from becoming
    /// a call per message.
    #[tokio::test]
    async fn two_messages_from_a_failing_author_cost_one_lookup() {
        let host =
            FakeHost::with_subscriptions(vec![sub_channel("acme", "C1", SlackWatchMode::All)]);
        host.set_watermark("acme", "C1", "050.0");
        host.seed_history(
            "C1",
            vec![history_message("300.0", "U9", "second"), history_message("200.0", "U9", "first")],
        );
        host.fail_user_info_transiently();

        sweep(&host, &host, "acme").await.expect("sweep");
        assert_eq!(host.user_info_calls(), 1, "one author, one lookup, two messages");
    }

    /// A rate limit on a lookup belongs to the sweep, not to the lookup: the
    /// pump must back off the way it does for every other call.
    #[tokio::test]
    async fn a_rate_limited_author_lookup_is_reported_to_the_pump() {
        let host =
            FakeHost::with_subscriptions(vec![sub_channel("acme", "C1", SlackWatchMode::All)]);
        host.set_watermark("acme", "C1", "050.0");
        host.seed_history("C1", vec![history_message("200.0", "U9", "hello")]);
        host.rate_limit_user_info(Duration::from_secs(9));

        let outcome = sweep(&host, &host, "acme").await.expect("a 429 is not an error");
        assert_eq!(
            outcome.rate_limited,
            Some(Duration::from_secs(9)),
            "a throttled lookup arms the pump's backoff instead of being swallowed",
        );
    }

    /// The identity fetch is a call like any other, so its 429 arms the
    /// pump's backoff too rather than being read as "no name".
    #[tokio::test]
    async fn a_rate_limited_auth_test_is_reported_to_the_pump() {
        let host =
            FakeHost::with_subscriptions(vec![sub_channel("acme", "C1", SlackWatchMode::All)]);
        host.set_watermark("acme", "C1", "050.0");
        let mut message = history_message("200.0", "U1", "hello");
        message.bot_name = Some("Forge".to_owned());
        host.seed_history("C1", vec![message]);
        host.rate_limit_auth_test(Duration::from_secs(7));

        let outcome = sweep(&host, &host, "acme").await.expect("a 429 is not an error");
        assert_eq!(
            outcome.rate_limited,
            Some(Duration::from_secs(7)),
            "a throttled auth.test arms the pump's backoff instead of being swallowed",
        );
    }

    /// A thread the user is not in is read once when it moves and then left
    /// alone: the cursor advances over what was read even though nothing was
    /// delivered, which is what lets the window's `latest_reply` say the
    /// thread has not moved and cost no call at all.
    #[tokio::test]
    async fn a_thread_the_user_is_not_in_is_read_once_then_left_alone() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        let parent = parent_with_replies("100.0", 2);
        host.set_watermark("acme", "C1", "050.0");
        host.seed_history("C1", vec![parent.clone()]);
        sweep(&host, &host, "acme").await.expect("trigger sweep");
        assert_eq!(host.thread_cursor("acme", "C1", "100.0"), Some("100.0".to_owned()));

        let parent = parent_with_latest_reply("100.0", 2, "150.0");
        host.seed_history("C1", vec![parent.clone()]);
        host.seed_replies(
            "C1",
            "100.0",
            vec![
                parent,
                history_message("105.0", "U9", "one"),
                reply("150.0", "100.0", "U8", "someone else"),
            ],
        );
        sweep(&host, &host, "acme").await.expect("follow-up sweep");
        assert_eq!(
            host.thread_cursor("acme", "C1", "100.0"),
            Some("150.0".to_owned()),
            "the cursor advances over what was read, delivered or not",
        );

        let calls = host.replies_calls();
        sweep(&host, &host, "acme").await.expect("a quiet sweep");
        assert_eq!(host.replies_calls(), calls, "and the thread is not read again until it moves");
    }

    /// The walk's replies are usually from people who posted nothing in the
    /// channel this tick, so their names are resolved the same way a batch's
    /// are. Without that the block drops the author entirely, which is the
    /// defect this work exists to fix, on the one path it makes visible.
    #[tokio::test]
    async fn a_thread_walks_replies_carry_a_resolved_author() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        let parent = parent_with_replies("100.0", 2);
        host.set_watermark("acme", "C1", "050.0");
        host.seed_user_name("U8", "colleague");
        host.seed_history("C1", vec![parent.clone()]);
        seed_user_participation(&host, &parent);
        sweep(&host, &host, "acme").await.expect("trigger sweep");

        host.seed_history("C1", vec![]);
        host.seed_replies(
            "C1",
            "100.0",
            vec![
                parent,
                history_message("105.0", "U1", "the user's own reply"),
                reply("150.0", "100.0", "U8", "what was said next"),
            ],
        );
        sweep(&host, &host, "acme").await.expect("follow-up sweep");

        assert_eq!(
            host.delivered()
                .iter()
                .find(|message| message.ts == "150.0")
                .and_then(|message| message.author.as_deref()),
            Some("colleague"),
            "the reply's author is a name, not the id the block would drop",
        );
    }

    /// The user's reply usually arrives long after the sweep read past the
    /// parent, and history never returns replies - so the parent is below
    /// the conversation cursor forever and the thread's own walk is the only
    /// place either message is ever visible.
    #[tokio::test]
    async fn a_thread_the_user_replies_in_after_the_parent_left_the_page_still_delivers() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        let parent = parent_with_replies("100.0", 1);
        host.set_watermark("acme", "C1", "050.0");
        host.seed_history("C1", vec![parent.clone()]);
        host.seed_replies("C1", "100.0", vec![parent.clone()]);
        sweep(&host, &host, "acme").await.expect("trigger sweep");
        assert_eq!(host.delivered().len(), 1, "the parent itself is delivered");

        // Nobody was in the thread when it was delivered. The user replies
        // afterwards, and someone answers them.
        host.seed_history("C1", vec![]);
        host.seed_replies(
            "C1",
            "100.0",
            vec![
                parent,
                reply("150.0", "100.0", "U1", "my own reply"),
                reply("160.0", "100.0", "U8", "the answer"),
            ],
        );
        sweep(&host, &host, "acme").await.expect("follow-up sweep");

        assert!(
            host.delivered().iter().any(|message| message.ts == "160.0"),
            "the answer to the user's own reply is delivered: {:?}",
            host.delivered(),
        );
    }

    /// Pin the user into a thread's replies before a trigger sweep. A
    /// parent reporting replies it does not have is a shape Slack never
    /// sends, and it is the replies fetch that tells the sweep the user is
    /// in the thread.
    fn seed_user_participation(host: &FakeHost, parent: &SlackHistoryMessage) {
        host.seed_replies(
            "C1",
            &parent.ts,
            vec![parent.clone(), history_message("105.0", "U1", "the user's own reply")],
        );
    }

    /// The search path sends a handle alongside the id, and the mention
    /// sweep has it for free.
    #[tokio::test]
    async fn a_mention_delivers_the_username_slack_sent() {
        let host = FakeHost::with_subscriptions(vec![sub_mentions("acme")]);
        let mut hit = search_match("200.1", "C1", "ping <@U1>");
        hit.username = Some("architect".to_owned());
        host.seed_search(vec![hit]);

        sweep_mentions(&host, &host, "acme").await.expect("sweep");
        assert_eq!(
            host.delivered()[0].author.as_deref(),
            Some("architect"),
            "the handle Slack sent is what the block shows",
        );
    }

    /// The user writes to themselves from the Slack app, so the search hit's
    /// `username` can be the app's name - the same `Forge: ...` label the
    /// conversation path already refuses for that id. Their own id is
    /// recognised before the wire's handle is believed, and the sweep asks
    /// `auth.test` once however many of their own mentions it carries.
    #[tokio::test]
    async fn the_users_own_mention_takes_their_name_over_the_apps() {
        let host = FakeHost::with_subscriptions(vec![sub_mentions("acme")]);
        let mut first = search_match("300.2", "C1", "note to self <@U1>");
        first.user = Some("U1".to_owned());
        first.username = Some("Forge".to_owned());
        let mut second = search_match("200.1", "C2", "another <@U1>");
        second.user = Some("U1".to_owned());
        second.username = Some("Forge".to_owned());
        host.seed_search(vec![first, second]);

        sweep_mentions(&host, &host, "acme").await.expect("sweep");

        let delivered = host.delivered();
        assert_eq!(delivered.len(), 2, "both of their own mentions arrive");
        assert!(
            delivered.iter().all(|message| message.author.as_deref() == Some("tester")),
            "their own mentions carry their handle, not the app's name: {delivered:?}",
        );
        assert_eq!(host.auth_test_calls(), 1, "one identity for the sweep, not one per hit");
    }

    /// A conversation's message carries a bare id, so the name has to be
    /// looked up - once per user, since a lookup is a call.
    #[tokio::test]
    async fn a_conversation_message_resolves_its_author_once_per_user() {
        let host =
            FakeHost::with_subscriptions(vec![sub_channel("acme", "C1", SlackWatchMode::All)]);
        host.set_watermark("acme", "C1", "050.0");
        host.seed_user_name("U9", "alex");
        host.seed_history(
            "C1",
            vec![history_message("300.0", "U9", "second"), history_message("200.0", "U9", "first")],
        );

        sweep(&host, &host, "acme").await.expect("sweep");

        let delivered = host.delivered();
        assert_eq!(delivered.len(), 2, "both messages are delivered");
        assert!(
            delivered.iter().all(|message| message.author.as_deref() == Some("alex")),
            "each carries the resolved handle: {delivered:?}",
        );
        assert_eq!(host.user_info_calls(), 1, "the second message costs no lookup");
    }

    /// A bot's name rides the message itself, so it costs nothing at all.
    #[tokio::test]
    async fn a_bot_message_takes_its_name_from_the_payload() {
        let host =
            FakeHost::with_subscriptions(vec![sub_channel("acme", "C1", SlackWatchMode::All)]);
        host.set_watermark("acme", "C1", "050.0");
        let mut message = history_message("300.0", "U0ATEK2EAGP", "transfer");
        message.bot_name = Some("architect2".to_owned());
        host.seed_history("C1", vec![message]);

        sweep(&host, &host, "acme").await.expect("sweep");

        assert_eq!(
            host.delivered()[0].author.as_deref(),
            Some("architect2"),
            "a bot names itself, and the block shows that",
        );
        assert_eq!(host.user_info_calls(), 0, "a bot's name is free");
    }

    /// The user posts from the Slack app, so their message carries the app's
    /// `bot_profile`. Believing it labels their words with the app's name, so
    /// their own id is recognised first and the name comes from `auth.test`.
    #[tokio::test]
    async fn the_users_own_message_takes_their_name_over_the_apps() {
        let host = FakeHost::with_subscriptions(vec![
            sub_channel("acme", "C1", SlackWatchMode::All),
            sub_channel("acme", "C2", SlackWatchMode::All),
        ]);
        host.set_watermark("acme", "C1", "050.0");
        host.set_watermark("acme", "C2", "050.0");
        let mut first = history_message("200.0", "U1", "once I do e2e testing, we should be good");
        first.bot_name = Some("Forge".to_owned());
        let mut second = history_message("300.0", "U1", "then production");
        second.bot_name = Some("Forge".to_owned());
        // Each window reaches back past the cursor, so one call covers each
        // conversation: the history slice is three calls, and a window plus
        // a cursor walk for the second would defer it.
        host.seed_history("C1", vec![first, history_message("050.0", "U9", "old")]);
        host.seed_history("C2", vec![second, history_message("050.0", "U9", "old")]);

        sweep(&host, &host, "acme").await.expect("sweep");

        let delivered = host.delivered();
        assert_eq!(delivered.len(), 2, "both conversations are delivered");
        assert!(
            delivered.iter().all(|message| message.author.as_deref() == Some("tester")),
            "their own messages carry their handle, not the app's name: {delivered:?}",
        );
        assert_eq!(
            host.auth_test_calls(),
            1,
            "one identity for the sweep, not one per message or per conversation",
        );
        assert_eq!(host.user_info_calls(), 0, "their own handle costs no users.info call");
    }

    /// The name a good `auth.test` gave is kept on the host, so a later
    /// sweep whose call blips still shows their handle rather than the app's.
    #[tokio::test]
    async fn a_later_failed_auth_test_keeps_the_name_already_learned() {
        let host =
            FakeHost::with_subscriptions(vec![sub_channel("acme", "C1", SlackWatchMode::All)]);
        host.set_watermark("acme", "C1", "050.0");
        let mut first = history_message("200.0", "U1", "first");
        first.bot_name = Some("Forge".to_owned());
        host.seed_history("C1", vec![first]);
        sweep(&host, &host, "acme").await.expect("first sweep");
        assert_eq!(
            host.delivered().last().and_then(|message| message.author.as_deref()),
            Some("tester"),
            "the first sweep learns their handle",
        );

        host.fail_auth_test_transiently();
        let mut second = history_message("300.0", "U1", "second");
        second.bot_name = Some("Forge".to_owned());
        host.seed_history("C1", vec![second]);
        sweep(&host, &host, "acme").await.expect("second sweep");
        assert_eq!(
            host.delivered().last().and_then(|message| message.author.as_deref()),
            Some("tester"),
            "a failed auth.test does not bring the app's name back; the host remembers theirs",
        );
    }

    /// An author the token cannot look up keeps no name, so the block falls
    /// back to dropping the id rather than inventing one.
    #[tokio::test]
    async fn an_unresolvable_author_keeps_no_name() {
        let host =
            FakeHost::with_subscriptions(vec![sub_channel("acme", "C1", SlackWatchMode::All)]);
        host.set_watermark("acme", "C1", "050.0");
        host.seed_history("C1", vec![history_message("300.0", "U9", "hello")]);

        sweep(&host, &host, "acme").await.expect("sweep");

        assert_eq!(host.delivered()[0].author, None, "no name is invented for a failed lookup");
        assert_eq!(
            host.delivered()[0].user.as_deref(),
            Some("U9"),
            "and the id is still there for the block",
        );
    }

    /// A plain top-level message anchors nothing, or every message would
    /// grow the tracked set.
    #[tokio::test]
    async fn a_plain_message_follows_no_thread() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme", "forge", None, "C1",
        )]);
        host.set_watermark("acme", "C1", "050.0");
        host.seed_history("C1", vec![history_message("100.0", "U9", "plain")]);

        sweep(&host, &host, "acme").await.expect("sweep");
        assert_eq!(host.delivered().len(), 1, "the message itself is delivered");
        assert!(
            host.followed_threads("acme", "C1").is_empty(),
            "a message with no thread and no replies anchors nothing",
        );
    }

    /// A mention inside a thread anchors that thread for the mention
    /// subscription's owner, so the back and forth continues under the
    /// parent.
    #[tokio::test]
    async fn a_mention_in_a_thread_anchors_that_thread() {
        let host = FakeHost::with_subscriptions(vec![sub_mentions("acme")]);
        host.set_watermark("acme", MENTION_CURSOR, "100.0");
        let mut hit = search_match("150.0", "C1", "ping <@U1>");
        hit.thread_ts = Some("99.0".to_owned());
        host.seed_search(vec![hit]);

        sweep_mentions(&host, &host, "acme").await.expect("mention sweep");
        let threads = host.followed_threads("acme", "C1");
        assert_eq!(threads.len(), 1, "the thread of the mention is tracked");
        assert_eq!(threads[0].parent_ts, "99.0");
        assert_eq!(threads[0].owners, vec![thread_owner("forge", None)]);
        assert_eq!(
            host.thread_cursor("acme", "C1", "99.0"),
            Some("150.0".to_owned()),
            "the cursor starts at the mention's ts, never the weeks-old parent",
        );
    }

    /// A caller reading the thread, rather than advancing a cursor, gets the
    /// parent once: Slack repeats it at the top of every page, and the tool's
    /// contract says "parent first, then every reply oldest first".
    #[tokio::test]
    async fn read_thread_returns_the_parent_once_across_pages() {
        let host = FakeHost::with_subscriptions(Vec::new());
        let parent = parent_with_replies("100.0", 2);
        host.seed_replies_pages(
            "C1",
            "100.0",
            vec![
                vec![parent.clone(), history_message("110.0", "U1", "first reply")],
                vec![parent, history_message("120.0", "U1", "second reply")],
            ],
        );

        let thread = read_thread(&host, "C1", "100.0", 200).await.expect("the thread is read");
        let ts: Vec<&str> = thread.iter().map(|message| message.ts.as_str()).collect();
        assert_eq!(
            ts,
            ["100.0", "110.0", "120.0"],
            "the parent appears once and every reply follows it in order",
        );
    }

    /// A thread read stops at the requested count rather than serialising a
    /// whole long thread into one result.
    #[tokio::test]
    async fn read_thread_stops_at_the_limit() {
        let host = FakeHost::with_subscriptions(Vec::new());
        let parent = parent_with_replies("100.0", 2);
        host.seed_replies(
            "C1",
            "100.0",
            vec![
                parent,
                history_message("110.0", "U1", "first reply"),
                history_message("120.0", "U1", "second reply"),
            ],
        );

        let thread = read_thread(&host, "C1", "100.0", 2).await.expect("the thread is read");

        assert_eq!(thread.len(), 2, "the limit bounds the read");
        assert_eq!(thread[1].ts, "110.0", "and keeps the oldest reply that fit");
    }

    /// Slack repeats the parent on every page of a thread (measured live at
    /// limit=3, and again in this PR's captured fixture). The walk must page
    /// to the end, dedupe the parent on each page, and lose nothing at the
    /// boundary.
    #[tokio::test]
    async fn a_thread_walk_pages_to_the_end_deduping_the_parent() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        let parent = parent_with_replies("100.0", 3);
        host.set_watermark("acme", "C1", "050.0");
        host.seed_history("C1", vec![parent.clone()]);
        seed_user_participation(&host, &parent);
        sweep(&host, &host, "acme").await.expect("trigger sweep");

        host.seed_replies_pages(
            "C1",
            "100.0",
            vec![
                vec![
                    parent.clone(),
                    history_message("105.0", "U1", "the user's own reply"),
                    history_message("300.0", "U8", "reply three"),
                ],
                vec![
                    parent,
                    history_message("200.0", "U8", "reply two"),
                    history_message("150.0", "U8", "reply one"),
                ],
            ],
        );
        sweep(&host, &host, "acme").await.expect("follow-up sweep");

        let delivered = host.delivered();
        let seen_ts = |ts: &str| delivered.iter().filter(|message| message.ts == ts).count();
        assert_eq!(seen_ts("100.0"), 1, "the parent is delivered once, never per page");
        assert_eq!(seen_ts("300.0"), 1, "the newest page's reply arrives");
        assert_eq!(seen_ts("200.0"), 1, "the older page's replies arrive too");
        assert_eq!(seen_ts("150.0"), 1, "nothing is lost at the page boundary");
        assert_eq!(
            host.thread_cursor("acme", "C1", "100.0"),
            Some("300.0".to_owned()),
            "the cursor lands on the newest reply",
        );
    }

    /// Replies never appear in history, so this walk is the one path that
    /// sees the agent's own answers to the threads it anchors - and a
    /// ledgered one must not come back, or an agent answering the echo
    /// answers itself. The user's own reply carries no ledger row and arrives.
    #[tokio::test]
    async fn the_thread_walk_refuses_the_agents_ledgered_reply_not_the_users_own() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        let parent = parent_with_replies("100.0", 2);
        host.set_watermark("acme", "C1", "050.0");
        host.seed_history("C1", vec![parent.clone()]);
        seed_user_participation(&host, &parent);
        sweep(&host, &host, "acme").await.expect("trigger sweep");
        host.record_own_post("acme", "C1", "150.0", Some(thread_owner("forge", Some("tester"))));

        host.seed_replies(
            "C1",
            "100.0",
            vec![
                parent,
                history_message("150.0", "U1", "the agent's own reply"),
                history_message("140.0", "U8", "someone else's reply"),
                history_message("160.0", "U1", "what the user typed"),
            ],
        );
        sweep(&host, &host, "acme").await.expect("follow-up sweep");

        let delivered = host.delivered();
        assert!(
            !delivered.iter().any(|message| message.text == "the agent's own reply"),
            "the agent's own reply must not echo back: {delivered:?}",
        );
        assert!(
            delivered.iter().any(|message| message.text == "what the user typed"),
            "the user's own reply is delivered: {delivered:?}",
        );
        assert!(
            delivered.iter().any(|message| message.text == "someone else's reply"),
            "and everyone else's replies still arrive",
        );
    }

    /// #2877, offline: a seat that posted into a thread keeps receiving it
    /// after the channel subscription that anchored the thread is removed.
    /// The owner is pruned with its subscription; the participation row is
    /// what survives it, so quieting a noisy channel no longer makes the
    /// seat unreachable in the threads it is answering.
    #[tokio::test]
    async fn a_seat_keeps_receiving_a_thread_after_its_subscription_is_removed() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        let parent = parent_with_latest_reply("100.0", 2, "150.0");
        host.set_watermark("acme", "C1", "050.0");
        host.seed_history("C1", vec![parent.clone()]);
        host.seed_replies(
            "C1",
            "100.0",
            vec![
                parent,
                // The seat's own answer, posted through forge as the user:
                // this is what joined it to the thread.
                reply("105.0", "100.0", "U1", "the seat's answer"),
                reply("150.0", "100.0", "U8", "a later reply"),
            ],
        );
        // The row the post left behind: the owner anchored it, the seat
        // joined it.
        let seat = thread_owner("forge", Some("tester"));
        host.seed_thread("acme", "C1", "100.0", "105.0", vec![seat.clone()], vec![seat.clone()]);

        // The channel is quieted: the subscription goes, the participation
        // row stays.
        host.clear_subscriptions();
        sweep(&host, &host, "acme").await.expect("the sweep after the unsubscribe");

        assert!(
            host.delivered().iter().any(|message| message.ts == "150.0"),
            "the reply in the thread the seat is in must reach it: {:?}",
            host.delivered(),
        );
        let thread = host.followed_threads("acme", "C1");
        assert_eq!(thread.len(), 1, "the row survives its subscription");
        assert!(thread[0].owners.is_empty(), "the owner is pruned with its subscription");
        assert_eq!(thread[0].participants, vec![seat], "and the participant is what kept it");
    }

    /// With no subscriptions at all, a reply in a thread holding a
    /// participant row is still fetched and delivered - and the sweep leaves
    /// NO conversation cursor behind. Unsubscribe cleared it on purpose so a
    /// later subscriber seeds `now`; a participant walk that re-baselined it
    /// would hand that subscriber the whole gap instead.
    #[tokio::test]
    async fn a_thread_holding_a_participant_is_walked_with_no_subscriptions_at_all() {
        let host = FakeHost::with_subscriptions(Vec::new());
        let parent = parent_with_latest_reply("100.0", 2, "150.0");
        host.seed_history("C1", vec![parent.clone()]);
        host.seed_replies(
            "C1",
            "100.0",
            vec![
                parent,
                reply("105.0", "100.0", "U1", "the seat's answer"),
                reply("150.0", "100.0", "U8", "a later reply"),
            ],
        );
        let seat = thread_owner("forge", Some("tester"));
        host.seed_thread("acme", "C1", "100.0", "105.0", Vec::new(), vec![seat]);

        sweep(&host, &host, "acme").await.expect("a sweep with no subscriptions");

        assert_eq!(
            host.watermark("acme", "C1").expect("watermark"),
            None,
            "a conversation held only by thread rows keeps no cursor, so a later subscribe seeds fresh",
        );
        assert!(
            host.delivered().iter().any(|message| message.ts == "150.0"),
            "and its participant's thread is walked anyway: {:?}",
            host.delivered(),
        );
    }

    /// The gate on that cursor write: a conversation a subscription DOES
    /// cover still baselines its missing cursor, as every subscription has
    /// always relied on.
    #[tokio::test]
    async fn a_subscribed_conversation_still_baselines_its_missing_cursor() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme", "forge", None, "C1",
        )]);
        host.seed_history("C1", vec![history_message("100.0", "U1", "hello")]);

        sweep(&host, &host, "acme").await.expect("sweep");

        assert_eq!(
            host.watermark("acme", "C1").expect("watermark"),
            Some("100.0".to_owned()),
            "a subscribed conversation baselines at its newest message",
        );
    }

    /// A subscription-less conversation that still carries a cursor gets it
    /// CLEARED. Unsubscribe clears it so a later subscriber seeds fresh, and
    /// one left standing - an ephemeral thread's subscription gone at a
    /// restart, a raced clear - would make every tick page the whole gap
    /// from it until the history cap wedged the sweep. The participant's
    /// thread still walks on its own cursor.
    #[tokio::test]
    async fn a_participant_sweep_clears_a_stale_conversation_cursor() {
        let host = FakeHost::with_subscriptions(Vec::new());
        host.set_watermark("acme", "C1", "050.0");
        let parent = parent_with_latest_reply("100.0", 2, "150.0");
        host.seed_history("C1", vec![parent.clone()]);
        host.seed_replies(
            "C1",
            "100.0",
            vec![
                parent,
                reply("105.0", "100.0", "U1", "the seat's answer"),
                reply("150.0", "100.0", "U8", "a later reply"),
            ],
        );
        let seat = thread_owner("forge", Some("tester"));
        host.seed_thread("acme", "C1", "100.0", "105.0", Vec::new(), vec![seat]);

        sweep(&host, &host, "acme").await.expect("sweep");

        assert_eq!(
            host.watermark("acme", "C1").expect("watermark"),
            None,
            "the stale cursor is cleared, so a later subscribe seeds fresh",
        );
        assert!(
            host.delivered().iter().any(|message| message.ts == "150.0"),
            "and the participant's thread still walks: {:?}",
            host.delivered(),
        );
    }

    /// Echo split: a forge post is suppressed for the session that posted it
    /// alone. In a thread with two participants, one seat's post reaches the
    /// other and never comes back to it, so every side reads the thread
    /// whole without answering itself.
    #[tokio::test]
    async fn a_participants_post_reaches_the_other_participant_and_not_itself() {
        let host = FakeHost::with_subscriptions(Vec::new());
        let parent = parent_with_latest_reply("100.0", 2, "200.0");
        host.set_watermark("acme", "C1", "050.0");
        host.seed_history("C1", vec![parent.clone()]);
        host.seed_replies(
            "C1",
            "100.0",
            vec![
                parent,
                reply("150.0", "100.0", "U1", "the agent's post"),
                reply("200.0", "100.0", "U8", "the answer"),
            ],
        );
        let poster = thread_owner("forge", Some("tester"));
        let other = thread_owner("forge", Some("other"));
        host.seed_thread(
            "acme",
            "C1",
            "100.0",
            "140.0",
            Vec::new(),
            vec![poster.clone(), other.clone()],
        );
        host.record_own_post("acme", "C1", "150.0", Some(poster.clone()));

        sweep(&host, &host, "acme").await.expect("sweep");

        let batches = host.batches();
        let texts: Vec<Vec<&str>> = batches
            .iter()
            .map(|batch| batch.iter().map(|message| message.ts.as_str()).collect())
            .collect();
        assert_eq!(
            texts,
            vec![vec!["200.0"], vec!["150.0", "200.0"]],
            "the poster's block omits its own post; the other participant reads the whole thread",
        );
        // And the ledgered ts reached exactly one destination, so an echo
        // cannot slip through under a second owner.
        let delivered = host.delivered();
        let owners = host.delivered_owners();
        let owners_of_post: Vec<&SlackThreadOwner> = delivered
            .iter()
            .zip(owners.iter())
            .filter(|(message, _)| message.ts == "150.0")
            .map(|(_, owner)| owner)
            .collect();
        assert_eq!(owners_of_post, vec![&other], "only the other participant received it");
    }

    /// A participant row is created at the seat's own post, so its first
    /// walk starts there rather than at the thread's beginning: a reply
    /// older than that post is never news.
    #[tokio::test]
    async fn a_new_participant_row_walks_from_its_own_post() {
        let host = FakeHost::with_subscriptions(Vec::new());
        let parent = parent_with_latest_reply("100.0", 2, "200.0");
        host.set_watermark("acme", "C1", "050.0");
        host.seed_history("C1", vec![parent.clone()]);
        host.seed_replies(
            "C1",
            "100.0",
            vec![
                parent,
                reply("120.0", "100.0", "U8", "older than the post"),
                reply("150.0", "100.0", "U1", "the seat's own post"),
                reply("200.0", "100.0", "U8", "a later answer"),
            ],
        );
        let seat = thread_owner("forge", Some("tester"));
        host.seed_thread("acme", "C1", "100.0", "150.0", Vec::new(), vec![seat]);

        sweep(&host, &host, "acme").await.expect("sweep");

        assert_eq!(
            host.delivered().iter().map(|message| message.ts.as_str()).collect::<Vec<_>>(),
            vec!["200.0"],
            "the walk starts at the seat's own post, so nothing below it is re-offered",
        );
    }

    /// The thread walk's failure hold: the block is handed over whole, so a
    /// failure means none of it landed, and any cursor advance would jump
    /// above replies that did not reach every owner.
    #[tokio::test]
    async fn a_thread_walk_failure_holds_the_cursor_at_its_previous_value() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        let parent = parent_with_replies("100.0", 2);
        host.set_watermark("acme", "C1", "050.0");
        host.seed_history("C1", vec![parent.clone()]);
        seed_user_participation(&host, &parent);
        sweep(&host, &host, "acme").await.expect("trigger sweep");
        assert_eq!(host.thread_cursor("acme", "C1", "100.0"), Some("105.0".to_owned()));

        host.seed_replies(
            "C1",
            "100.0",
            vec![
                parent,
                history_message("105.0", "U1", "the user's own reply"),
                history_message("300.0", "U8", "newer reply"),
                history_message("200.0", "U8", "older reply fails"),
            ],
        );
        // Attempts: the trigger (0), then the walk's one block (1) fails.
        host.fail_delivery_at(1);
        sweep(&host, &host, "acme").await.expect("follow-up sweep");

        assert_eq!(
            host.thread_cursor("acme", "C1", "100.0"),
            Some("105.0".to_owned()),
            "the walk's cursor holds below the failed block instead of jumping past it",
        );
    }

    /// Two owners asking to be told are two owners: every Mentions
    /// subscription gets the hit, not whichever sorted first.
    #[tokio::test]
    async fn a_mention_reaches_every_mentions_subscription() {
        let host = FakeHost::with_subscriptions(vec![
            sub_conversation_owned_by("acme", "forge", Some("a"), "C1"),
            {
                let mut sub = sub_mentions("acme");
                sub.team_role = Some("a".to_owned());
                sub
            },
            {
                let mut sub = sub_mentions("acme");
                sub.team_role = Some("b".to_owned());
                sub
            },
        ]);
        host.set_watermark("acme", MENTION_CURSOR, "100.0");
        host.seed_search(vec![search_match("150.0", "C9", "ping <@U1>")]);

        sweep_mentions(&host, &host, "acme").await.expect("sweep");
        let owners: Vec<Option<String>> =
            host.delivered_owners().iter().map(|owner| owner.team_role.clone()).collect();
        assert!(
            owners.iter().any(|role| role.as_deref() == Some("a")),
            "the first owner receives the mention: {owners:?}",
        );
        assert!(
            owners.iter().any(|role| role.as_deref() == Some("b")),
            "the second mention subscription is not starved: {owners:?}",
        );
    }

    /// A ledgered hit is refused for every mention subscriber, and it must
    /// not auto-subscribe or follow a thread either: an agent's own words
    /// that quote a mention were skipped entirely before thread
    /// participation existed, and falling through to the auto-subscribe
    /// would pull a seat back into the channel it just removed.
    #[tokio::test]
    async fn a_ledgered_mention_hit_reaches_no_subscriber_and_subscribes_none() {
        let host = FakeHost::with_subscriptions(vec![
            {
                let mut sub = sub_mentions("acme");
                sub.team_role = Some("a".to_owned());
                sub
            },
            {
                let mut sub = sub_mentions("acme");
                sub.team_role = Some("b".to_owned());
                sub
            },
        ]);
        host.set_watermark("acme", MENTION_CURSOR, "100.0");
        host.seed_search(vec![search_match("150.0", "C9", "mine <@U1>")]);
        host.record_own_post("acme", "C9", "150.0", Some(thread_owner("forge", Some("a"))));

        sweep_mentions(&host, &host, "acme").await.expect("sweep");

        assert!(
            host.delivered().is_empty(),
            "forge's own words reach no mention subscriber: {:?}",
            host.delivered(),
        );
        assert!(
            host.auto_subscribed().is_empty(),
            "and the hit pulls nobody into the conversation: {:?}",
            host.auto_subscribed(),
        );
    }

    /// A participant-only thread in a DM is walked with no subscriptions at
    /// all. The plan widened both sweep scopes, and this pins the DM arm:
    /// a regression there stops delivery for a joined DM thread silently.
    #[tokio::test]
    async fn a_dm_thread_holding_a_participant_is_walked_with_no_subscriptions() {
        let host = FakeHost::with_subscriptions(Vec::new());
        let parent = parent_with_latest_reply("100.0", 2, "150.0");
        host.seed_history("D1", vec![parent.clone()]);
        host.seed_replies(
            "D1",
            "100.0",
            vec![
                parent,
                reply("105.0", "100.0", "U1", "the seat's answer"),
                reply("150.0", "100.0", "U8", "a later reply"),
            ],
        );
        let seat = thread_owner("forge", Some("tester"));
        host.seed_thread("acme", "D1", "100.0", "105.0", Vec::new(), vec![seat]);

        sweep(&host, &host, "acme").await.expect("sweep with no subscriptions");

        assert!(
            host.delivered().iter().any(|message| message.ts == "150.0"),
            "the DM's participant thread is walked: {:?}",
            host.delivered(),
        );
    }

    /// A participant-only thread in a conversation the token's user has left
    /// is swept too: the directory listing cannot be relied on to carry it,
    /// so the thread row itself names the conversation.
    #[tokio::test]
    async fn a_participant_thread_in_an_unlisted_conversation_is_still_walked() {
        let host = FakeHost::with_subscriptions(Vec::new());
        let parent = parent_with_latest_reply("100.0", 2, "150.0");
        host.seed_history_unlisted("C9", vec![parent.clone()]);
        host.seed_replies(
            "C9",
            "100.0",
            vec![
                parent,
                reply("105.0", "100.0", "U1", "the seat's answer"),
                reply("150.0", "100.0", "U8", "a later reply"),
            ],
        );
        host.set_watermark("acme", "C9", "050.0");
        let seat = thread_owner("forge", Some("tester"));
        host.seed_thread("acme", "C9", "100.0", "105.0", Vec::new(), vec![seat]);

        sweep(&host, &host, "acme").await.expect("sweep with no subscriptions");

        assert!(
            host.delivered().iter().any(|message| message.ts == "150.0"),
            "a thread row keeps a left conversation swept: {:?}",
            host.delivered(),
        );
        assert_eq!(
            host.thread_cursor("acme", "C9", "100.0").as_deref(),
            Some("105.0"),
            "participation delivers, but the unnamed class still holds the cursor",
        );
    }

    /// A thread row in a conversation whose history the sweep cannot read
    /// still expires: each failure arm lists the rows on its way out, and
    /// that listing is the only idle prune such a row ever gets.
    #[tokio::test]
    async fn an_unreadable_conversation_still_expires_its_thread_rows() {
        let host = FakeHost::with_subscriptions(Vec::new());
        host.mirror_idle_prune();
        host.seed_history_unlisted("C9", Vec::new());
        host.fail_history_with(
            "C9",
            SlackError::Api {
                method: "conversations.history".to_owned(),
                error: "channel_not_found".to_owned(),
                needed: None,
            },
        );
        let seat = thread_owner("forge", Some("tester"));
        host.seed_thread("acme", "C9", "100.0", "100.0", Vec::new(), vec![seat]);

        sweep(&host, &host, "acme").await.expect("sweep");

        assert!(
            host.thread_cursor("acme", "C9", "100.0").is_none(),
            "the idle row is pruned on the failure path, read without the listing's own prune",
        );
    }

    /// The DM carve-out arm prunes the same way: a DM the user token can
    /// never read must not hold a participant row forever.
    #[tokio::test]
    async fn an_unreadable_dm_still_expires_its_thread_rows() {
        let host = FakeHost::with_subscriptions(Vec::new());
        host.mirror_idle_prune();
        host.seed_history("D1", Vec::new());
        host.fail_history_with(
            "D1",
            SlackError::Api {
                method: "conversations.history".to_owned(),
                error: "channel_not_found".to_owned(),
                needed: None,
            },
        );
        let seat = thread_owner("forge", Some("tester"));
        host.seed_thread("acme", "D1", "100.0", "100.0", Vec::new(), vec![seat]);

        sweep(&host, &host, "acme").await.expect("sweep");

        assert!(
            host.thread_cursor("acme", "D1", "100.0").is_none(),
            "an unreadable DM still expires its thread row, read without the listing's own prune",
        );
    }

    /// Without the id there is no mention query and no participation
    /// signal to read. The sweep fails quiet-but-visible instead.
    #[tokio::test]
    async fn an_unresolved_user_id_skips_the_conversation_sweep() {
        let host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);
        host.set_user_id(None);
        host.seed_history("D1", vec![history_message("300.0", "U9", "pending")]);

        let outcome = sweep(&host, &host, "acme").await.expect("sweep");
        assert_eq!(outcome.delivered, 0, "nothing is delivered half-blind");
        assert!(host.delivered().is_empty(), "the pending window is not swept without the id");
        assert_eq!(
            host.watermark("acme", "D1").expect("watermark"),
            None,
            "and the cursor is untouched, so the next sweep picks the window up",
        );
    }

    /// **One gone conversation does not take the workspace's glyph down.**
    /// A subscribed channel Slack answers `channel_not_found` for is
    /// recorded per conversation and skipped on later passes; the glyph is
    /// the sweep's overall outcome, so the DM class beside it keeps
    /// delivering on a connected row. Pinned through the PUMP, where the
    /// glyph write happens.
    #[tokio::test]
    async fn a_gone_conversation_leaves_the_workspace_glyph_connected() {
        let host = Arc::new(FakeHost::with_subscriptions(vec![
            sub_channel("acme", "C1", SlackWatchMode::All),
            sub_dm("acme"),
        ]));
        FakeHost::set_api_self(&host);
        host.set_watermark("acme", "C1", "050.0");
        // The window reaches back to the cursor, so the one-call slice at
        // this test's 1 s clock needs no cursor walk.
        host.set_watermark("acme", "D1", "100.0");
        host.seed_history(
            "D1",
            vec![history_message("200.0", "U9", "a dm"), history_message("100.0", "U9", "old")],
        );
        host.fail_history_with(
            "C1",
            SlackError::Api {
                method: "conversations.history".to_owned(),
                error: "channel_not_found".to_owned(),
                needed: None,
            },
        );

        let (tx, rx) = oneshot::channel();
        let pump = tokio::spawn(run_workspace_pump(host.clone(), "acme".to_owned(), 1, 1, 0, rx));
        // The DM pump's first pass runs at once and the conversation pump's
        // writes the glyph after one interval; wait for both.
        for _ in 0..60 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            if !host.delivered().is_empty() && host.connected().is_some() {
                break;
            }
        }

        assert!(
            host.delivered().iter().any(|message| message.ts == "200.0"),
            "the DM beside the gone channel still delivers: {:?}",
            host.delivered(),
        );
        assert_eq!(
            host.connected(),
            Some(true),
            "a gone conversation is not the workspace's outcome",
        );

        tx.send(()).expect("signal shutdown");
        tokio::time::timeout(Duration::from_secs(2), pump)
            .await
            .expect("the pump must not outlive its shutdown")
            .expect("no panic");
    }

    /// **A gone conversation is recorded per conversation and skipped.**
    /// The subscribed id stays - the subscription is the user's - but a
    /// conversation the directory no longer names is not read every pass,
    /// and the directory naming it again is the evidence that clears the
    /// verdict.
    #[tokio::test]
    async fn a_gone_conversation_is_skipped_until_the_directory_names_it_again() {
        let host = FakeHost::with_subscriptions(vec![
            sub_channel("acme", "C1", SlackWatchMode::All),
            sub_channel("acme", "C2", SlackWatchMode::All),
        ]);
        host.set_watermark("acme", "C1", "050.0");
        host.fail_history_with(
            "C1",
            SlackError::Api {
                method: "conversations.history".to_owned(),
                error: "channel_not_found".to_owned(),
                needed: None,
            },
        );
        // A participant keeps a followed thread alive in the gone
        // conversation: its replies read would spend a call on the same
        // failure, so the verdict covers the thread walk too.
        host.seed_thread(
            "acme",
            "C1",
            "100.0",
            "150.0",
            Vec::new(),
            vec![thread_owner("forge", None)],
        );
        // A readable channel beside it: a gone conversation must not stop
        // the pass, and its window reaches back to the cursor so it costs
        // one call.
        host.set_watermark("acme", "C2", "100.0");
        host.seed_history(
            "C2",
            vec![
                history_message("200.0", "U9", "the channel beside it"),
                history_message("100.0", "U9", "old"),
            ],
        );
        let c1_reads =
            |host: &FakeHost| host.history_order().iter().filter(|id| id.as_str() == "C1").count();

        sweep(&host, &host, "acme").await.expect("the first pass marks the conversation gone");
        assert_eq!(c1_reads(&host), 1, "the first pass read it once");
        assert!(
            host.delivered()
                .iter()
                .any(|message| message.ts == "200.0" && message.conversation == "C2"),
            "the gone conversation does not stop the pass at it: {:?}",
            host.delivered(),
        );

        // News in the readable channel on the very pass that skips the gone
        // one: a skip that stopped the loop would starve it.
        host.seed_history(
            "C2",
            vec![
                history_message("300.0", "U9", "later news"),
                history_message("200.0", "U9", "the channel beside it"),
                history_message("100.0", "U9", "old"),
            ],
        );
        host.mirror_idle_prune();
        sweep(&host, &host, "acme").await.expect("the second pass skips it");
        assert_eq!(
            c1_reads(&host),
            1,
            "the gone conversation is not read again: {:?}",
            host.history_order(),
        );
        assert!(
            host.delivered()
                .iter()
                .any(|message| message.ts == "300.0" && message.conversation == "C2"),
            "the skip does not stop the pass: the channel behind it is read: {:?}",
            host.delivered(),
        );
        assert_eq!(
            host.replies_calls(),
            0,
            "and its followed thread is not walked: {:?}",
            host.replies_oldest(),
        );
        assert!(
            host.thread_cursor("acme", "C1", "100.0").is_none(),
            "the skip branch still runs the idle prune",
        );
        assert!(
            host.subscriptions("acme").iter().any(|sub| matches!(
                &sub.target,
                SlackSubscriptionTarget::Conversation { id, .. } if id == "C1"
            )),
            "the skipped conversation's subscription is left alone",
        );

        // A restart loses the in-memory verdict, as production does: the
        // conversation is retried once, then skipped again.
        host.restart();
        sweep(&host, &host, "acme").await.expect("the retry after a restart");
        assert_eq!(c1_reads(&host), 2, "the restart costs one more read");
        sweep(&host, &host, "acme").await.expect("the pass after the retry");
        assert_eq!(c1_reads(&host), 2, "and the verdict holds again");

        // The directory names it again: the verdict clears and its news is
        // swept. The listing cache is dropped so the walk sees the fresh
        // directory, the way its TTL would expire in production, and Slack
        // answers the read again.
        host.seed_history("C1", vec![history_message("200.0", "U9", "back again")]);
        host.history_errors.lock().expect("lock").remove("C1");
        *host.conversations_cache.lock().expect("lock") = None;
        sweep(&host, &host, "acme").await.expect("the third pass sweeps it");
        assert!(
            host.delivered()
                .iter()
                .any(|message| message.ts == "200.0" && message.conversation == "C1"),
            "a conversation the directory lists again is swept: {:?}",
            host.delivered(),
        );
        assert!(!host.conversation_gone("acme", "C1"), "the fresh listing cleared the verdict");
    }

    /// **A gone verdict is kept only for a conversation still watched.**
    /// The set is in memory, and a conversation whose last watcher left is
    /// never named by the listing again, so nothing else could clear it; a
    /// pass drops it.
    #[tokio::test]
    async fn a_pass_drops_a_gone_verdict_no_watcher_names() {
        let host =
            FakeHost::with_subscriptions(vec![sub_channel("acme", "C1", SlackWatchMode::All)]);
        host.set_watermark("acme", "C1", "050.0");
        host.set_conversation_gone("acme", "C1", true);
        host.set_conversation_gone("acme", "C9", true);

        sweep(&host, &host, "acme").await.expect("the pass");

        assert!(host.conversation_gone("acme", "C1"), "the watched conversation keeps its verdict");
        assert!(
            !host.conversation_gone("acme", "C9"),
            "the unwatched conversation's verdict is dropped",
        );
    }

    /// **`invalid_channel_id` takes the same per-conversation gone path.**
    /// The rule is the two error kinds, not `channel_not_found` alone.
    #[tokio::test]
    async fn an_invalid_channel_id_is_a_gone_verdict_too() {
        let host =
            FakeHost::with_subscriptions(vec![sub_channel("acme", "C1", SlackWatchMode::All)]);
        host.set_watermark("acme", "C1", "050.0");
        host.fail_history_with(
            "C1",
            SlackError::Api {
                method: "conversations.history".to_owned(),
                error: "invalid_channel_id".to_owned(),
                needed: None,
            },
        );

        sweep(&host, &host, "acme").await.expect("the pass");

        assert!(host.conversation_gone("acme", "C1"), "invalid_channel_id is a gone verdict");
    }

    /// **The DM carve-out covers both error kinds, not just
    /// `channel_not_found`.** A listed DM answering `invalid_channel_id` is
    /// skipped with no gone verdict, like the unreadable DM it is.
    #[tokio::test]
    async fn an_unreadable_dm_invalid_channel_id_is_skipped_without_a_verdict() {
        let host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);
        host.seed_history("D1", vec![]);
        host.set_watermark("acme", "D1", "050.0");
        host.fail_history_with(
            "D1",
            SlackError::Api {
                method: "conversations.history".to_owned(),
                error: "invalid_channel_id".to_owned(),
                needed: None,
            },
        );

        let outcome = sweep(&host, &host, "acme").await.expect("the sweep");

        assert_eq!(outcome.delivered, 0, "nothing is delivered from it");
        assert!(!host.conversation_gone("acme", "D1"), "the DM carve-out earns no gone verdict");
    }

    /// **A fresh directory walk is one of the two releases of a gone
    /// verdict, and a cached answer is not it.** (The other release is a new
    /// watch for the conversation.) A cached answer is the same listing that
    /// sent the conversation gone; clearing on it re-arms the retry and
    /// spends a history call on stale evidence every pass until the cache
    /// expires.
    #[tokio::test]
    async fn a_cached_listing_does_not_re_arm_a_gone_conversation() {
        let host =
            FakeHost::with_subscriptions(vec![sub_channel("acme", "C1", SlackWatchMode::All)]);
        host.set_watermark("acme", "C1", "050.0");
        host.seed_history("C1", vec![history_message("200.0", "U9", "news")]);
        // Prime the directory cache with a clean pass.
        sweep(&host, &host, "acme").await.expect("the priming pass");
        let calls = host.history_calls();

        host.set_conversation_gone("acme", "C1", true);
        sweep(&host, &host, "acme").await.expect("the cached pass");
        assert_eq!(
            host.history_calls(),
            calls,
            "the cached listing does not re-arm the verdict and spend a read",
        );
        assert!(host.conversation_gone("acme", "C1"), "the verdict stands on stale evidence");

        // A fresh walk names it: the verdict clears and the read runs.
        *host.conversations_cache.lock().expect("lock") = None;
        sweep(&host, &host, "acme").await.expect("the fresh pass");
        assert!(!host.conversation_gone("acme", "C1"), "a fresh listing clears the verdict");
        assert!(host.history_calls() > calls, "and the read runs again");
    }

    /// A listed DM whose history answers channel_not_found is skipped by
    /// that error, not by any identity: a workspace whose only sweep
    /// failure is that DM reads connected, and its other DMs still
    /// deliver. Pinned through the PUMP, where the glyph write happens.
    #[tokio::test]
    async fn an_unreadable_dm_channel_not_found_leaves_the_glyph_connected() {
        let host = Arc::new(FakeHost::with_subscriptions(vec![sub_dm("acme")]));
        FakeHost::set_api_self(&host);
        // The unreadable DM: listed, watermarked, never readable.
        host.seed_history("D1", vec![]);
        host.set_watermark("acme", "D1", "050.0");
        host.fail_history_with(
            "D1",
            SlackError::Api {
                method: "conversations.history".to_owned(),
                error: "channel_not_found".to_owned(),
                needed: None,
            },
        );
        // A readable DM beside it, so the tick provably sweeps instead
        // of passing on an unexercised outcome. Its window reaches back to
        // the cursor, so it costs one call - the whole slice at this test's
        // 1 s clock - and needs no cursor walk.
        host.seed_history(
            "D2",
            vec![
                history_message("200.0", "U9", "hello from a dm"),
                history_message("100.0", "U9", "old"),
            ],
        );
        host.set_watermark("acme", "D2", "100.0");

        let (tx, rx) = oneshot::channel();
        let pump = tokio::spawn(run_workspace_pump(host.clone(), "acme".to_owned(), 1, 1, 0, rx));
        for _ in 0..60 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            // **The failing DM spends the whole one-call DM slice**, so the
            // readable one lands on a later tick: wait on the delivery
            // itself, not the first glyph the deferred pass writes.
            if !host.delivered().is_empty() && host.connected().is_some() {
                break;
            }
        }

        assert!(
            !host.delivered().is_empty(),
            "the tick ran and delivered the readable DM: {:?}",
            host.delivered(),
        );
        assert_eq!(
            host.connected(),
            Some(true),
            "the unreadable DM is a known quirk, not a dead connector",
        );

        tx.send(()).expect("signal shutdown");
        tokio::time::timeout(Duration::from_secs(2), pump)
            .await
            .expect("the pump must not outlive its shutdown")
            .expect("no panic");
    }

    #[derive(Clone, Default)]
    struct LogCapture(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for LogCapture {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("lock").extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogCapture {
        type Writer = Self;
        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    /// The unreadable-DM skip is expected, not a failure: the log names
    /// the conversation and states the reason, so the tick line is
    /// never silent.
    #[tokio::test]
    async fn the_unreadable_dm_skip_logs_its_reason() {
        let host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);
        host.seed_history("D1", vec![]);
        host.set_watermark("acme", "D1", "050.0");
        host.fail_history_with(
            "D1",
            SlackError::Api {
                method: "conversations.history".to_owned(),
                error: "channel_not_found".to_owned(),
                needed: None,
            },
        );

        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_max_level(tracing::Level::INFO)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        sweep(&host, &host, "acme").await.expect("sweep");
        assert!(
            !host.conversation_gone("acme", "D1"),
            "the quirk is not a gone-channel verdict: Slack lists the DM, so a verdict keyed on \
             the listing would be cleared and retried every pass",
        );

        let log = String::from_utf8_lossy(&capture.0.lock().expect("lock")).into_owned();
        assert!(log.contains("D1"), "the skip names the conversation: {log}");
        assert!(log.contains("withholds this DM's history"), "the skip states its reason: {log}");
    }

    /// Counts the throttle lines a sweep emitted: the message plus the
    /// `sweep` field, which is how the sources' episodes stay distinct.
    fn throttle_lines(log: &str, message: &str, sweep: &str) -> usize {
        let field = format!("sweep={sweep}");
        log.lines().filter(|line| line.contains(message) && line.contains(&field)).count()
    }

    /// A throttled workspace warns once when the episode starts, not once
    /// per pass, and says when it recovers. Both pumps carry the rule; the
    /// mention stream runs on its own fixed clock now and has its own test
    /// below.
    #[tokio::test]
    async fn a_throttled_sweep_warns_once_per_episode_and_says_when_it_recovers() {
        let host = Arc::new(FakeHost::with_subscriptions(vec![
            sub_channel("acme", "C1", SlackWatchMode::All),
            sub_dm("acme"),
        ]));
        FakeHost::set_api_self(&host);
        // Each window reaches back past its cursor, so one pass costs one
        // history read. Each source is throttled for two of its own calls,
        // so an episode does not depend on how the sources interleave.
        host.set_watermark("acme", "C1", "050.0");
        host.seed_history(
            "C1",
            vec![history_message("200.0", "U9", "news"), history_message("050.0", "U9", "old")],
        );
        host.set_watermark("acme", "D1", "050.0");
        host.seed_history(
            "D1",
            vec![history_message("200.0", "U9", "a dm"), history_message("050.0", "U9", "old")],
        );
        host.rate_limit_history_calls("C1", 2);
        host.rate_limit_history_calls("D1", 2);

        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        let (tx, rx) = oneshot::channel();
        let pump = tokio::spawn(run_workspace_pump(host.clone(), "acme".to_owned(), 1, 1, 0, rx));
        for _ in 0..160 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let seen = String::from_utf8_lossy(&capture.0.lock().expect("lock")).into_owned();
            if throttle_lines(&seen, "slack sweep recovered from throttling", "conversation") == 1
                && throttle_lines(&seen, "slack sweep recovered from throttling", "dm") == 1
            {
                break;
            }
        }
        tx.send(()).expect("signal shutdown");
        tokio::time::timeout(Duration::from_secs(2), pump)
            .await
            .expect("the pump must not outlive its shutdown")
            .expect("no panic");

        let log = String::from_utf8_lossy(&capture.0.lock().expect("lock")).into_owned();
        for sweep in ["conversation", "dm"] {
            assert_eq!(
                throttle_lines(&log, "slack throttled the sweep", sweep),
                1,
                "{sweep}: one warning per throttled episode: {log}",
            );
            assert!(
                throttle_lines(&log, "slack sweep still throttled", sweep) >= 1,
                "{sweep}: the passes inside the episode are still reported, at debug: {log}",
            );
            assert_eq!(
                throttle_lines(&log, "slack sweep recovered from throttling", sweep),
                1,
                "{sweep}: one recovery line per episode: {log}",
            );
        }
    }

    /// **The mention stream's throttle episode, on its own pump.** Its clock
    /// is a fixed constant now, so the cross-sweep test above does not wait
    /// a mention interval to see it; driven directly at 1 s, the warn, the
    /// per-pass detail and the recovery line are all observable.
    #[tokio::test]
    async fn the_mention_pump_reports_its_throttle_episode() {
        let host = Arc::new(FakeHost::with_subscriptions(vec![sub_mentions("acme")]));
        FakeHost::set_api_self(&host);
        // Two throttled searches, so the episode's interior is observable
        // before the third pass lands.
        host.rate_limit_search_calls(2);

        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        let (tx, rx) = oneshot::channel();
        let pump_host: Arc<dyn SlackHost> = Arc::clone(&host) as Arc<dyn SlackHost>;
        let api: Arc<dyn SlackApi> = Arc::clone(&host) as Arc<dyn SlackApi>;
        let pump = tokio::spawn(run_mention_pump(
            pump_host,
            api,
            "acme".to_owned(),
            Duration::from_secs(1),
            0,
            rx,
        ));
        for _ in 0..80 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let seen = String::from_utf8_lossy(&capture.0.lock().expect("lock")).into_owned();
            if throttle_lines(&seen, "slack sweep recovered from throttling", "mentions") == 1 {
                break;
            }
        }
        tx.send(()).expect("signal shutdown");
        tokio::time::timeout(Duration::from_secs(2), pump)
            .await
            .expect("the pump must not outlive its shutdown")
            .expect("no panic");

        let log = String::from_utf8_lossy(&capture.0.lock().expect("lock")).into_owned();
        assert_eq!(
            throttle_lines(&log, "slack throttled the sweep", "mentions"),
            1,
            "one warning per throttled episode: {log}",
        );
        assert!(
            throttle_lines(&log, "slack sweep still throttled", "mentions") >= 1,
            "the passes inside the episode are still reported, at debug: {log}",
        );
        assert_eq!(
            throttle_lines(&log, "slack sweep recovered from throttling", "mentions"),
            1,
            "one recovery line per episode: {log}",
        );
    }

    /// The per-pass detail sits below the default log floor, so a workspace
    /// throttled for hours costs one warning, not one per sweep.
    #[test]
    fn the_per_pass_throttle_detail_stays_below_info() {
        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_max_level(tracing::Level::INFO)
            .with_ansi(false)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        let mut episode = ThrottleEpisode::default();
        let throttled = Some(Duration::from_secs(7));
        let configured = Duration::from_secs(30);
        episode.note_pass("acme", "conversation", configured, throttled);
        episode.note_pass("acme", "conversation", configured, throttled);
        episode.note_pass("acme", "conversation", configured, None);

        let log = String::from_utf8_lossy(&capture.0.lock().expect("lock")).into_owned();
        assert_eq!(
            throttle_lines(&log, "slack throttled the sweep", "conversation"),
            1,
            "the episode announces itself once: {log}",
        );
        assert_eq!(
            throttle_lines(&log, "slack sweep still throttled", "conversation"),
            0,
            "the repeated passes are debug: {log}",
        );
        assert_eq!(
            throttle_lines(&log, "slack sweep recovered from throttling", "conversation"),
            1,
            "and the end of the episode is announced: {log}",
        );
    }

    /// The headline mention case: a mention from a public channel the
    /// user has not joined auto-subscribes it, and users.conversations
    /// (membership-scoped) never lists it - the sweep must still fetch
    /// its messages and thread replies.
    #[tokio::test]
    async fn an_auto_subscribed_channel_the_user_never_joined_is_swept() {
        let host = FakeHost::with_subscriptions(vec![sub_mentions("acme")]);
        host.set_watermark("acme", MENTION_CURSOR, "100.0");
        host.seed_search(vec![search_match("150.0", "C9", "ping <@U1>")]);
        sweep_mentions(&host, &host, "acme").await.expect("mention sweep");
        assert_eq!(host.auto_subscribed(), vec!["C9".to_owned()], "the mention subscribes C9");

        // C9 is absent from the membership list; only the subscription
        // set names it.
        host.seed_history_unlisted("C9", vec![history_message("200.0", "U8", "the follow-up")]);
        sweep(&host, &host, "acme").await.expect("conversation sweep");

        let delivered = host.delivered();
        assert!(
            delivered.iter().any(|message| message.text == "the follow-up"),
            "the non-member channel's messages still arrive: {delivered:?}",
        );
    }

    /// **A first-seen DM delivers its opening from the window start.** The
    /// class cannot be pre-seeded per conversation, so the seed is the
    /// class's own reach: the messages that made the DM exist are the news
    /// that brought it in, delivered oldest last as the wire sent them, and
    /// the cursor starts at the newest so what follows arrives once.
    #[tokio::test]
    async fn a_dm_class_subscription_delivers_a_first_seen_dms_opening() {
        let host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);
        // The class covers D1, which the fake registers when history is
        // seeded; its cursor is unset, the shape a fresh DM arrives in.
        host.seed_history(
            "D1",
            // The wire's order: newest first.
            vec![
                history_message("300.1", "U9", "old one"),
                history_message("200.1", "U9", "older two"),
            ],
        );

        sweep(&host, &host, "acme").await.expect("first sweep");
        let texts: Vec<_> = host.delivered().into_iter().map(|m| m.text).collect();
        assert_eq!(
            texts,
            vec!["old one".to_owned(), "older two".to_owned()],
            "the DM's opening is delivered, not baselined away: {:?}",
            host.delivered(),
        );
        assert_eq!(
            host.watermark("acme", "D1").expect("watermark"),
            Some("300.1".to_owned()),
            "and the cursor starts at the newest message seen",
        );

        let seen = host.delivered().len();
        host.seed_history(
            "D1",
            vec![
                history_message("400.1", "U9", "new one"),
                history_message("300.1", "U9", "old one"),
            ],
        );
        sweep(&host, &host, "acme").await.expect("second sweep");
        let delivered = host.delivered();
        let texts: Vec<_> = delivered[seen..].iter().map(|m| m.text.as_str()).collect();
        assert_eq!(texts, vec!["new one"], "only what follows the cursor arrives");
    }

    /// A record written before names were captured holds none, so the
    /// Inspector renders its raw id. The sweep already has the directory
    /// in hand, so it fills that in on the next tick - re-subscribing
    /// would mint a second record rather than update this one.
    #[tokio::test]
    async fn a_sweep_backfills_a_missing_conversation_name() {
        let host =
            FakeHost::with_subscriptions(vec![sub_channel("acme", "C1", SlackWatchMode::All)]);
        host.conversations.lock().expect("lock").push(conversation_channel("C1", "alex-test"));

        sweep(&host, &host, "acme").await.expect("sweep");

        let stored = host
            .subscriptions("acme")
            .into_iter()
            .find_map(|sub| match sub.target {
                SlackSubscriptionTarget::Conversation { id, name, .. } if id == "C1" => Some(name),
                _ => None,
            })
            .expect("the C1 record");
        assert_eq!(
            stored.as_deref(),
            Some("alex-test"),
            "the sweep stamps the name the directory reports",
        );
    }

    /// The directory can hand back a name that is empty or is really the
    /// conversation id; stamping either renders `#` or `#C1`, so the
    /// sweep writes neither.
    #[tokio::test]
    async fn a_sweep_rejects_a_name_that_is_empty_or_the_id() {
        let host = FakeHost::with_subscriptions(vec![
            sub_channel("acme", "C1", SlackWatchMode::All),
            sub_channel("acme", "C2", SlackWatchMode::All),
        ]);
        host.conversations
            .lock()
            .expect("lock")
            .extend([conversation_channel("C1", ""), conversation_channel("C2", "C2")]);

        sweep(&host, &host, "acme").await.expect("sweep");

        let names: Vec<Option<String>> = host
            .subscriptions("acme")
            .into_iter()
            .filter_map(|sub| match sub.target {
                SlackSubscriptionTarget::Conversation { id, name, .. }
                    if id == "C1" || id == "C2" =>
                {
                    Some(name)
                }
                _ => None,
            })
            .collect();
        assert_eq!(names, vec![None, None], "neither an empty name nor the id is stamped");
    }

    /// Only unnamed records are filled. A conversation renamed since it
    /// was subscribed keeps the stored name, so the sweep never rewrites
    /// a record that already has one.
    #[tokio::test]
    async fn a_sweep_leaves_an_already_named_record_alone() {
        let mut sub = sub_channel("acme", "C1", SlackWatchMode::All);
        sub.target = SlackSubscriptionTarget::Conversation {
            id: "C1".to_owned(),
            name: Some("stale-name".to_owned()),
            mode: SlackWatchMode::All,
        };
        let host = FakeHost::with_subscriptions(vec![sub]);
        host.conversations.lock().expect("lock").push(conversation_channel("C1", "renamed"));

        sweep(&host, &host, "acme").await.expect("sweep");

        let stored = host
            .subscriptions("acme")
            .into_iter()
            .find_map(|sub| match sub.target {
                SlackSubscriptionTarget::Conversation { id, name, .. } if id == "C1" => Some(name),
                _ => None,
            })
            .expect("the C1 record");
        assert_eq!(
            stored.as_deref(),
            Some("stale-name"),
            "a record that already has a name is never rewritten",
        );
    }

    /// A failed mention delivery holds the mention cursor and skips the
    /// auto-subscribe, so the next tick retries the whole window instead
    /// of losing the trigger message.
    #[tokio::test]
    async fn a_failed_mention_delivery_holds_the_cursor_and_the_follow() {
        let host = FakeHost::with_subscriptions(vec![sub_mentions("acme")]);
        host.set_watermark("acme", MENTION_CURSOR, "100.0");
        host.seed_search(vec![search_match("150.0", "C9", "ping <@U1>")]);
        host.fail_delivery_at(0);

        let outcome = sweep_mentions(&host, &host, "acme").await.expect("sweep");
        assert_eq!(outcome.delivered, 0, "the failed mention is not counted");
        assert_eq!(
            host.watermark("acme", MENTION_CURSOR).expect("watermark"),
            Some("100.0".to_owned()),
            "the cursor holds at its previous value",
        );
        assert!(
            host.auto_subscribed().is_empty(),
            "a mention that did not reach a session subscribes nothing",
        );
    }

    /// **A mention another hand-off holds is not handed.** The cursor holds
    /// and the follow is skipped until a later pass owns the hit; a claim
    /// in flight is not a delivery.
    #[tokio::test]
    async fn a_held_mention_delivery_holds_the_cursor_and_the_follow() {
        let host = FakeHost::with_subscriptions(vec![sub_mentions("acme")]);
        host.set_watermark("acme", MENTION_CURSOR, "100.0");
        host.seed_search(vec![search_match("150.0", "C9", "ping <@U1>")]);
        host.delivery_held.store(true, std::sync::atomic::Ordering::SeqCst);

        let outcome = sweep_mentions(&host, &host, "acme").await.expect("sweep");
        assert_eq!(outcome.delivered, 0, "the held mention is not counted");
        assert_eq!(
            host.watermark("acme", MENTION_CURSOR).expect("watermark"),
            Some("100.0".to_owned()),
            "the cursor holds over the claim",
        );
        assert!(host.auto_subscribed().is_empty(), "a held mention subscribes nothing");

        host.delivery_held.store(false, std::sync::atomic::Ordering::SeqCst);
        let outcome = sweep_mentions(&host, &host, "acme").await.expect("the retry");
        assert_eq!(outcome.delivered, 1, "the retry delivers the hit");
        assert_eq!(
            host.watermark("acme", MENTION_CURSOR).expect("watermark"),
            Some("150.0".to_owned()),
            "and the cursor advances",
        );
    }

    /// **A partially held conversation block holds the cursor over the held
    /// message.** This call's dispatched messages still land; the held one
    /// is neither recorded as delivered nor passed by the cursor, so a later
    /// pass re-offers it.
    #[tokio::test]
    async fn a_partially_held_conversation_block_holds_the_cursor() {
        let host =
            FakeHost::with_subscriptions(vec![sub_channel("acme", "C1", SlackWatchMode::All)]);
        host.set_watermark("acme", "C1", "050.0");
        host.seed_history(
            "C1",
            vec![
                history_message("100.0", "U9", "dispatched"),
                history_message("200.0", "U9", "held elsewhere"),
            ],
        );
        *host.held_ts.lock().expect("lock") = Some("200.0".to_owned());

        sweep(&host, &host, "acme").await.expect("the partially held pass");

        assert!(
            host.delivered().iter().any(|message| message.ts == "100.0"),
            "the dispatched message lands: {:?}",
            host.delivered(),
        );
        assert!(
            !host.delivered().iter().any(|message| message.ts == "200.0"),
            "the held message is not recorded as delivered: {:?}",
            host.delivered(),
        );
        assert_eq!(
            host.watermark("acme", "C1").expect("watermark"),
            Some("050.0".to_owned()),
            "the cursor holds over the claim",
        );

        *host.held_ts.lock().expect("lock") = None;
        sweep(&host, &host, "acme").await.expect("the released pass");
        assert!(
            host.delivered().iter().any(|message| message.ts == "200.0"),
            "the next pass delivers the held message: {:?}",
            host.delivered(),
        );
        assert_eq!(
            host.watermark("acme", "C1").expect("watermark"),
            Some("200.0".to_owned()),
            "and the cursor advances",
        );
    }

    /// **A block high-water never covers replies the row still owes.** A
    /// thread followed below the channel cursor has replies between its own
    /// cursor and a newer one the block carries; recording the newer one as
    /// delivered would filter the owed ones out of every later walk.
    #[tokio::test]
    async fn a_block_high_water_never_covers_replies_the_row_still_owes() {
        let host =
            FakeHost::with_subscriptions(vec![sub_channel("acme", "C1", SlackWatchMode::All)]);
        host.set_watermark("acme", "C1", "500.0");
        // The thread row is far behind (it has read through 100), and the
        // block carries a newer reply from a page above the channel cursor.
        host.seed_history("C1", vec![reply("600.0", "100.0", "U8", "a new answer")]);
        host.seed_replies(
            "C1",
            "100.0",
            vec![
                history_message("150.0", "U1", "the user's own reply"),
                reply("200.0", "100.0", "U8", "still owed"),
                reply("300.0", "100.0", "U8", "still owed too"),
                reply("600.0", "100.0", "U8", "a new answer"),
            ],
        );
        host.follow_thread("acme", "C1", "100.0", thread_owner("forge", None), "100.000000");
        host.mark_thread_participating("acme", "C1", "100.0");

        sweep(&host, &host, "acme").await.expect("the pass");

        assert_eq!(
            host.thread_delivery("acme", "C1", "100.0", &thread_owner("forge", None)),
            Some("300.0".to_owned()),
            "the record stops at what the walk itself delivered, not the block's newer reply",
        );
        for ts in ["200.0", "300.0"] {
            assert!(
                host.delivered().iter().any(|message| message.ts == ts),
                "the owed reply {ts} still arrives: {:?}",
                host.delivered(),
            );
        }
    }

    /// **Read is not carried.** An edited old parent makes its thread news,
    /// so the block reads it whole, but the replies between the row's
    /// cursor and the conversation watermark are not news and are not
    /// carried; recording the carried newer reply would filter them out of
    /// every later walk.
    #[tokio::test]
    async fn an_edited_parent_does_not_record_replies_the_block_never_carried() {
        let host =
            FakeHost::with_subscriptions(vec![sub_channel("acme", "C1", SlackWatchMode::All)]);
        host.set_watermark("acme", "C1", "500.0");
        // The parent is old but edited above the cursor, so it is news and
        // its thread is read whole.
        let mut parent = parent_with_replies("100.0", 4);
        parent.edited = Some("600.500000".to_owned());
        host.seed_history("C1", vec![parent.clone()]);
        host.seed_replies(
            "C1",
            "100.0",
            vec![
                parent,
                history_message("110.0", "U1", "the user's own reply"),
                reply("200.0", "100.0", "U8", "owed"),
                reply("300.0", "100.0", "U8", "owed too"),
                reply("600.0", "100.0", "U8", "carried"),
            ],
        );
        host.follow_thread("acme", "C1", "100.0", thread_owner("forge", None), "100.000000");
        host.mark_thread_participating("acme", "C1", "100.0");

        sweep(&host, &host, "acme").await.expect("the pass");

        for ts in ["200.0", "300.0"] {
            assert!(
                host.delivered().iter().any(|message| message.ts == ts),
                "the owed reply {ts} still arrives: {:?}",
                host.delivered(),
            );
        }
        assert_eq!(
            host.thread_delivery("acme", "C1", "100.0", &thread_owner("forge", None)),
            Some("300.0".to_owned()),
            "the record stops at what the walk itself delivered",
        );
    }

    /// **A held reply caps the block's thread high-water below it.** The
    /// block reads the thread through and dispatches replies on both sides
    /// of one another hand-off holds; the record may only claim through the
    /// newest reply below the hold, so a failed holder's retry still finds
    /// the held one above it.
    #[tokio::test]
    async fn a_held_batch_reply_caps_the_thread_high_water_below_it() {
        let host =
            FakeHost::with_subscriptions(vec![sub_channel("acme", "C1", SlackWatchMode::All)]);
        host.set_watermark("acme", "C1", "050.0");
        // The parent is in the page, so the batch reads its replies whole.
        let parent = parent_with_replies("100.0", 4);
        host.seed_history("C1", vec![parent.clone()]);
        host.seed_replies(
            "C1",
            "100.0",
            vec![
                parent,
                // The user's own reply only proves participation; the block
                // never carries it.
                history_message("110.0", "U1", "the user's own reply"),
                reply("120.0", "100.0", "U8", "dispatched below"),
                reply("200.0", "100.0", "U8", "held elsewhere"),
                reply("300.0", "100.0", "U8", "dispatched above"),
            ],
        );
        host.held_ts.lock().expect("lock").replace("200.0".to_owned());

        sweep(&host, &host, "acme").await.expect("the partially held pass");

        assert_eq!(
            host.thread_delivery("acme", "C1", "100.0", &thread_owner("forge", None)),
            Some("120.0".to_owned()),
            "the record stops below the held reply, not at the dispatched one above it",
        );
    }

    /// Two owners on one conversation: a partial fan-out failure holds
    /// the cursor at its previous value, the same semantics the thread
    /// walk enforces.
    #[tokio::test]
    async fn a_conversation_fanout_failure_holds_the_cursor_for_every_owner() {
        let host = FakeHost::with_subscriptions(vec![
            sub_conversation_owned_by("acme", "forge", Some("a"), "C1"),
            sub_conversation_owned_by("acme", "forge", Some("b"), "C1"),
        ]);
        host.set_watermark("acme", "C1", "050.0");
        host.seed_history("C1", vec![history_message("300.0", "U9", "the message")]);
        // Attempts: a's delivery (0) succeeds, b's (1) fails.
        host.fail_delivery_at(1);

        sweep(&host, &host, "acme").await.expect("sweep");
        let delivered = host.delivered();
        assert_eq!(
            delivered.len(),
            1,
            "the owner whose delivery succeeded still received it: {delivered:?}",
        );
        assert_eq!(
            host.watermark("acme", "C1").expect("watermark"),
            Some("050.0".to_owned()),
            "the cursor holds below a message that did not reach every owner",
        );
    }

    #[tokio::test]
    async fn the_pump_stops_when_the_shutdown_fires() {
        let host = Arc::new(FakeHost::with_subscriptions(vec![sub_dm("acme")]));
        FakeHost::set_api_self(&host);
        let (tx, rx) = oneshot::channel();
        let pump =
            tokio::spawn(run_workspace_pump(host.clone(), "acme".to_owned(), 3600, 3600, 0, rx));
        tokio::time::sleep(Duration::from_millis(50)).await;
        tx.send(()).expect("signal shutdown");
        tokio::time::timeout(Duration::from_secs(2), pump)
            .await
            .expect("the pump must not outlive its shutdown")
            .expect("no panic");
        // **The pump writes no liveness on its way out.** A stopping pump
        // that drew the workspace dead could race its replacement's first
        // successful pass; the stop that signalled it owns that write.
        assert_eq!(
            host.connected(),
            None,
            "the pump leaves the liveness to the stop that signalled it",
        );
    }

    #[test]
    fn next_interval_never_sweeps_faster_than_the_configured_cadence() {
        assert_eq!(
            next_interval(Duration::from_secs(30), Some(Duration::from_secs(7))),
            Duration::from_secs(30),
            "a short Retry-After must not shorten the cadence",
        );
        assert_eq!(next_interval(Duration::from_secs(30), None), Duration::from_secs(30));
        assert_eq!(
            next_interval(Duration::from_secs(30), Some(Duration::from_secs(600))),
            Duration::from_secs(60),
            "a hostile Retry-After is capped",
        );
        assert_eq!(
            next_interval(Duration::from_secs(90), Some(Duration::from_secs(600))),
            Duration::from_secs(90),
            "the cap bounds the Retry-After, not the configured cadence",
        );
    }

    #[test]
    fn a_token_never_reaches_the_debug_output() {
        let client = SlackClient::new(reqwest::Client::new(), "xoxp-supersecret".to_owned());
        let rendered = format!("{client:?}");
        assert!(!rendered.contains("supersecret"), "token leaked: {rendered}");
    }

    // ---- Socket Mode receive ----

    use super::socket::{SocketEvent, SocketMessage, handle_event};
    use futures::{SinkExt as _, StreamExt as _};

    fn socket_message(
        channel: &str,
        channel_type: &str,
        ts: &str,
        user: &str,
        text: &str,
    ) -> SocketMessage {
        SocketMessage {
            channel: channel.to_owned(),
            channel_type: Some(channel_type.to_owned()),
            ts: ts.to_owned(),
            thread_ts: None,
            user: Some(user.to_owned()),
            text: text.to_owned(),
            files: Vec::new(),
            edited: None,
            bot_name: None,
        }
    }

    #[tokio::test]
    async fn a_socket_dm_message_reaches_the_dm_subscriber() {
        let host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);
        host.set_user_id(Some("U-me".to_owned()));
        let delivered = handle_event(
            &host,
            &host,
            "acme",
            SocketEvent::Message(socket_message("D1", "im", "100.1", "U9", "hello")),
        )
        .await
        .expect("handled");
        assert_eq!(delivered, 1, "the DM class delivers it");
        assert_eq!(host.delivered()[0].text, "hello");
    }

    #[tokio::test]
    async fn a_socket_message_follows_the_conversation_mode() {
        let host = FakeHost::with_subscriptions(vec![sub_channel(
            "acme",
            "C1",
            SlackWatchMode::MentionsOnly,
        )]);
        host.set_user_id(Some("U-me".to_owned()));
        let quiet = handle_event(
            &host,
            &host,
            "acme",
            SocketEvent::Message(socket_message("C1", "channel", "100.1", "U9", "hi all")),
        )
        .await
        .expect("handled");
        assert_eq!(quiet, 0, "a mentions-only watch does not take an unaddressed message");
        let named = handle_event(
            &host,
            &host,
            "acme",
            SocketEvent::Message(socket_message("C1", "channel", "101.1", "U9", "hi <@U-me>")),
        )
        .await
        .expect("handled");
        assert_eq!(named, 1, "the same watch takes the message that names the user");
    }

    #[tokio::test]
    async fn a_socket_mention_reaches_the_mention_subscriber_and_subscribes_the_conversation() {
        let host = FakeHost::with_subscriptions(vec![sub_mentions("acme")]);
        host.set_user_id(Some("U-me".to_owned()));
        let delivered = handle_event(
            &host,
            &host,
            "acme",
            SocketEvent::Message(socket_message("C2", "channel", "100.1", "U9", "ping <@U-me>")),
        )
        .await
        .expect("handled");
        assert_eq!(delivered, 1, "the mention subscriber takes it");
        assert_eq!(
            host.auto_subscribed(),
            vec!["C2".to_owned()],
            "a delivered mention pulls the session into the conversation",
        );
    }

    #[tokio::test]
    async fn a_socket_thread_reply_reaches_a_seeded_participant() {
        let host = FakeHost::with_subscriptions(Vec::new());
        host.set_user_id(Some("U-me".to_owned()));
        host.seed_thread(
            "acme",
            "C1",
            "90.0",
            "90.0",
            Vec::new(),
            vec![thread_owner("forge", Some("tester"))],
        );
        let mut reply = socket_message("C1", "channel", "100.1", "U9", "in the thread");
        reply.thread_ts = Some("90.0".to_owned());
        let delivered =
            handle_event(&host, &host, "acme", SocketEvent::Message(reply)).await.expect("handled");
        assert_eq!(delivered, 1, "a thread participant keeps receiving its replies");
        assert_eq!(host.delivered()[0].thread_ts.as_deref(), Some("90.0"));
    }

    /// **His own post in an unwatched channel seeds the thread (#3192.4).**
    /// No subscription covers the conversation, so nothing anchors the
    /// thread: without the seed the sweep never learns it and every later
    /// reply is invisible. The event carries `thread_ts`, so the thread is
    /// followed for the sessions that asked to be told about his
    /// involvement - the Mentions class, the same owners the polling
    /// probe follows threads for - and the next reply lands.
    #[tokio::test]
    async fn an_own_post_in_an_unwatched_channel_seeds_a_followed_thread() {
        let host = FakeHost::with_subscriptions(vec![sub_mentions("acme")]);
        host.set_user_id(Some("U-me".to_owned()));
        let mut own = socket_message("C9", "channel", "100.1", "U-me", "my reply");
        own.thread_ts = Some("90.0".to_owned());

        let delivered =
            handle_event(&host, &host, "acme", SocketEvent::Message(own)).await.expect("handled");
        assert_eq!(delivered, 0, "no subscription covers the channel, so nothing is delivered");
        let rows = host.followed_threads("acme", "C9");
        assert_eq!(rows.len(), 1, "the thread is followed: {rows:?}");
        assert_eq!(rows[0].parent_ts, "90.0", "at the thread's parent");

        let mut answer = socket_message("C9", "channel", "110.1", "U8", "the answer");
        answer.thread_ts = Some("90.0".to_owned());
        let delivered = handle_event(&host, &host, "acme", SocketEvent::Message(answer))
            .await
            .expect("handled");
        assert_eq!(
            delivered, 1,
            "the later reply reaches the mention subscriber through the seeded row",
        );
    }

    /// **Only a whole-thread delivery records a reply high-water.** A push
    /// event carries one message; its earlier replies may have been missed
    /// while the socket was down, and the walk is the only path to them, so
    /// a single-event delivery records none. The batch's whole replies read
    /// and the thread walk are the carriers.
    #[tokio::test]
    async fn a_socket_event_delivery_is_single_and_the_batch_is_a_whole_thread() {
        // An event to the DM class: one message.
        let host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);
        host.set_user_id(Some("U-me".to_owned()));
        handle_event(
            &host,
            &host,
            "acme",
            SocketEvent::Message(socket_message("D1", "im", "100.1", "U9", "hello")),
        )
        .await
        .expect("handled");
        assert_eq!(
            host.delivery_classes(),
            vec![DeliveryClass::Single],
            "an event carries one message",
        );

        // An event to a followed thread's owner: one message too.
        let host = FakeHost::with_subscriptions(Vec::new());
        host.set_user_id(Some("U-me".to_owned()));
        host.seed_thread(
            "acme",
            "C1",
            "90.0",
            "90.0",
            Vec::new(),
            vec![thread_owner("forge", Some("tester"))],
        );
        let mut thread_reply = socket_message("C1", "channel", "100.1", "U9", "in the thread");
        thread_reply.thread_ts = Some("90.0".to_owned());
        handle_event(&host, &host, "acme", SocketEvent::Message(thread_reply))
            .await
            .expect("handled");
        assert_eq!(
            host.delivery_classes(),
            vec![DeliveryClass::Single],
            "the thread's owner gets the one reply, not a run",
        );

        // A mention event: a match that only named him.
        let host = FakeHost::with_subscriptions(vec![sub_mentions("acme")]);
        host.set_user_id(Some("U-me".to_owned()));
        handle_event(
            &host,
            &host,
            "acme",
            SocketEvent::Message(socket_message("C2", "channel", "100.1", "U9", "ping <@U-me>")),
        )
        .await
        .expect("handled");
        assert_eq!(
            host.delivery_classes(),
            vec![DeliveryClass::MentionsOnly],
            "a mention match is a naming, not a thread read",
        );

        // The DM batch's whole replies read is the contrasting carrier.
        let host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);
        host.set_watermark("acme", "D1", "050.0");
        let parent = parent_with_replies("100.0", 2);
        host.seed_history("D1", vec![parent.clone()]);
        host.seed_replies("D1", "100.0", vec![parent, reply("150.0", "100.0", "U8", "the answer")]);
        sweep_scope(&host, &host, "acme", SweepScope::DirectMessages, DEFAULT_DM_POLL_SECONDS)
            .await
            .expect("the DM pass");
        let classes = host.delivery_classes();
        assert!(!classes.is_empty(), "the batch delivered");
        assert!(
            classes.iter().all(|class| *class == DeliveryClass::EveryReply),
            "the whole replies read records: {classes:?}",
        );
    }

    /// **A mixed block that carries an unproven broadcast reply records no
    /// stamp.** A broadcast ("also send to channel") reply arrives in
    /// history while its parent's replies may never have been read; stamping
    /// that block EveryReply would place the claim above replies the
    /// delivery never carried, and the walk would filter them out. The block
    /// still delivers what it read.
    #[tokio::test]
    async fn a_block_with_an_unproven_broadcast_reply_records_no_stamp() {
        let host = FakeHost::with_subscriptions(vec![sub_conversation_owned_by(
            "acme",
            "forge",
            Some("tester"),
            "C1",
        )]);
        host.set_user_id(Some("U-me".to_owned()));
        host.set_watermark("acme", "C1", "050.0");
        // P1's replies are read whole; the broadcast reply names a parent
        // outside the window whose replies this batch never reads.
        let parent = parent_with_replies("100.0", 2);
        let mut broadcast = history_message("200.1", "U8", "sent to the channel too");
        broadcast.thread_ts = Some("090.0".to_owned());
        host.seed_history("C1", vec![parent.clone(), broadcast]);
        host.seed_replies(
            "C1",
            "100.0",
            vec![
                parent,
                history_message("120.0", "U-me", "the user's own reply"),
                reply("150.0", "100.0", "U8", "the answer"),
            ],
        );

        sweep_scope(&host, &host, "acme", SweepScope::Conversations, DEFAULT_POLL_SECONDS)
            .await
            .expect("the pass");

        assert_eq!(
            host.delivery_classes(),
            vec![DeliveryClass::MixedBlock],
            "the mixed block records no stamp, and says why",
        );
        assert!(
            !host.replies_parents().is_empty(),
            "the parent's replies were read: {:?}",
            host.replies_parents(),
        );
        assert!(
            host.delivered().iter().any(|message| message.ts == "150.0"),
            "and still carries the reply it read through: {:?}",
            host.delivered(),
        );
    }

    /// **A classless event looks its conversation up once, then remembers
    /// the class.** On a cold cache a reaction carries no channel type, the
    /// fallback looks like a channel, the DM subscription never matches it,
    /// and the notice has no backfill. One bounded lookup supplies the class;
    /// a second classless event resolves from memory even when the lookup
    /// could not answer again.
    #[tokio::test]
    async fn a_classless_event_looks_its_conversation_up_once() {
        let host = std::sync::Arc::new(FakeHost::with_subscriptions(vec![sub_dm("acme")]));
        host.set_user_id(Some("U-me".to_owned()));
        // The directory knows the DM (the lookup answers) but its cache is
        // cold (the live listing misses).
        host.seed_history("D1", Vec::new());
        let reaction = |ts: &str| SocketEvent::Reaction {
            channel: "D1".to_owned(),
            ts: ts.to_owned(),
            name: "eyes".to_owned(),
            actor: Some("U9".to_owned()),
            added: true,
        };

        let window = super::RateLimitWindow::new();
        let (tx, rx) = tokio::sync::mpsc::channel(2);
        tx.send(reaction("100.1")).await.expect("queue the event");
        drop(tx);
        let host_side: std::sync::Arc<dyn SlackHost> = host.clone();
        let api_side: std::sync::Arc<dyn SlackApi> = host.clone();
        super::socket::deliver_events(host_side, api_side, "acme".to_owned(), window, rx).await;
        assert_eq!(host.delivered().len(), 1, "the lookup supplies the class");

        // The lookup cannot answer any more; the remembered class must.
        host.conversations.lock().expect("lock").clear();
        let window = super::RateLimitWindow::new();
        let (tx, rx) = tokio::sync::mpsc::channel(2);
        tx.send(reaction("101.1")).await.expect("queue the second event");
        drop(tx);
        let host_side: std::sync::Arc<dyn SlackHost> = host.clone();
        let api_side: std::sync::Arc<dyn SlackApi> = host.clone();
        super::socket::deliver_events(host_side, api_side, "acme".to_owned(), window, rx).await;
        assert_eq!(host.delivered().len(), 2, "the learned class is remembered, not re-looked-up");
    }

    /// **A failed lookup warns once per workspace and falls back to the
    /// event's own shape.** The debug line it replaced was invisible in a
    /// default install, and the notice it could not classify is the news.
    /// The repeat is a second failing episode - the negative cache is aged
    /// out between the two - so the once-per-workspace record is exercised
    /// rather than a cache hit.
    #[tokio::test]
    async fn a_classless_lookup_failure_warns_once_and_falls_back() {
        let host = std::sync::Arc::new(FakeHost::with_subscriptions(vec![sub_dm("acme")]));
        host.set_user_id(Some("U-me".to_owned()));
        let reaction = |ts: &str| SocketEvent::Reaction {
            channel: "D404".to_owned(),
            ts: ts.to_owned(),
            name: "eyes".to_owned(),
            actor: Some("U9".to_owned()),
            added: true,
        };
        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        for (index, ts) in ["100.1", "101.1"].into_iter().enumerate() {
            if index > 0 {
                // The negative cache swallows a lookup inside its window;
                // age it out so the repeat is a second episode rather than
                // a cache hit.
                host.expire_class_lookup_failures();
            }
            let window = super::RateLimitWindow::new();
            let (tx, rx) = tokio::sync::mpsc::channel(2);
            tx.send(reaction(ts)).await.expect("queue the event");
            drop(tx);
            let host_side: std::sync::Arc<dyn SlackHost> = host.clone();
            let api_side: std::sync::Arc<dyn SlackApi> = host.clone();
            super::socket::deliver_events(host_side, api_side, "acme".to_owned(), window, rx).await;
        }
        let log = String::from_utf8_lossy(&capture.0.lock().expect("lock")).into_owned();

        assert_eq!(host.delivered().len(), 0, "the fallback reaches no DM subscriber");
        let warns = log
            .lines()
            .filter(|line| {
                line.contains("WARN") && line.contains("slack_event_class_lookup_failed")
            })
            .count();
        assert_eq!(warns, 1, "one warn across two failing lookups: {log}");
        assert!(log.contains("conversation=\"D404\""), "the line names the conversation: {log}");
        assert!(log.contains("event_kind=\"reaction\""), "and the event kind: {log}");
        assert!(log.contains("workspace=\"acme\""), "and the workspace: {log}");
        assert!(
            log.lines()
                .any(|line| line.contains("DEBUG")
                    && line.contains("slack_event_class_lookup_failed")),
            "the repeat is reported at debug: {log}",
        );
    }

    /// **A 429 is not a classification failure.** The workspace's
    /// rate-limit window is the backoff; caching the throttle as a failed
    /// classification would keep the conversation fallback-only after the
    /// window lapses. The next event after the throttle looks up again.
    #[tokio::test]
    async fn a_rate_limited_class_lookup_is_not_negatively_cached() {
        let host = std::sync::Arc::new(FakeHost::with_subscriptions(vec![sub_dm("acme")]));
        host.set_user_id(Some("U-me".to_owned()));
        host.seed_history("D1", Vec::new());
        host.set_conversation_info_rate_limited(Some(Duration::from_millis(10)));
        let reaction = |ts: &str| SocketEvent::Reaction {
            channel: "D1".to_owned(),
            ts: ts.to_owned(),
            name: "eyes".to_owned(),
            actor: Some("U9".to_owned()),
            added: true,
        };

        let first = handle_event(host.as_ref(), host.as_ref(), "acme", reaction("100.1")).await;
        assert!(
            matches!(first, Err(SlackError::RateLimited { .. })),
            "the throttle is handed up to the pump: {first:?}",
        );

        host.set_conversation_info_rate_limited(None);
        let second = handle_event(host.as_ref(), host.as_ref(), "acme", reaction("101.1"))
            .await
            .expect("handled");
        assert_eq!(second, 1, "the next event looks up again and reaches the DM subscriber");
        assert_eq!(
            host.conversation_info_calls(),
            2,
            "one attempt per event: the 429 was not cached",
        );
    }

    /// **A throttled class lookup is reported as a throttle, not a
    /// classification failure, and the event is dropped.** The shared
    /// first-failure mark stays unspent, so the next genuine lookup failure
    /// still warns.
    #[tokio::test]
    async fn a_throttled_class_lookup_reports_a_throttle_and_keeps_the_failure_mark() {
        let host = std::sync::Arc::new(FakeHost::with_subscriptions(vec![sub_dm("acme")]));
        host.set_user_id(Some("U-me".to_owned()));
        host.set_conversation_info_rate_limited(Some(Duration::from_secs(7)));
        let reaction = |channel: &str, ts: &str| SocketEvent::Reaction {
            channel: channel.to_owned(),
            ts: ts.to_owned(),
            name: "eyes".to_owned(),
            actor: Some("U9".to_owned()),
            added: true,
        };

        let host_side: std::sync::Arc<dyn SlackHost> = host.clone();
        let api_side: std::sync::Arc<dyn SlackApi> = host.clone();
        let (first, log) = captured(async move {
            handle_event(host_side.as_ref(), api_side.as_ref(), "acme", reaction("D1", "100.1"))
                .await
        })
        .await;
        assert!(
            matches!(first, Err(SlackError::RateLimited { .. })),
            "the event is dropped, not delivered through a fallback: {first:?}",
        );
        assert!(
            log.contains("slack_event_class_lookup_throttled"),
            "the throttle has its own record: {log}",
        );
        for field in ["workspace=\"acme\"", "conversation=\"D1\"", "event_kind=\"reaction\""] {
            assert!(log.contains(field), "the throttle record carries {field}: {log}");
        }
        assert!(
            !log.contains("slack_event_class_lookup_failed"),
            "a throttle is not a classification failure: {log}",
        );
        assert!(
            log.lines()
                .any(|line| line.contains("WARN")
                    && line.contains("slack_event_class_lookup_throttled")),
            "the first throttle warns: {log}",
        );

        // The shared classification mark is unspent: a genuine failure warns.
        host.set_conversation_info_rate_limited(None);
        let host_side: std::sync::Arc<dyn SlackHost> = host.clone();
        let api_side: std::sync::Arc<dyn SlackApi> = host.clone();
        let (second, log) = captured(async move {
            handle_event(host_side.as_ref(), api_side.as_ref(), "acme", reaction("D404", "101.1"))
                .await
        })
        .await;
        assert_eq!(second.expect("handled"), 0, "the fallback reaches no DM subscriber");
        assert!(
            log.lines()
                .any(|line| line.contains("WARN")
                    && line.contains("slack_event_class_lookup_failed")),
            "the first genuine failure still warns: {log}",
        );
    }

    /// **A hold extended while the worker sleeps extends the wait.** The
    /// worker re-reads the window after each sleep, so a second, longer 429
    /// cannot leave it waking inside a window Slack is still enforcing.
    #[tokio::test(start_paused = true)]
    async fn a_worker_re_reads_an_extended_rate_limit_window() {
        let host = std::sync::Arc::new(FakeHost::with_subscriptions(vec![sub_dm("acme")]));
        host.set_user_id(Some("U-me".to_owned()));
        let window = super::RateLimitWindow::new();
        window.hold(Duration::from_millis(50));
        let (tx, rx) = tokio::sync::mpsc::channel(2);
        tx.send(SocketEvent::Message(socket_message("D1", "im", "100.1", "U9", "hello")))
            .await
            .expect("queue the event");
        drop(tx);
        let host_side: std::sync::Arc<dyn SlackHost> = host.clone();
        let api_side: std::sync::Arc<dyn SlackApi> = host.clone();
        let started = tokio::time::Instant::now();
        let task = tokio::spawn(super::socket::deliver_events(
            host_side,
            api_side,
            "acme".to_owned(),
            window.clone(),
            rx,
        ));
        // The worker sleeps inside the first window; the extension starts
        // at the second hold, not at the first.
        tokio::time::sleep(Duration::from_millis(20)).await;
        window.hold(Duration::from_millis(300));
        task.await.expect("the worker ends");

        let held = started.elapsed();
        assert!(
            held >= Duration::from_millis(310) && held <= Duration::from_millis(325),
            "the worker waited the extended window, not the first and not longer: {held:?}",
        );
        assert_eq!(host.delivered().len(), 1, "the event is handled once the window closes");
    }

    /// **A failing class lookup is remembered, per conversation.** A
    /// conversation whose lookup keeps failing costs one call inside the
    /// window: the second classless event falls back to its own shape
    /// without asking again.
    #[tokio::test]
    async fn a_failed_class_lookup_costs_one_call_per_conversation() {
        let host = std::sync::Arc::new(FakeHost::with_subscriptions(vec![sub_dm("acme")]));
        host.set_user_id(Some("U-me".to_owned()));
        let reaction = |ts: &str| SocketEvent::Reaction {
            channel: "D404".to_owned(),
            ts: ts.to_owned(),
            name: "eyes".to_owned(),
            actor: Some("U9".to_owned()),
            added: true,
        };

        for ts in ["100.1", "101.1"] {
            let window = super::RateLimitWindow::new();
            let (tx, rx) = tokio::sync::mpsc::channel(2);
            tx.send(reaction(ts)).await.expect("queue the event");
            drop(tx);
            let host_side: std::sync::Arc<dyn SlackHost> = host.clone();
            let api_side: std::sync::Arc<dyn SlackApi> = host.clone();
            super::socket::deliver_events(host_side, api_side, "acme".to_owned(), window, rx).await;
        }

        assert_eq!(
            host.conversation_info_calls(),
            1,
            "the second event resolves the failure from the negative cache",
        );
        assert_eq!(host.delivered().len(), 0, "the fallback still reaches no DM subscriber");
    }

    /// **The class-failure cache is keyed by (workspace, conversation).**
    /// A second conversation and a second workspace each pay their own first
    /// lookup; a key missing either part would suppress them, and the repeat
    /// inside one key stays free.
    #[tokio::test]
    async fn the_class_failure_cache_is_keyed_by_workspace_and_conversation() {
        let host = std::sync::Arc::new(FakeHost::with_subscriptions(vec![sub_dm("acme")]));
        host.set_user_id(Some("U-me".to_owned()));
        let reaction = |channel: &str, ts: &str| SocketEvent::Reaction {
            channel: channel.to_owned(),
            ts: ts.to_owned(),
            name: "eyes".to_owned(),
            actor: Some("U9".to_owned()),
            added: true,
        };
        for (workspace, channel, ts) in
            [("acme", "D404", "100.1"), ("acme", "D405", "101.1"), ("other", "D404", "102.1")]
        {
            handle_event(host.as_ref(), host.as_ref(), workspace, reaction(channel, ts))
                .await
                .expect("handled");
        }
        handle_event(host.as_ref(), host.as_ref(), "acme", reaction("D404", "103.1"))
            .await
            .expect("handled");

        assert_eq!(
            host.conversation_info_calls(),
            3,
            "one lookup per (workspace, conversation); the repeat is cached",
        );
    }

    /// **A 429 from the class lookup opens the workspace's rate-limit
    /// window.** The lookup rides the same pump as every other event call:
    /// its throttle backs the workspace off instead of vanishing into the
    /// fallback.
    #[tokio::test]
    async fn a_classless_lookup_rate_limit_opens_the_workspace_window() {
        let host = std::sync::Arc::new(FakeHost::with_subscriptions(vec![sub_dm("acme")]));
        host.set_user_id(Some("U-me".to_owned()));
        host.set_conversation_info_rate_limited(Some(Duration::from_secs(7)));
        let window = super::RateLimitWindow::new();
        let (tx, rx) = tokio::sync::mpsc::channel(2);
        tx.send(SocketEvent::Reaction {
            channel: "D1".to_owned(),
            ts: "100.1".to_owned(),
            name: "eyes".to_owned(),
            actor: Some("U9".to_owned()),
            added: true,
        })
        .await
        .expect("queue the event");
        drop(tx);
        let host_side: std::sync::Arc<dyn SlackHost> = host.clone();
        let api_side: std::sync::Arc<dyn SlackApi> = host.clone();
        super::socket::deliver_events(host_side, api_side, "acme".to_owned(), window.clone(), rx)
            .await;

        let remaining = window.remaining().expect("the 429 opens the window");
        assert!(
            remaining > Duration::from_secs(5),
            "the window carries the lookup's retry-after: {remaining:?}",
        );
    }

    /// **A classless event is bounded by its own lookup window, not the
    /// request timeout, and never waits on a listing fill.** A lookup that
    /// never answers holds the event for [`super::socket::CLASS_LOOKUP_TIMEOUT`]
    /// and then falls back.
    #[tokio::test(start_paused = true)]
    async fn a_classless_lookup_is_bounded_not_a_fill_wait() {
        let host = std::sync::Arc::new(FakeHost::with_subscriptions(vec![sub_dm("acme")]));
        host.set_user_id(Some("U-me".to_owned()));
        host.set_conversation_info_delay(Some(Duration::from_secs(3600)));
        let started = tokio::time::Instant::now();
        let delivered = handle_event(
            host.as_ref(),
            host.as_ref(),
            "acme",
            SocketEvent::Reaction {
                channel: "D9".to_owned(),
                ts: "100.1".to_owned(),
                name: "eyes".to_owned(),
                actor: Some("U9".to_owned()),
                added: true,
            },
        )
        .await
        .expect("handled");
        let held = started.elapsed();

        assert_eq!(delivered, 0, "the fallback reaches no DM subscriber");
        // The literal 3-5 s the ruling sets, not the constant: a widened
        // constant would keep a self-referential assertion green.
        assert!(
            held >= Duration::from_secs(3) && held <= Duration::from_secs(5),
            "the event waits the lookup's own 3-5 s bound, not the 30 s request timeout: {held:?}",
        );
    }

    /// **An own reply in a DM thread seeds no channel follow.** The DM class
    /// delivers every DM reply; a seed under the Mentions owners would hand
    /// later DM replies to projects that never asked for them. Only a
    /// positively classified channel seeds.
    #[tokio::test]
    async fn an_own_post_in_a_dm_thread_seeds_no_channel_follow() {
        let host = FakeHost::with_subscriptions(vec![sub_mentions("acme")]);
        host.set_user_id(Some("U-me".to_owned()));
        let mut own = socket_message("D1", "im", "100.1", "U-me", "my reply");
        own.thread_ts = Some("90.0".to_owned());
        let delivered =
            handle_event(&host, &host, "acme", SocketEvent::Message(own)).await.expect("handled");
        assert_eq!(delivered, 0, "nothing is handed over");
        assert!(
            host.followed_threads("acme", "D1").is_empty(),
            "and no mention-owned row is seeded for a DM",
        );

        let mut answer = socket_message("D1", "im", "110.1", "U9", "the answer");
        answer.thread_ts = Some("90.0".to_owned());
        let delivered = handle_event(&host, &host, "acme", SocketEvent::Message(answer))
            .await
            .expect("handled");
        assert_eq!(delivered, 0, "the DM reply reaches no project that never asked for it");
    }

    /// **An unclassified own post seeds nothing.** Without the directory and
    /// without a channel type on the event, the class is unknown - and an
    /// unknown class is not treated as a channel.
    #[tokio::test]
    async fn an_unclassified_own_post_seeds_nothing() {
        let host = FakeHost::with_subscriptions(vec![sub_mentions("acme")]);
        host.set_user_id(Some("U-me".to_owned()));
        let mut own = socket_message("C9", "channel", "100.1", "U-me", "my reply");
        own.channel_type = None;
        own.thread_ts = Some("90.0".to_owned());
        let delivered =
            handle_event(&host, &host, "acme", SocketEvent::Message(own)).await.expect("handled");
        assert_eq!(delivered, 0, "nothing is handed over");
        let rows = host.followed_threads("acme", "C9");
        assert!(rows.is_empty(), "an unknown class seeds no row");
    }

    /// **A conversation watched in mentions mode covers the own-post seed
    /// gate.** His own non-mention post in a mentions-only watch matches
    /// nothing and anchors nothing, but the conversation IS watched, so the
    /// seed must not fire and give the Mentions owners a row the watch's
    /// owner never asked for.
    #[tokio::test]
    async fn an_own_post_in_a_mentions_only_watch_seeds_nothing() {
        let host = FakeHost::with_subscriptions(vec![
            sub_channel("acme", "C1", SlackWatchMode::MentionsOnly),
            sub_mentions("acme"),
        ]);
        host.set_user_id(Some("U-me".to_owned()));
        let mut own = socket_message("C1", "channel", "100.1", "U-me", "my reply");
        own.thread_ts = Some("90.0".to_owned());

        let delivered =
            handle_event(&host, &host, "acme", SocketEvent::Message(own)).await.expect("handled");

        assert_eq!(delivered, 0, "a non-mention post matches the mentions-only watch for nothing");
        let rows = host.followed_threads("acme", "C1");
        assert!(
            rows.is_empty(),
            "the watched conversation takes no mention-owned seed row: {rows:?}",
        );
    }

    /// **An own post in a thread another destination already owns seeds
    /// nothing.** The row's owners are the destinations; the seed must not
    /// add the Mentions owners to a thread that already has one.
    #[tokio::test]
    async fn an_own_post_in_an_owned_thread_seeds_no_second_follow() {
        // The row's owner holds a subscription somewhere in the workspace, so
        // the host keeps the owner on the row; the target set is non-empty.
        let mut alive = sub_channel("acme", "C0", SlackWatchMode::All);
        alive.project = "other".to_owned();
        let host = FakeHost::with_subscriptions(vec![sub_mentions("acme"), alive]);
        host.set_user_id(Some("U-me".to_owned()));
        host.seed_thread(
            "acme",
            "C9",
            "90.0",
            "90.0",
            vec![thread_owner("other", None)],
            Vec::new(),
        );
        let mut own = socket_message("C9", "channel", "100.1", "U-me", "my reply");
        own.thread_ts = Some("90.0".to_owned());

        handle_event(&host, &host, "acme", SocketEvent::Message(own)).await.expect("handled");

        let rows = host.followed_threads("acme", "C9");
        assert_eq!(rows.len(), 1, "the existing row is the only one: {rows:?}");
        assert_eq!(
            rows[0].owners,
            vec![thread_owner("other", None)],
            "and its destinations are unchanged",
        );
    }

    /// A forge post is already anchored where it landed; the echo does not
    /// seed a second follow at the same thread.
    #[tokio::test]
    async fn a_forge_post_echo_does_not_seed_a_followed_thread() {
        let host = FakeHost::with_subscriptions(vec![sub_mentions("acme")]);
        host.set_user_id(Some("U-me".to_owned()));
        host.record_own_post("acme", "C9", "100.1", Some(thread_owner("forge", None)));
        let mut own = socket_message("C9", "channel", "100.1", "U-me", "posted through forge");
        own.thread_ts = Some("90.0".to_owned());

        let delivered =
            handle_event(&host, &host, "acme", SocketEvent::Message(own)).await.expect("handled");

        assert_eq!(delivered, 0, "the echo reaches nobody");
        assert!(
            host.followed_threads("acme", "C9").is_empty(),
            "and seeds no row: the post path already anchored it",
        );
    }

    #[tokio::test]
    async fn a_socket_edit_carries_its_edit_stamp() {
        let host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);
        host.set_user_id(Some("U-me".to_owned()));
        let mut changed = socket_message("D1", "im", "100.1", "U9", "the new text");
        changed.edited = Some("200.2".to_owned());
        let delivered = handle_event(&host, &host, "acme", SocketEvent::Changed(changed))
            .await
            .expect("handled");
        assert_eq!(delivered, 1);
        assert_eq!(
            host.delivered()[0].edited.as_deref(),
            Some("200.2"),
            "the correction is distinct from the delivery it corrects",
        );
        assert_eq!(host.delivered()[0].text, "the new text");
    }

    #[tokio::test]
    async fn a_socket_delete_is_delivered_as_a_delete_notice() {
        let host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);
        host.set_user_id(Some("U-me".to_owned()));
        let previous = socket_message("D1", "im", "100.1", "U9", "gone now");
        let delivered = handle_event(
            &host,
            &host,
            "acme",
            SocketEvent::Deleted {
                channel: "D1".to_owned(),
                ts: "100.1".to_owned(),
                previous: Some(previous),
            },
        )
        .await
        .expect("handled");
        assert_eq!(delivered, 1);
        assert!(host.delivered()[0].deleted, "the notice is marked deleted");
        assert_eq!(host.delivered()[0].text, "gone now", "the text the event still knew");
    }

    #[tokio::test]
    async fn a_socket_reaction_is_delivered_unless_the_user_reacted() {
        let host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);
        host.set_user_id(Some("U-me".to_owned()));
        // A reaction's item carries no channel type; the directory is where
        // its DM class comes from, as it does in production. The live path
        // reads the cached listing only, so a sweep's walk fills it first.
        host.seed_history("D1", Vec::new());
        SlackHost::list_conversations_cached(&host, &host, "acme")
            .await
            .expect("a sweep has filled the directory");
        let delivered = handle_event(
            &host,
            &host,
            "acme",
            SocketEvent::Reaction {
                channel: "D1".to_owned(),
                ts: "100.1".to_owned(),
                name: "eyes".to_owned(),
                actor: Some("U9".to_owned()),
                added: true,
            },
        )
        .await
        .expect("handled");
        assert_eq!(delivered, 1);
        assert_eq!(
            host.delivered()[0].reaction,
            Some(forge_primitives::slack::SlackReaction { name: "eyes".to_owned(), added: true }),
        );
        let own = handle_event(
            &host,
            &host,
            "acme",
            SocketEvent::Reaction {
                channel: "D1".to_owned(),
                ts: "100.1".to_owned(),
                name: "eyes".to_owned(),
                actor: Some("U-me".to_owned()),
                added: false,
            },
        )
        .await
        .expect("handled");
        assert_eq!(own, 0, "the token user's own reaction is not news");
    }

    #[tokio::test]
    async fn a_socket_event_waits_out_a_post_in_flight_and_the_sweep_backfills() {
        let host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);
        host.set_user_id(Some("U-me".to_owned()));
        host.set_post_in_flight("acme", "D1", true);
        let delivered = handle_event(
            &host,
            &host,
            "acme",
            SocketEvent::Message(socket_message("D1", "im", "100.1", "U9", "hello")),
        )
        .await
        .expect("handled");
        assert_eq!(delivered, 0, "a post in flight is skipped, not delivered as news");
        assert!(host.delivered().is_empty());
    }

    #[tokio::test]
    async fn a_socket_event_refuses_the_poster_its_own_echo() {
        let host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);
        host.set_user_id(Some("U-me".to_owned()));
        host.record_own_post("acme", "D1", "100.1", Some(thread_owner("forge", None)));
        let delivered = handle_event(
            &host,
            &host,
            "acme",
            SocketEvent::Message(socket_message("D1", "im", "100.1", "U-me", "my own words")),
        )
        .await
        .expect("handled");
        assert_eq!(delivered, 0, "the session that posted through forge is not handed its echo");
    }

    /// **At-least-once is the accepted outcome across a restart.** The
    /// socket advances no durable cursor, so a message it delivered is
    /// offered again by the sweep once the in-memory delivery memory is
    /// gone (a restart). This test pins the trade rather than leaving it
    /// unexercised; a duplicate is the price of never losing one.
    #[tokio::test]
    async fn a_socket_delivered_message_is_offered_again_after_a_restart() {
        let host =
            FakeHost::with_subscriptions(vec![sub_channel("acme", "C1", SlackWatchMode::All)]);
        host.set_user_id(Some("U-me".to_owned()));
        // Slack timestamps compare as same-width strings; a shorter literal
        // would order the wrong way against a longer cursor.
        host.seed_history(
            "C1",
            vec![history_message("1765000100.000100", "U9", "over the socket")],
        );
        host.set_watermark("acme", "C1", "1765000000.000000");
        let delivered = handle_event(
            &host,
            &host,
            "acme",
            SocketEvent::Message(socket_message(
                "C1",
                "channel",
                "1765000100.000100",
                "U9",
                "over the socket",
            )),
        )
        .await
        .expect("handled");
        assert_eq!(delivered, 1, "the socket hands it over once");
        host.forget_deliveries();
        let swept = sweep_scope(&host, &host, "acme", SweepScope::Conversations, 5)
            .await
            .expect("the sweep runs");
        assert_eq!(
            swept.delivered, 1,
            "after a restart the sweep offers the same message again: at-least-once",
        );
    }

    /// The pump end to end against a real websocket on loopback: an
    /// `events_api` envelope is acknowledged with its own id and its message
    /// reaches the DM subscriber.
    #[tokio::test]
    async fn the_socket_pump_acks_an_envelope_and_delivers_it() {
        use tokio_tungstenite::tungstenite::Message as WsMessage;

        struct OneUrl {
            url: String,
            opens: std::sync::atomic::AtomicUsize,
        }

        #[async_trait::async_trait]
        impl super::socket::SocketApi for OneUrl {
            async fn open_connection(&self) -> Result<String, SlackError> {
                self.opens.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(self.url.clone())
            }
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local addr");
        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept");
            let mut ws = tokio_tungstenite::accept_async(stream).await.expect("handshake");
            ws.send(WsMessage::text(serde_json::json!({ "type": "hello" }).to_string()))
                .await
                .expect("hello");
            ws.send(WsMessage::text(
                serde_json::json!({
                    "envelope_id": "env-1",
                    "type": "events_api",
                    "payload": {
                        "type": "event_callback",
                        "event": {
                            "type": "message",
                            "channel": "D1",
                            "channel_type": "im",
                            "user": "U9",
                            "text": "over the socket",
                            "ts": "100.1"
                        }
                    }
                })
                .to_string(),
            ))
            .await
            .expect("event");
            let ack = ws.next().await.expect("an ack frame").expect("a readable frame");
            let text = ack.to_text().expect("the ack is text").to_owned();
            let _ = ack_tx.send(text);
        });

        let host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);
        host.set_user_id(Some("U-me".to_owned()));
        let shared = std::sync::Arc::new(host);
        let host_side: std::sync::Arc<dyn SlackHost> = shared.clone();
        let api_side: std::sync::Arc<dyn SlackApi> = shared.clone();
        let socket: std::sync::Arc<dyn super::socket::SocketApi> = std::sync::Arc::new(OneUrl {
            url: format!("ws://{addr}"),
            opens: std::sync::atomic::AtomicUsize::new(0),
        });
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
        let pump = tokio::spawn(super::socket::run_socket_pump(
            host_side,
            api_side,
            socket,
            "acme".to_owned(),
            super::RateLimitWindow::new(),
            shutdown_rx,
        ));

        let ack = tokio::time::timeout(std::time::Duration::from_secs(10), ack_rx)
            .await
            .expect("the pump acks in time")
            .expect("the ack reaches the test");
        assert_eq!(ack, r#"{"envelope_id":"env-1"}"#, "the envelope id goes back verbatim");
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        while shared.delivered().is_empty() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(shared.delivered()[0].text, "over the socket");
        drop(shutdown_tx);
        tokio::time::timeout(std::time::Duration::from_secs(10), pump)
            .await
            .expect("the pump stops on shutdown")
            .expect("the pump task ends cleanly");
        server.await.expect("the server task ends");
    }

    /// A `disconnect` frame ends the connection and the pump redials; the
    /// event on the second connection is still delivered. This is the
    /// resume half of "the sweep backfills what a reconnect missed".
    #[tokio::test]
    async fn the_socket_pump_redials_after_a_disconnect_and_resumes_delivery() {
        use tokio_tungstenite::tungstenite::Message as WsMessage;

        struct OneUrl {
            url: String,
            opens: std::sync::atomic::AtomicUsize,
        }

        #[async_trait::async_trait]
        impl super::socket::SocketApi for OneUrl {
            async fn open_connection(&self) -> Result<String, SlackError> {
                self.opens.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(self.url.clone())
            }
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local addr");
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("first accept");
            let mut ws = tokio_tungstenite::accept_async(stream).await.expect("first handshake");
            ws.send(WsMessage::text(
                serde_json::json!({ "type": "disconnect", "reason": "refresh_requested" })
                    .to_string(),
            ))
            .await
            .expect("disconnect");
            let (stream, _) = listener.accept().await.expect("second accept");
            let mut ws = tokio_tungstenite::accept_async(stream).await.expect("second handshake");
            ws.send(WsMessage::text(serde_json::json!({ "type": "hello" }).to_string()))
                .await
                .expect("hello");
            ws.send(WsMessage::text(
                serde_json::json!({
                    "envelope_id": "env-2",
                    "type": "events_api",
                    "payload": {
                        "type": "event_callback",
                        "event": {
                            "type": "message",
                            "channel": "D1",
                            "channel_type": "im",
                            "user": "U9",
                            "text": "after the redial",
                            "ts": "101.1"
                        }
                    }
                })
                .to_string(),
            ))
            .await
            .expect("event");
            let _ = ws.next().await.expect("an ack frame").expect("a readable frame");
        });

        let host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);
        host.set_user_id(Some("U-me".to_owned()));
        let shared = std::sync::Arc::new(host);
        let host_side: std::sync::Arc<dyn SlackHost> = shared.clone();
        let api_side: std::sync::Arc<dyn SlackApi> = shared.clone();
        let socket: std::sync::Arc<dyn super::socket::SocketApi> = std::sync::Arc::new(OneUrl {
            url: format!("ws://{addr}"),
            opens: std::sync::atomic::AtomicUsize::new(0),
        });
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
        let pump = tokio::spawn(super::socket::run_socket_pump(
            host_side,
            api_side,
            socket,
            "acme".to_owned(),
            super::RateLimitWindow::new(),
            shutdown_rx,
        ));
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
        while shared.delivered().is_empty() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(
            shared.delivered()[0].text,
            "after the redial",
            "the second connection's event is delivered",
        );
        drop(shutdown_tx);
        tokio::time::timeout(std::time::Duration::from_secs(10), pump)
            .await
            .expect("the pump stops on shutdown")
            .expect("the pump task ends cleanly");
        server.await.expect("the server task ends");
    }

    /// A group DM is the DM class too: the event's `mpim` class must reach
    /// the DirectMessages subscription, exactly as the directory's class
    /// does for a reaction whose item names none.
    #[tokio::test]
    async fn an_mpim_message_reaches_the_dm_class_subscriber() {
        let host = FakeHost::with_subscriptions(vec![sub_dm("acme")]);
        host.set_user_id(Some("U-me".to_owned()));
        let delivered = handle_event(
            &host,
            &host,
            "acme",
            SocketEvent::Message(socket_message("G1", "mpim", "100.1", "U9", "group hello")),
        )
        .await
        .expect("handled");
        assert_eq!(delivered, 1, "the DM class covers a group DM");
        assert_eq!(host.delivered()[0].conversation, "G1");
    }

    /// The workspace pump opens the socket its entry names and its shutdown
    /// joins that task: the connection closes before the pump returns, so
    /// no socket outlives the pump that owns it.
    #[tokio::test]
    async fn run_workspace_pump_opens_the_socket_and_joins_it_on_shutdown() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use tokio_tungstenite::tungstenite::Message as WsMessage;

        struct OneUrl {
            url: String,
            opens: std::sync::Arc<AtomicUsize>,
        }

        #[async_trait::async_trait]
        impl super::socket::SocketApi for OneUrl {
            async fn open_connection(&self) -> Result<String, SlackError> {
                self.opens.fetch_add(1, Ordering::SeqCst);
                Ok(self.url.clone())
            }
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local addr");
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept");
            let mut ws = tokio_tungstenite::accept_async(stream).await.expect("handshake");
            ws.send(WsMessage::text(serde_json::json!({ "type": "hello" }).to_string()))
                .await
                .expect("hello");
            ws.send(WsMessage::text(
                serde_json::json!({
                    "envelope_id": "env-pump",
                    "type": "events_api",
                    "payload": {
                        "type": "event_callback",
                        "event": {
                            "type": "message",
                            "channel": "D1",
                            "channel_type": "im",
                            "user": "U9",
                            "text": "over the pump socket",
                            "ts": "100.1"
                        }
                    }
                })
                .to_string(),
            ))
            .await
            .expect("event");
            let ack = ws.next().await.expect("an ack frame").expect("a readable frame");
            assert!(
                ack.to_text().expect("the ack is text").contains("env-pump"),
                "the pump acks before the test reads on",
            );
            // Hold the connection until the pump closes it on shutdown.
            while let Some(Ok(_)) = ws.next().await {}
        });

        let host = std::sync::Arc::new(FakeHost::with_subscriptions(vec![sub_dm("acme")]));
        host.set_user_id(Some("U-me".to_owned()));
        FakeHost::set_api_self(&host);
        let opens = std::sync::Arc::new(AtomicUsize::new(0));
        host.set_socket_api(std::sync::Arc::new(OneUrl {
            url: format!("ws://{addr}"),
            opens: std::sync::Arc::clone(&opens),
        }));
        let host_side: std::sync::Arc<dyn SlackHost> = host.clone();
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
        let pump = tokio::spawn(run_workspace_pump(
            host_side,
            "acme".to_owned(),
            3_600,
            3_600,
            0,
            shutdown_rx,
        ));
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
        while host.delivered().is_empty() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(host.delivered()[0].text, "over the pump socket");
        assert_eq!(opens.load(Ordering::SeqCst), 1, "the pump opened the socket its entry names");
        drop(shutdown_tx);
        tokio::time::timeout(std::time::Duration::from_secs(10), pump)
            .await
            .expect("the pump stops on shutdown")
            .expect("the pump task ends cleanly");
        tokio::time::timeout(std::time::Duration::from_secs(10), server)
            .await
            .expect("the socket task ended with the pump")
            .expect("the server saw the close");
    }

    /// The ack does not wait on delivery: while the author lookup is held,
    /// the envelope is still acknowledged. That ordering is what keeps the
    /// connection inside Slack's three-second window.
    #[tokio::test]
    async fn the_socket_ack_does_not_wait_for_delivery() {
        use tokio_tungstenite::tungstenite::Message as WsMessage;

        struct OneUrl {
            url: String,
        }

        #[async_trait::async_trait]
        impl super::socket::SocketApi for OneUrl {
            async fn open_connection(&self) -> Result<String, SlackError> {
                Ok(self.url.clone())
            }
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local addr");
        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept");
            let mut ws = tokio_tungstenite::accept_async(stream).await.expect("handshake");
            ws.send(WsMessage::text(serde_json::json!({ "type": "hello" }).to_string()))
                .await
                .expect("hello");
            ws.send(WsMessage::text(
                serde_json::json!({
                    "envelope_id": "env-ack",
                    "type": "events_api",
                    "payload": {
                        "type": "event_callback",
                        "event": {
                            "type": "message",
                            "channel": "D1",
                            "channel_type": "im",
                            "user": "U9",
                            "text": "ack first",
                            "ts": "100.1"
                        }
                    }
                })
                .to_string(),
            ))
            .await
            .expect("event");
            let ack = ws.next().await.expect("an ack frame").expect("a readable frame");
            let _ = ack_tx.send(ack.to_text().expect("the ack is text").to_owned());
            while let Some(Ok(_)) = ws.next().await {}
        });

        let host = std::sync::Arc::new(FakeHost::with_subscriptions(vec![sub_dm("acme")]));
        host.set_user_id(Some("U-me".to_owned()));
        let gate = host.gate_users_info();
        let host_side: std::sync::Arc<dyn SlackHost> = host.clone();
        let api_side: std::sync::Arc<dyn SlackApi> = host.clone();
        let socket: std::sync::Arc<dyn super::socket::SocketApi> =
            std::sync::Arc::new(OneUrl { url: format!("ws://{addr}") });
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
        let pump = tokio::spawn(super::socket::run_socket_pump(
            host_side,
            api_side,
            socket,
            "acme".to_owned(),
            super::RateLimitWindow::new(),
            shutdown_rx,
        ));

        let ack = tokio::time::timeout(std::time::Duration::from_secs(10), ack_rx)
            .await
            .expect("the pump acks while handling is blocked")
            .expect("the ack reaches the test");
        assert!(ack.contains("env-ack"), "the envelope id goes back: {ack}");
        assert!(
            host.delivered().is_empty(),
            "the delivery is still held in the author lookup, so the ack did not wait for it",
        );
        gate.add_permits(1);
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        while host.delivered().is_empty() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(host.delivered()[0].text, "ack first");
        drop(shutdown_tx);
        tokio::time::timeout(std::time::Duration::from_secs(10), pump)
            .await
            .expect("the pump stops on shutdown")
            .expect("the pump task ends cleanly");
        let _ = server.await;
    }

    /// A connection that cannot take the acknowledgement is redialled, not
    /// continued on: the pump asks for a fresh URL.
    #[tokio::test]
    async fn a_socket_that_cannot_take_an_ack_redials() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use tokio_tungstenite::tungstenite::Message as WsMessage;

        struct OneUrl {
            url: String,
            opens: std::sync::Arc<AtomicUsize>,
        }

        #[async_trait::async_trait]
        impl super::socket::SocketApi for OneUrl {
            async fn open_connection(&self) -> Result<String, SlackError> {
                self.opens.fetch_add(1, Ordering::SeqCst);
                Ok(self.url.clone())
            }
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local addr");
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept");
            let mut ws = tokio_tungstenite::accept_async(stream).await.expect("handshake");
            ws.send(WsMessage::text(
                serde_json::json!({
                    "envelope_id": "env-lost",
                    "type": "events_api",
                    "payload": {
                        "type": "event_callback",
                        "event": {
                            "type": "message",
                            "channel": "D1",
                            "channel_type": "im",
                            "user": "U9",
                            "text": "no ack room",
                            "ts": "100.1"
                        }
                    }
                })
                .to_string(),
            ))
            .await
            .expect("event");
            // Drop the connection without reading the ack: the pump cannot
            // complete the write and must ask for a new URL.
            drop(ws);
        });

        let host = std::sync::Arc::new(FakeHost::with_subscriptions(vec![sub_dm("acme")]));
        host.set_user_id(Some("U-me".to_owned()));
        FakeHost::set_api_self(&host);
        let opens = std::sync::Arc::new(AtomicUsize::new(0));
        host.set_socket_api(std::sync::Arc::new(OneUrl {
            url: format!("ws://{addr}"),
            opens: std::sync::Arc::clone(&opens),
        }));
        let host_side: std::sync::Arc<dyn SlackHost> = host.clone();
        let api_side: std::sync::Arc<dyn SlackApi> = host.clone();
        let socket: std::sync::Arc<dyn super::socket::SocketApi> = host
            .socket_api("acme", std::time::Duration::from_secs(1))
            .expect("the fake answers")
            .expect("the fake has a socket");
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
        let pump = tokio::spawn(super::socket::run_socket_pump(
            host_side,
            api_side,
            socket,
            "acme".to_owned(),
            super::RateLimitWindow::new(),
            shutdown_rx,
        ));
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        while opens.load(Ordering::SeqCst) < 2 && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(
            opens.load(Ordering::SeqCst) >= 2,
            "an ack that cannot be written ends the connection and redials",
        );
        drop(shutdown_tx);
        tokio::time::timeout(std::time::Duration::from_secs(10), pump)
            .await
            .expect("the pump stops on shutdown")
            .expect("the pump task ends cleanly");
        let _ = server.await;
    }

    /// **A panic in the socket task is not a shutdown.** The supervisor
    /// restarts the child with bounded backoff, and its restart record names
    /// the cause.
    #[tokio::test]
    async fn the_supervisor_restarts_a_panicked_socket_pump() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use tokio_tungstenite::tungstenite::Message as WsMessage;

        struct PanicOnce {
            url: String,
            opens: std::sync::Arc<AtomicUsize>,
        }

        #[async_trait::async_trait]
        impl super::socket::SocketApi for PanicOnce {
            async fn open_connection(&self) -> Result<String, SlackError> {
                let call = self.opens.fetch_add(1, Ordering::SeqCst);
                assert!(call > 0, "the socket double panics on its first open");
                Ok(self.url.clone())
            }
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local addr");
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept");
            let mut ws = tokio_tungstenite::accept_async(stream).await.expect("handshake");
            ws.send(WsMessage::text(serde_json::json!({ "type": "hello" }).to_string()))
                .await
                .expect("hello");
            while let Some(Ok(_)) = ws.next().await {}
        });

        let host = std::sync::Arc::new(FakeHost::with_subscriptions(vec![sub_dm("acme")]));
        host.set_user_id(Some("U-me".to_owned()));
        FakeHost::set_api_self(&host);
        let opens = std::sync::Arc::new(AtomicUsize::new(0));
        host.set_socket_api(std::sync::Arc::new(PanicOnce {
            url: format!("ws://{addr}"),
            opens: std::sync::Arc::clone(&opens),
        }));
        let host_side: std::sync::Arc<dyn SlackHost> = host.clone();
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
        let ((), log) = captured(async move {
            let pump = tokio::spawn(run_workspace_pump(
                host_side,
                "acme".to_owned(),
                3_600,
                3_600,
                0,
                shutdown_rx,
            ));
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
            while opens.load(Ordering::SeqCst) < 2 && tokio::time::Instant::now() < deadline {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            assert_eq!(
                opens.load(Ordering::SeqCst),
                2,
                "the supervisor restarted the panicked child",
            );
            drop(shutdown_tx);
            tokio::time::timeout(std::time::Duration::from_secs(10), pump)
                .await
                .expect("the pump stops on shutdown")
                .expect("the pump task ends cleanly");
        })
        .await;
        assert!(log.contains("slack_socket_supervisor_restart"), "the restart is recorded: {log}");
        assert!(log.contains("panicked"), "the record names the cause: {log}");
        let _ = server.await;
    }

    /// The interval pumps are supervised too: a task that panics is
    /// restarted with bounded backoff, and the record names the pump.
    #[tokio::test]
    async fn an_interval_pump_supervisor_restarts_a_panicked_task() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let runs = std::sync::Arc::new(AtomicUsize::new(0));
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
        let counter = std::sync::Arc::clone(&runs);
        let ((), log) = captured(async move {
            let supervisor = tokio::spawn(supervise_interval_pump(
                "test",
                "acme".to_owned(),
                shutdown_rx,
                move |_child| {
                    let counter = std::sync::Arc::clone(&counter);
                    Box::pin(async move {
                        let run = counter.fetch_add(1, Ordering::SeqCst);
                        assert!(run > 0, "the pump panics on its first run");
                    }) as futures::future::BoxFuture<'static, ()>
                },
            ));
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
            while runs.load(Ordering::SeqCst) < 2 && tokio::time::Instant::now() < deadline {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            assert_eq!(
                runs.load(Ordering::SeqCst),
                2,
                "the supervisor restarted the panicked task"
            );
            drop(shutdown_tx);
            tokio::time::timeout(std::time::Duration::from_secs(10), supervisor)
                .await
                .expect("the supervisor stops on shutdown")
                .expect("the supervisor task ends cleanly");
        })
        .await;
        assert!(log.contains("slack_pump_restart"), "the restart is recorded: {log}");
        assert!(log.contains("panicked"), "the record names the cause: {log}");
        assert!(log.contains("pump=\"test\""), "the record names the pump: {log}");
    }

    /// **A second envelope is acked while the first is still being handled.**
    /// The read loop never waits on delivery, which is what keeps acks inside
    /// Slack's three-second window.
    #[tokio::test]
    async fn a_second_envelope_is_acked_while_the_first_is_gated() {
        use tokio_tungstenite::tungstenite::Message as WsMessage;

        struct OneUrl {
            url: String,
        }

        #[async_trait::async_trait]
        impl super::socket::SocketApi for OneUrl {
            async fn open_connection(&self) -> Result<String, SlackError> {
                Ok(self.url.clone())
            }
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local addr");
        let (acks_tx, mut acks_rx) = tokio::sync::mpsc::channel(2);
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept");
            let mut ws = tokio_tungstenite::accept_async(stream).await.expect("handshake");
            ws.send(WsMessage::text(serde_json::json!({ "type": "hello" }).to_string()))
                .await
                .expect("hello");
            for (envelope, ts) in [("env-1", "100.1"), ("env-2", "100.2")] {
                ws.send(WsMessage::text(
                    serde_json::json!({
                        "envelope_id": envelope,
                        "type": "events_api",
                        "payload": {
                            "type": "event_callback",
                            "event": {
                                "type": "message",
                                "channel": "D1",
                                "channel_type": "im",
                                "user": "U9",
                                "text": format!("event {ts}"),
                                "ts": ts
                            }
                        }
                    })
                    .to_string(),
                ))
                .await
                .expect("event");
            }
            for _ in 0..2 {
                let ack = ws.next().await.expect("an ack frame").expect("a readable frame");
                acks_tx
                    .send(ack.to_text().expect("the ack is text").to_owned())
                    .await
                    .expect("the test reads acks");
            }
            while let Some(Ok(_)) = ws.next().await {}
        });

        let host = std::sync::Arc::new(FakeHost::with_subscriptions(vec![sub_dm("acme")]));
        host.set_user_id(Some("U-me".to_owned()));
        let gate = host.gate_users_info();
        let host_side: std::sync::Arc<dyn SlackHost> = host.clone();
        let api_side: std::sync::Arc<dyn SlackApi> = host.clone();
        let socket: std::sync::Arc<dyn super::socket::SocketApi> =
            std::sync::Arc::new(OneUrl { url: format!("ws://{addr}") });
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
        let pump = tokio::spawn(super::socket::run_socket_pump(
            host_side,
            api_side,
            socket,
            "acme".to_owned(),
            super::RateLimitWindow::new(),
            shutdown_rx,
        ));
        let first = tokio::time::timeout(std::time::Duration::from_secs(10), acks_rx.recv())
            .await
            .expect("the first ack in time")
            .expect("the first ack reaches the test");
        let second = tokio::time::timeout(std::time::Duration::from_secs(10), acks_rx.recv())
            .await
            .expect("the second ack in time")
            .expect("the second ack reaches the test");
        assert!(
            first.contains("env-1") && second.contains("env-2"),
            "both are acked: {first} {second}"
        );
        assert!(
            host.delivered().is_empty(),
            "the first event's handling is still gated, so the second ack did not wait for it",
        );
        gate.add_permits(2);
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        while host.delivered().is_empty() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(host.delivered()[0].text, "event 100.1");
        drop(shutdown_tx);
        tokio::time::timeout(std::time::Duration::from_secs(10), pump)
            .await
            .expect("the pump stops on shutdown")
            .expect("the pump task ends cleanly");
        let _ = server.await;
    }

    /// **The 429 window belongs to the workspace, not to one connection.** A
    /// worker that met a 429 opens it; a fresh worker over the same window
    /// waits it out before its first event.
    #[tokio::test]
    async fn a_rate_limit_window_outlives_the_worker() {
        let host = std::sync::Arc::new(FakeHost::with_subscriptions(vec![sub_dm("acme")]));
        host.set_user_id(Some("U-me".to_owned()));
        *host.user_info_rate_limited.lock().expect("lock") =
            Some(std::time::Duration::from_millis(300));
        let window = super::RateLimitWindow::new();
        let (tx, rx) = tokio::sync::mpsc::channel(2);
        tx.send(SocketEvent::Message(socket_message("D1", "im", "100.1", "U9", "first")))
            .await
            .expect("queue the event");
        drop(tx);
        let host_side: std::sync::Arc<dyn SlackHost> = host.clone();
        let api_side: std::sync::Arc<dyn SlackApi> = host.clone();
        super::socket::deliver_events(host_side, api_side, "acme".to_owned(), window.clone(), rx)
            .await;
        assert!(window.remaining().is_some(), "the 429 opened the workspace window");
        *host.user_info_rate_limited.lock().expect("lock") = None;
        let (tx, rx) = tokio::sync::mpsc::channel(2);
        tx.send(SocketEvent::Message(socket_message("D1", "im", "100.2", "U9", "second")))
            .await
            .expect("queue the event");
        drop(tx);
        let host_side: std::sync::Arc<dyn SlackHost> = host.clone();
        let api_side: std::sync::Arc<dyn SlackApi> = host.clone();
        let started = std::time::Instant::now();
        super::socket::deliver_events(host_side, api_side, "acme".to_owned(), window, rx).await;
        assert!(
            started.elapsed() >= std::time::Duration::from_millis(150),
            "the next worker waits out the window: {:?}",
            started.elapsed(),
        );
    }

    /// **A full queue never blocks the read loop.** All envelopes are acked
    /// while the first handling is gated; the drops are one warning for the
    /// episode and then debug, and the warning states both outcomes.
    #[tokio::test]
    async fn a_full_queue_drops_events_without_blocking_the_read_loop() {
        use tokio_tungstenite::tungstenite::Message as WsMessage;

        const ENVELOPES: usize = 67;

        struct OneUrl {
            url: String,
        }

        #[async_trait::async_trait]
        impl super::socket::SocketApi for OneUrl {
            async fn open_connection(&self) -> Result<String, SlackError> {
                Ok(self.url.clone())
            }
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local addr");
        let (acks_tx, mut acks_rx) = tokio::sync::mpsc::channel(ENVELOPES);
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept");
            let mut ws = tokio_tungstenite::accept_async(stream).await.expect("handshake");
            ws.send(WsMessage::text(serde_json::json!({ "type": "hello" }).to_string()))
                .await
                .expect("hello");
            for index in 0..ENVELOPES {
                ws.send(WsMessage::text(
                    serde_json::json!({
                        "envelope_id": format!("env-{index}"),
                        "type": "events_api",
                        "payload": {
                            "type": "event_callback",
                            "event": {
                                "type": "message",
                                "channel": "D1",
                                "channel_type": "im",
                                "user": "U9",
                                "text": format!("event {index}"),
                                "ts": format!("100.{index}")
                            }
                        }
                    })
                    .to_string(),
                ))
                .await
                .expect("event");
            }
            for _ in 0..ENVELOPES {
                ws.next().await.expect("an ack frame").expect("a readable frame");
                acks_tx.send(()).await.expect("the test counts acks");
            }
            while let Some(Ok(_)) = ws.next().await {}
        });

        let host = std::sync::Arc::new(FakeHost::with_subscriptions(vec![sub_dm("acme")]));
        host.set_user_id(Some("U-me".to_owned()));
        let gate = host.gate_users_info();
        let host_side: std::sync::Arc<dyn SlackHost> = host.clone();
        let api_side: std::sync::Arc<dyn SlackApi> = host.clone();
        let socket: std::sync::Arc<dyn super::socket::SocketApi> =
            std::sync::Arc::new(OneUrl { url: format!("ws://{addr}") });
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
        let ((), log) = captured(async move {
            let pump = tokio::spawn(super::socket::run_socket_pump(
                host_side,
                api_side,
                socket,
                "acme".to_owned(),
                super::RateLimitWindow::new(),
                shutdown_rx,
            ));
            for _ in 0..ENVELOPES {
                tokio::time::timeout(std::time::Duration::from_secs(10), acks_rx.recv())
                    .await
                    .expect("an ack in time")
                    .expect("every envelope is acked");
            }
            gate.add_permits(ENVELOPES);
            drop(shutdown_tx);
            tokio::time::timeout(std::time::Duration::from_secs(10), pump)
                .await
                .expect("the pump stops on shutdown")
                .expect("the pump task ends cleanly");
        })
        .await;
        assert_eq!(
            log.matches("the socket delivery queue is full").count(),
            1,
            "the episode warns once: {log}",
        );
        assert!(log.contains("still full"), "later drops repeat at debug: {log}");
        assert!(
            log.contains("a message is backfilled by the sweep"),
            "the warning states the message outcome: {log}",
        );
        assert!(
            log.contains("a delete or a reaction is lost"),
            "the warning states the notice outcome: {log}",
        );
        let _ = server.await;
    }

    /// One socket event writes the same budget record the sweeps do, with
    /// scope `socket` and the directory page and author lookup counted.
    #[tokio::test]
    async fn one_socket_event_reports_its_calls_with_scope_socket() {
        let host = std::sync::Arc::new(FakeHost::with_subscriptions(vec![sub_dm("acme")]));
        host.set_user_id(Some("U-me".to_owned()));
        let window = super::RateLimitWindow::new();
        let (tx, rx) = tokio::sync::mpsc::channel(2);
        tx.send(SocketEvent::Message(socket_message("D1", "im", "100.1", "U9", "hello")))
            .await
            .expect("queue the event");
        drop(tx);
        let host_side: std::sync::Arc<dyn SlackHost> = host.clone();
        let api_side: std::sync::Arc<dyn SlackApi> = host.clone();
        let ((), log) = captured(async move {
            super::socket::deliver_events(host_side, api_side, "acme".to_owned(), window, rx).await;
        })
        .await;
        assert!(log.contains("scope=\"socket\""), "the record names the socket path: {log}");
        assert!(
            log.contains("users_conversations=0"),
            "a live event reads the cached listing and spends no directory walk: {log}",
        );
        assert!(log.contains("users_info=1"), "the author lookup is counted: {log}");
    }

    /// **The socket's class lookup is on the meter.** A classless event's
    /// `conversations.info` attempt shows up in the socket budget record, so
    /// the fit against Slack's tiers includes the event path's calls.
    #[tokio::test]
    async fn a_classless_event_counts_its_lookup_on_the_socket_meter() {
        let host = std::sync::Arc::new(FakeHost::with_subscriptions(vec![sub_dm("acme")]));
        host.set_user_id(Some("U-me".to_owned()));
        let window = super::RateLimitWindow::new();
        let (tx, rx) = tokio::sync::mpsc::channel(2);
        tx.send(SocketEvent::Reaction {
            channel: "D404".to_owned(),
            ts: "100.1".to_owned(),
            name: "eyes".to_owned(),
            actor: Some("U9".to_owned()),
            added: true,
        })
        .await
        .expect("queue the event");
        drop(tx);
        let host_side: std::sync::Arc<dyn SlackHost> = host.clone();
        let api_side: std::sync::Arc<dyn SlackApi> = host.clone();
        let ((), log) = captured(async move {
            super::socket::deliver_events(host_side, api_side, "acme".to_owned(), window, rx).await;
        })
        .await;

        assert!(
            log.contains("conversations_info=1"),
            "the classless lookup is counted on the socket meter: {log}",
        );
    }

    /// **A hanging author lookup costs the display name, not the delivery.**
    /// The event path's `users.info` gets its own bound; a miss leaves the
    /// author empty and the message still lands.
    #[tokio::test(start_paused = true)]
    async fn a_hanging_author_lookup_costs_only_the_display_name() {
        let host = std::sync::Arc::new(FakeHost::with_subscriptions(vec![sub_dm("acme")]));
        host.set_user_id(Some("U-me".to_owned()));
        host.delay_user_info(Duration::from_secs(3600));
        let started = tokio::time::Instant::now();
        let delivered = handle_event(
            host.as_ref(),
            host.as_ref(),
            "acme",
            SocketEvent::Message(socket_message("D1", "im", "100.1", "U9", "hello")),
        )
        .await
        .expect("handled");
        let held = started.elapsed();

        assert_eq!(delivered, 1, "the message is delivered while the name is missing");
        assert!(host.delivered()[0].author.is_none(), "the name is missing, not invented");
        assert!(
            held >= Duration::from_secs(3) && held <= Duration::from_secs(5),
            "the event waits its own 3-5 s author bound, not the 30 s request timeout: {held:?}",
        );
    }

    /// **A hung author lookup warns once per author, naming the
    /// conversation and the user.** The first timeout is a warning about
    /// forge's own call; a repeat for the same author is debug.
    #[tokio::test(start_paused = true)]
    async fn a_hung_author_lookup_warns_once_per_author() {
        let host = std::sync::Arc::new(FakeHost::with_subscriptions(vec![sub_dm("acme")]));
        host.set_user_id(Some("U-me".to_owned()));
        host.delay_user_info(Duration::from_secs(3600));
        let event = |ts: &str| SocketEvent::Message(socket_message("D1", "im", ts, "U9", "hello"));

        let ((), log) = captured(async {
            handle_event(host.as_ref(), host.as_ref(), "acme", event("100.1"))
                .await
                .expect("handled");
        })
        .await;
        let warns = log
            .lines()
            .filter(|line| line.contains("WARN") && line.contains("slack_author_lookup_timed_out"))
            .count();
        assert_eq!(warns, 1, "the first timeout warns: {log}");
        assert!(log.contains("conversation=\"D1\""), "the line names the conversation: {log}");
        assert!(log.contains("user=\"U9\""), "and the user: {log}");

        let ((), log) = captured(async {
            handle_event(host.as_ref(), host.as_ref(), "acme", event("101.1"))
                .await
                .expect("handled");
        })
        .await;
        let warns = log
            .lines()
            .filter(|line| line.contains("WARN") && line.contains("slack_author_lookup_timed_out"))
            .count();
        assert_eq!(warns, 0, "a repeat for the same author is debug: {log}");
    }

    /// **The directory warm dies with its pump.** Driven through the real
    /// pump: the warm parks in a listing that never answers, shutdown fires,
    /// and the warm's future is dropped (cancelled), not detached to keep
    /// walking for a workspace nothing watches.
    #[tokio::test]
    async fn the_socket_pumps_directory_warm_is_cancelled_on_shutdown() {
        struct RefusingOpen;

        #[async_trait::async_trait]
        impl super::socket::SocketApi for RefusingOpen {
            async fn open_connection(&self) -> Result<String, SlackError> {
                Err(SlackError::Transport {
                    method: "apps.connections.open".to_owned(),
                    detail: "the test refuses the dial".to_owned(),
                })
            }
        }

        let host = std::sync::Arc::new(FakeHost::with_subscriptions(Vec::new()));
        let (entered, cancelled) = host.set_warm_hook();
        let window = super::RateLimitWindow::new();
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
        let host_side: std::sync::Arc<dyn SlackHost> = host.clone();
        let api_side: std::sync::Arc<dyn SlackApi> = host.clone();
        let socket: std::sync::Arc<dyn super::socket::SocketApi> =
            std::sync::Arc::new(RefusingOpen);
        let pump = tokio::spawn(super::socket::run_socket_pump(
            host_side,
            api_side,
            socket,
            "acme".to_owned(),
            window,
            shutdown_rx,
        ));
        tokio::time::timeout(Duration::from_secs(2), async {
            while !entered.load(std::sync::atomic::Ordering::SeqCst) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the pump started its directory warm");
        assert!(
            !cancelled.load(std::sync::atomic::Ordering::SeqCst),
            "the warm is still running while its pump is",
        );

        let _ = shutdown_tx.send(());
        pump.await.expect("the pump task ends");
        for _ in 0..50 {
            if cancelled.load(std::sync::atomic::Ordering::SeqCst) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(
            cancelled.load(std::sync::atomic::Ordering::SeqCst),
            "the warm is cancelled, not detached, when its pump stops",
        );
    }

    /// **A throttled `apps.connections.open` opens the shared window and the
    /// retry honours it.** The 429 is the one call the pump makes itself;
    /// without the hold the next open would land inside Slack's window.
    #[tokio::test]
    async fn a_throttled_socket_open_opens_the_window_and_floors_the_retry() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct ThrottleOnce {
            url: String,
            opens: std::sync::Arc<AtomicUsize>,
            first_at: std::sync::Arc<std::sync::Mutex<Option<std::time::Instant>>>,
        }

        #[async_trait::async_trait]
        impl super::socket::SocketApi for ThrottleOnce {
            async fn open_connection(&self) -> Result<String, SlackError> {
                let call = self.opens.fetch_add(1, Ordering::SeqCst);
                if call == 0 {
                    *self.first_at.lock().expect("lock") = Some(std::time::Instant::now());
                    return Err(SlackError::RateLimited {
                        method: "apps.connections.open".to_owned(),
                        retry_after: std::time::Duration::from_secs(2),
                    });
                }
                Ok(self.url.clone())
            }
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local addr");
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept");
            let mut ws = tokio_tungstenite::accept_async(stream).await.expect("handshake");
            while let Some(Ok(_)) = ws.next().await {}
        });

        let host = std::sync::Arc::new(FakeHost::with_subscriptions(vec![sub_dm("acme")]));
        host.set_user_id(Some("U-me".to_owned()));
        let opens = std::sync::Arc::new(AtomicUsize::new(0));
        let first_at = std::sync::Arc::new(std::sync::Mutex::new(None));
        let window = super::RateLimitWindow::new();
        let socket: std::sync::Arc<dyn super::socket::SocketApi> =
            std::sync::Arc::new(ThrottleOnce {
                url: format!("ws://{addr}"),
                opens: std::sync::Arc::clone(&opens),
                first_at: std::sync::Arc::clone(&first_at),
            });
        let host_side: std::sync::Arc<dyn SlackHost> = host.clone();
        let api_side: std::sync::Arc<dyn SlackApi> = host.clone();
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
        let pump = tokio::spawn(super::socket::run_socket_pump(
            host_side,
            api_side,
            socket,
            "acme".to_owned(),
            window.clone(),
            shutdown_rx,
        ));
        // The 429 opens the window.
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        while window.remaining().is_none() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(window.remaining().is_some(), "the throttled open opens the shared window");
        // The retry honours the floor: no earlier than the window.
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        while opens.load(Ordering::SeqCst) < 2 && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(opens.load(Ordering::SeqCst) >= 2, "the pump retried the open");
        let elapsed =
            first_at.lock().expect("lock").expect("the first attempt is stamped").elapsed();
        assert!(
            elapsed >= std::time::Duration::from_millis(1900),
            "the retry waits out the throttled open's window: {elapsed:?}",
        );
        drop(shutdown_tx);
        tokio::time::timeout(std::time::Duration::from_secs(10), pump)
            .await
            .expect("the pump stops on shutdown")
            .expect("the pump task ends cleanly");
        let _ = server.await;
    }

    /// **Only the bound is a warning.** A redial drain interrupted by a
    /// shutdown is the deliberate stop the pump was asked for; the captured
    /// record proves the production split.
    #[tokio::test]
    async fn the_drain_warning_fires_only_for_the_bound() {
        let ((), timed_out) = captured(async {
            super::socket::note_drain(super::socket::DrainOutcome::TimedOut, "acme", "closed");
        })
        .await;
        assert!(
            timed_out.contains("slack_socket_drain_abandoned"),
            "the bound is a warning: {timed_out}",
        );
        let ((), stopped) = captured(async {
            super::socket::note_drain(super::socket::DrainOutcome::Stopped, "acme", "closed");
        })
        .await;
        assert!(
            !stopped.contains("slack_socket_drain_abandoned"),
            "a deliberate stop is not a warning: {stopped}",
        );
    }
}
