//! The Slack subsystem: one client per configured workspace, the
//! subscription records sessions create, the durable sweep watermarks and
//! followed threads, the composed drafts held for a decision, and the pump's
//! life.
//!
//! # The host seams
//!
//! The workspace holds registration and routing; this module owns the state
//! machine. What it needs from its host arrives through three ports:
//!
//! - [`SlackStore`] is every read and write that must survive a restart
//!   (subscriptions, cursors, threads, the own-post ledger). A run with no
//!   store answers the no-store defaults, so the subsystem keeps one code
//!   path.
//! - [`SlackEmit`] is the frames a write or a draft produces, the
//!   announcement a subscription set moved, and the delivery of a matched
//!   batch into its subscriber's session.
//! - [`forge_primitives::AskSink`] is the ask number and settlement the host
//!   keeps; [`forge_primitives::AskSource`] is what a view reads back, and
//!   this module implements it, so a held draft cannot be drawn without
//!   being counted.
//!
//! Beyond the ports, the pump's HTTP client is a host-supplied factory
//! ([`PumpHttp`]) because the trusted roots are the agent layer's, which
//! this crate may not depend on - the same host-supplied shape
//! [`crate::gotify::GotifyHost::http_client`] is.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use forge_primitives::slack::{
    AnchorOrigin, DEFAULT_DM_POLL_SECONDS, DEFAULT_POLL_SECONDS, DEFAULT_STALE_AFTER_HOURS,
    DEFAULT_THREAD_IDLE_DAYS, MIN_DM_POLL_SECONDS, MIN_POLL_SECONDS, SlackConfig,
    SlackConversation, SlackDraft, SlackDraftAnswer, SlackDraftEnding, SlackFollowedThread,
    SlackMessage, SlackSubscription, SlackSubscriptionTarget, SlackThreadOwner, SlackThreadRecord,
    SlackWatchMode, ThreadAnchorClass, ThreadAnchorRewrite, ThreadOwnerAnchor, ThreadRowDrop,
};
use forge_primitives::{Ask, AskSink, AskSource, PendingAsk, PendingInteractionKind, SessionSlot};
use parking_lot::Mutex;
use tokio::sync::oneshot;
use uuid::Uuid;

/// A fresh thread row generation. **Seeded from the clock, not from one:**
/// the compared value is read back from the durable store, so a counter that
/// restarts at a small number can hand a fresh row the same generation a
/// persisted one carries, and a stale walk write would then be accepted.
/// Never zero, which is the legacy row's value.
fn next_thread_generation() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static SEED: std::sync::Once = std::sync::Once::new();
    SEED.call_once(|| {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::SystemTime::UNIX_EPOCH)
            .map_or(1, |elapsed| u64::try_from(elapsed.as_nanos()).unwrap_or(1));
        NEXT.store(nanos | 1, std::sync::atomic::Ordering::Relaxed);
    });
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

use crate::slack::socket::CLASS_LOOKUP_FAILURE_TTL;
use crate::slack::{
    AuthTest, CONVERSATION_TTL, CONVERSATION_WALK_TIMEOUT, ConversationWalk,
    MAX_CONVERSATION_PAGES, MENTION_CURSOR, REQUEST_TIMEOUT, SlackApi, SlackClient, SlackError,
    SlackHost, WalkFailure, WalkStop,
};

/// What ended a held draft, as the registry resolves it: the reader's
/// answer, or nothing at all when the asking session went away.
pub enum DraftResolution {
    Answered(SlackDraftAnswer),
    Abandoned,
}

/// One update the subsystem produces, in its own vocabulary. The host maps
/// each onto its wire frame.
pub enum SlackUpdate {
    /// A composed message is held; the draft is the card a view draws. The
    /// emit's report says whether an answering subscriber took it; the
    /// draft parks either way, and a client that attaches later reads it
    /// from `pending_asks`.
    PostPending { key: SessionSlot, draft: SlackDraft },
    /// A held draft ended, with the ending every client draws.
    DraftResolved { key: SessionSlot, id: Uuid, ending: SlackDraftEnding },
}

/// Report a failed row read behind a thread clock once per process, with
/// the cost named: the stamp or the clear is skipped, never applied to a
/// row the read could not identify.
fn report_thread_clock_read_failure(
    slack: &Slack,
    workspace: &str,
    conversation: &str,
    parent_ts: &str,
    error: &str,
) {
    if slack.first_sweep_mark_failure(workspace, "thread-clock", "read") {
        tracing::warn!(
            target: "forge_tools::slack",
            event_name = "slack_thread_clock_row_read_failed",
            workspace,
            conversation,
            parent = %parent_ts,
            %error,
            "reading a Slack thread row for its clock failed; the clock is not written",
        );
    } else {
        tracing::debug!(
            target: "forge_tools::slack::budget",
            event_name = "slack_thread_clock_row_read_failed",
            workspace,
            conversation,
            parent = %parent_ts,
            %error,
            "reading a Slack thread row for its clock still fails",
        );
    }
}

/// **A participating row's drop is nameable.** Losing a thread the user is
/// in stops its replies for good - the parent is outside the newest page,
/// so nothing re-anchors it - and the default filter drops debug, so every
/// site that removes such a row names it here. `idle_days` is the window
/// the row aged past, `None` when it lost its last owner and participant
/// instead.
/// **A participating row is named when it is dropped.** The only drop left
/// for one is emptiness - no owner and no participant remain to receive it -
/// because the idle prune never removes a participating row.
fn report_participating_thread_drop(
    workspace: &str,
    conversation: &str,
    parent_ts: &str,
    cursor: &str,
) {
    tracing::info!(
        target: "forge_tools::slack",
        event_name = "slack_participating_thread_dropped",
        workspace,
        conversation,
        parent = %parent_ts,
        cursor = %cursor,
        "dropping a participating Slack thread with no owners or participants left",
    );
}

/// `(workspace, conversation, parent ts)`, the key every per-thread clock
/// and cache uses.
type SlackThreadKey = (String, String, String);

/// The owner pair an anchor's alive-owner rule reconciles against.
type AliveOwners = HashSet<(String, Option<String>)>;

/// What an anchor prune reconciles against, read fresh per row: the
/// live ids (when the durable load succeeded, each with whether it records
/// thread high-water) and the alive owners.
type AnchorReconciliation = (Option<HashMap<Uuid, bool>>, AliveOwners);

/// What the delivery-claim map remembers about one (destination, message).
///
/// **A mark is presence, not identity.** A claim records its hold and a
/// commit records the delivery; a release gives back whatever mark the
/// message carries. That is the contract for a delivery claim, which is
/// never committed before its prompt starts: every production claim is
/// either in flight or settled with its prompt, so a release cannot race a
/// live claim of the same message.
enum DeliveryMark {
    /// Claimed by a hand-off in flight; its outcome is not known yet.
    InFlight(Instant),
    /// Handed over by a completed hand-off.
    Delivered(Instant),
}

impl DeliveryMark {
    fn at(&self) -> Instant {
        match self {
            Self::InFlight(at) | Self::Delivered(at) => *at,
        }
    }
}

/// Where the subsystem emits its updates and reaches the two host actions
/// that are not a wire frame of its own.
pub trait SlackEmit: Send + Sync {
    /// Emit one update, reporting whether a subscriber that can answer it
    /// took it. The report does not decide a held draft: the draft waits
    /// for the person however many subscribers are attached.
    fn emit(&self, update: SlackUpdate) -> bool;

    /// A subscription write moved `project`'s set. The frame carries both
    /// connectors' sets because they draw as one section, so the host
    /// composes it rather than this module.
    fn subscriptions_changed(&self, project: &str);

    /// Hand one conversation's or thread's matched messages to the
    /// destination session, as the one block they will be read as. The
    /// destination may be a subscriber or a participant holding no
    /// subscription. `class` is the watch class the pass matched it under,
    /// snapshotted at the match, so the claim it records cannot see a
    /// subscription changed after the pass. `corrections` is the per-parent
    /// set of edits the pass's read-through threads still owe, carried on
    /// the delivery claim so the shared edit watermark settles at the
    /// prompt's start under the full-coverage proof (#3284).
    fn deliver(
        &self,
        project: &str,
        team_role: Option<&str>,
        messages: &[SlackMessage],
        class: crate::slack::DeliveryClass,
        corrections: &[crate::slack::SlackEditCorrection],
    ) -> crate::slack::SlackDelivery;
}

/// The durable half of the subsystem: every read and write that must
/// survive a restart, one method per store call.
///
/// `available` is the run-with-no-store gate: a workspace whose store could
/// not open answers `false`, and the subsystem then takes the same
/// early-return path the per-call database guard used to. Every other method
/// answers the no-store default (`Ok(())`, `Ok(None)`, an empty list,
/// `Ok(false)`) so a caller that does not gate still sees nothing rather
/// than an error.
pub trait SlackStore: Send + Sync {
    fn available(&self) -> bool;
    fn insert_subscription(&self, subscription: &SlackSubscription) -> Result<(), String>;
    /// The durable set. Retained as the read the mutation witness expresses
    /// the old name heal with (`a_name_heal_racing_an_unsubscribe_does_not_resurrect_the_row`);
    /// the subsystem itself never lists the set to write it back, because a
    /// read and a write in separate critical sections is the shape
    /// [`Self::update_subscription`] exists to replace.
    fn list_subscriptions(&self) -> Result<Vec<SlackSubscription>, String>;
    fn remove_subscription(&self, id: Uuid) -> Result<bool, String>;

    /// Read-modify-write one durable subscription inside the host's own
    /// lock.
    ///
    /// `update` runs once with the stored row when `id` is present, and the
    /// row is written back; when it is absent nothing runs and nothing is
    /// inserted. `Ok(false)` reports that absence.
    ///
    /// **Nothing is inserted for a row that is gone**, which is the same
    /// guard [`Self::update_thread`] gives a followed thread: a name heal
    /// that read the durable set before an unsubscribe and wrote after it
    /// would resurrect the removed record, and for a thread-owned row the
    /// next boot's delivery would fall through to the orchestrator - exactly what
    /// the teardown exists to prevent.
    ///
    /// The host runs `update` under its database mutex, so `update` must
    /// not call back into this trait (the mutex is not reentrant), must not
    /// take the subsystem's subscription lock (the reverse order of
    /// `watch_slack_conversation` and `clear_slack_cursors_after_removal`),
    /// and must not change `stored.id` - the host writes the row under the
    /// new id and leaves the old one orphaned.
    fn update_subscription(
        &self,
        id: Uuid,
        update: &mut dyn FnMut(&mut SlackSubscription),
    ) -> Result<bool, String>;
    fn watermark(&self, workspace: &str, conversation: &str) -> Result<Option<String>, String>;
    fn set_watermark(&self, workspace: &str, conversation: &str, ts: &str) -> Result<(), String>;
    fn remove_watermark(&self, workspace: &str, conversation: &str) -> Result<bool, String>;
    fn watermark_conversations(&self, workspace: &str) -> Result<Vec<String>, String>;
    /// One followed thread's row, or `None`. **A healing read**: an
    /// undecodable row is quarantined and deleted and answers `None`, so the
    /// caller's guarded update can create the row afresh.
    fn thread(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
    ) -> Result<Option<SlackThreadRecord>, String>;
    fn set_thread(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
        record: &SlackThreadRecord,
    ) -> Result<(), String>;

    /// Read-modify-write one followed thread inside the host's own lock.
    ///
    /// `update` runs once, with the row as it stands (`None` when there is
    /// none) and may change it in place: leaving `None` deletes the row (or
    /// does nothing when there was none), leaving `Some` writes it. The
    /// return is the record now stored (`None` when the row was deleted or
    /// never existed) and whether the write landed. **An unchanged row is
    /// not written**: every write is a redb commit, an fsync on the async
    /// executor, and the probe re-runs its follow over the newest page every
    /// minute.
    ///
    /// **One critical section, not two.** A per-call read followed by a
    /// per-call write lets a teardown's prune read before a delivery's write
    /// and erase the owner that delivery just added. The workspace held one
    /// database guard across both before this state moved; this is that
    /// guard, through the port.
    ///
    /// The host runs `update` under its database mutex, so `update` must
    /// not call back into this trait (the mutex is not reentrant) and must
    /// not take the subsystem's subscription lock (the reverse order of
    /// `watch_slack_conversation` and `clear_slack_cursors_after_removal`).
    fn update_thread(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
        update: &mut dyn FnMut(&mut Option<SlackThreadRecord>),
    ) -> Result<(Option<SlackThreadRecord>, bool), String>;

    /// One conversation's followed threads. **A healing read** like
    /// [`Self::thread`]: undecodable rows are quarantined and deleted, in
    /// one transaction, before the answer returns.
    fn threads_for(
        &self,
        workspace: &str,
        conversation: &str,
    ) -> Result<Vec<(String, SlackThreadRecord)>, String>;
    /// Every followed thread of one workspace. **A healing read** like
    /// [`Self::thread`].
    fn threads_for_workspace(
        &self,
        workspace: &str,
    ) -> Result<Vec<(String, String, SlackThreadRecord)>, String>;

    /// Rewrite one subscription's anchors across the workspace's thread
    /// rows. Every anchor of `subscription` whose class matches `from`
    /// (`None` = any class) is dropped; a `Some(to)` anchors the same owner
    /// under that class in its place. Owners are recomputed from the
    /// remaining anchors, and a row left with no owners and no participants
    /// is removed. **Participants survive**: they joined by posting and
    /// outlive their subscriptions.
    ///
    /// **The outcome carries the rows removed even when a row's update
    /// fails part-way.** A removed row is gone from the store as its
    /// update lands, so the caller must run the drop contract for the
    /// outcome's removals before it logs the error: nothing that is
    /// already removed may be left unsettled.
    fn rewrite_thread_anchors(
        &self,
        workspace: &str,
        subscription: Uuid,
        from: Option<ThreadAnchorClass>,
        to: Option<ThreadAnchorClass>,
    ) -> ThreadAnchorRewrite;
    fn remove_thread(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
    ) -> Result<bool, String>;

    /// The newest reply of a thread already handed over to one destination,
    /// durable with the thread row. Held per (thread, owner) because a
    /// hand-off that failed for a second destination holds the shared
    /// cursor; this is what makes a revisit at any interval idempotent for
    /// the destinations that already received the replies.
    fn thread_delivery(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
        owner: &SlackThreadOwner,
    ) -> Result<Option<String>, String>;
    /// Record a delivery high-water, but only on the row the walk listed:
    /// `generation` is the row's generation as the walk read it, and a row
    /// pruned and re-created since takes no position from this walk.
    fn set_thread_delivery(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
        owner: &SlackThreadOwner,
        ts: &str,
        generation: u64,
    ) -> Result<(), String>;

    /// Mention hits a workspace already handed over, durable across
    /// restarts. The overlap floor derives from the cursor, so a hit inside
    /// it is re-offered every pass until the cursor moves past.
    fn mention_delivered(&self, workspace: &str) -> Result<Vec<(String, String)>, String>;
    /// Record a pass's delivered hits in ONE write: the durable set is
    /// rewritten per write, so a write per hit pays a commit per mention.
    fn mark_mentions_delivered(
        &self,
        workspace: &str,
        hits: &[(String, String)],
    ) -> Result<(), String>;

    /// The conversation a throttled pass of `scope` stopped at, so the next
    /// pass resumes there instead of restarting at the head of the listing.
    /// A pass that finishes cleanly clears it.
    fn sweep_resume(&self, workspace: &str, scope: &str) -> Result<Option<String>, String>;
    fn set_sweep_resume(
        &self,
        workspace: &str,
        scope: &str,
        conversation: Option<&str>,
    ) -> Result<(), String>;

    /// The followed thread a pass's replies slice stopped before, as
    /// `conversation\u{0}parent ts`. The thread walk is sliced across passes
    /// so a large followed set cycles in about twenty minutes rather than
    /// costing one call per thread every pass; this is where the slice
    /// resumes.
    fn thread_resume(&self, workspace: &str, scope: &str) -> Result<Option<String>, String>;
    fn set_thread_resume(
        &self,
        workspace: &str,
        scope: &str,
        position: Option<&str>,
    ) -> Result<(), String>;

    /// Clear a scope's thread resume mark when it still names
    /// `conversation`, in one compare-and-clear transaction. Returns whether
    /// the mark named the conversation and was cleared. A read-then-clear
    /// pair would race the pump's own `set_thread_resume`: a mark a pass
    /// wrote between the two calls could be erased.
    fn clear_thread_resume_if_names(
        &self,
        workspace: &str,
        scope: &str,
        conversation: &str,
    ) -> Result<bool, String>;

    /// When a scope's previous pass started, as a Slack `ts`. The DM scope's
    /// first-sight seed reads it as the boundary between "existed at the
    /// last pass" and "created while forge was down", which neither a
    /// process clock nor `now` minus a poll interval answers.
    fn sweep_instant(&self, workspace: &str, scope: &str) -> Result<Option<String>, String>;
    fn set_sweep_instant(&self, workspace: &str, scope: &str, instant: &str) -> Result<(), String>;

    /// The page cursor one conversation's history walk stopped at, or `None`
    /// when the last walk completed. Without it a backlog wider than a pass's
    /// slice restarts at the same leading page every pass.
    fn history_resume(&self, workspace: &str, conversation: &str)
    -> Result<Option<String>, String>;
    fn set_history_resume(
        &self,
        workspace: &str,
        conversation: &str,
        cursor: Option<&str>,
    ) -> Result<(), String>;

    /// The durable half of [`crate::slack::SlackHost::reply_resume`].
    fn reply_resume(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
    ) -> Result<Option<String>, String>;
    /// The durable half of [`crate::slack::SlackHost::set_reply_resume`]:
    /// the generation gate is the store's.
    fn set_reply_resume(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
        cursor: Option<&str>,
        generation: u64,
    ) -> Result<(), String>;

    /// Whether forge posted this message, and whether `owner` is the session
    /// that posted it. A row recorded with no owner refuses every session;
    /// one recorded by a session refuses only that session, so the thread's
    /// other participants still receive it.
    fn own_post_by(
        &self,
        workspace: &str,
        conversation: &str,
        ts: &str,
        owner: Option<&SlackThreadOwner>,
    ) -> Result<bool, String>;
    /// Whether forge posted this message at all, whoever posted it.
    fn own_post_any(&self, workspace: &str, conversation: &str, ts: &str) -> Result<bool, String>;
    fn record_own_post(
        &self,
        workspace: &str,
        conversation: &str,
        ts: &str,
        now: u64,
        owner: Option<&SlackThreadOwner>,
    ) -> Result<(), String>;
}

/// The pump's HTTP client, built by the host so the trusted roots stay with
/// the agent layer this crate does not depend on.
pub type PumpHttp = dyn Fn(Duration) -> Result<reqwest::Client, String> + Send + Sync;

/// Everything the workspace hands the subsystem when it is built.
pub struct SlackSeams {
    pub store: Arc<dyn SlackStore>,
    pub emit: Arc<dyn SlackEmit>,
    pub sink: Arc<dyn AskSink>,
    pub http: Arc<PumpHttp>,
}

/// How long a delivered message stays remembered. Long enough to cover a
/// sweep that re-runs after a 429 or a restart, short enough that the map
/// stays small.
///
/// **It must outlast every span that re-offers a message.** The mention
/// overlap re-reads [`crate::slack::MENTION_OVERLAP`] behind the cursor, so
/// a memory that lapsed at the same span would hand the newest hit over
/// again on the pass the overlap still offers it.
///
/// The span is derived from the shipped default clock, not the 30 s one a
/// workspace may configure. At the 5 s default the conversation slice is
/// three calls and the followed walk's floor is two, so the measured
/// 725-thread set cycles in 725 / (2 * 12) = about 30 minutes; the memory
/// takes two hours as its span - several cycles' margin - because the
/// block's high-water is skipped while the thread row trails the
/// conversation watermark, so a reply it delivered above the watermark has
/// no durable record and the next walk re-offers it. **Duplication over
/// loss is the ratified trade**, and the memory is what bounds it: two
/// hours covers the worst measured cycle (about thirty minutes) with room
/// for a busy batch's floor. **This map is the second line of defense**:
/// thread replies are deduped against a durable per-destination high-water
/// on the thread row, and mention hits against a durable seen set, so a
/// revisit at any interval is safe even after a restart empties this map.
/// The memory still absorbs the common re-run without a store read.
const DELIVERY_REMEMBER: Duration = Duration::from_secs(2 * 60 * 60);

const SECONDS_PER_DAY: u64 = 24 * 60 * 60;

/// How often a prune or follow re-derives its subscription snapshot when a
/// mutation completed between its check and the store write. The re-check
/// compares `slack_subs_generation`, so it refuses a change that bumped
/// before it; eight attempts is a generous bound against human-paced watch
/// changes, and a set that keeps moving leaves the row for the next pass
/// rather than pinning the caller.
const SUBSCRIPTION_RETRY_ATTEMPTS: u32 = 8;

/// The room the outer walk bound keeps over the inner budget plus one
/// request. A page started just before the budget mark can run its own full
/// request timeout, which lands exactly on the outer bound; without the
/// margin the outer timer can win a race it should lose, and the pages the
/// walk collected are thrown away with the future.
const WALK_TIMEOUT_MARGIN: Duration = Duration::from_secs(5);

/// Add `walked` to `held`, keeping the first row per conversation id: a
/// resumed slice answers only the pages after its cursor, so the pages an
/// earlier slice walked are merged in, never replaced.
fn merge_listing(held: &mut Vec<SlackConversation>, walked: Vec<SlackConversation>) {
    let mut seen: HashSet<String> = held.iter().map(|held| held.id.clone()).collect();
    for conversation in walked {
        if seen.insert(conversation.id.clone()) {
            held.push(conversation);
        }
    }
}

/// Whether Slack's error says the page cursor itself is unusable. Only then
/// is resuming futile, and the next walk must start from the head: a 429, a
/// transport failure or a timeout keeps the cursor, because re-walking up to
/// the page cap is exactly what starves the tail under throttling.
fn cursor_rejected(error: &SlackError) -> bool {
    matches!(error, SlackError::Api { error, .. } if error.contains("cursor"))
}

/// Whether one owner still owns a conversation's threads through a live
/// subscription: an all-replies conversation watch, or the DM class on a
/// conversation whose stored class says it is a DM. A mentions-only watch
/// and the Mentions search target own no threads, and an unstored class on a
/// DM-class subscription is kept: the prune never drops an owner it cannot
/// prove is uncovered.
fn thread_owner_owns(
    subscriptions: &[SlackSubscription],
    workspace: &str,
    conversation: &str,
    dm_class: Option<bool>,
    owner: &SlackThreadOwner,
) -> bool {
    subscriptions.iter().any(|subscription| {
        subscription.workspace == workspace
            && subscription.project == owner.project
            && subscription.team_role == owner.team_role
            && match &subscription.target {
                SlackSubscriptionTarget::Conversation { id, mode, .. } => {
                    id == conversation && matches!(mode, SlackWatchMode::All)
                }
                SlackSubscriptionTarget::DirectMessages => dm_class != Some(false),
                SlackSubscriptionTarget::Mentions => false,
            }
    })
}

/// The dedupe key for a delivered Slack message: one destination is
/// (project, owner, conversation, ts, edited), so an orchestrator and a thread in
/// one project never starve each other as "already delivered". The edit ts
/// is part of the identity because an edit keeps the message's own `ts`:
/// without it a correction reads as a re-run of the delivery it corrects and
/// never reaches the session.
pub type SlackDeliveryKey = (String, Option<String>, String, String, Option<String>, String);

/// The age of a Slack `ts` in whole days, read from its seconds prefix.
/// The fraction is cursor precision, not calendar precision; the coarse
/// prefix is all the idle check needs. An unparseable cursor reads as
/// ancient and drops the row.
fn thread_idle_days(cursor: &str) -> u64 {
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|now| now.as_secs())
        .unwrap_or_default();
    let cursor_secs: u64 = cursor.split('.').next().and_then(|secs| secs.parse().ok()).unwrap_or(0);
    now.saturating_sub(cursor_secs) / SECONDS_PER_DAY
}

/// One running workspace pump: the signal that stops it, the task that runs
/// it, and the generation that identifies this instance. **Liveness belongs
/// to a pump instance, not to a label**: a write is accepted only from the
/// generation the registry currently holds, and a pump a stop removed can
/// never write again.
struct SlackPump {
    shutdown: oneshot::Sender<()>,
    task: tokio::task::JoinHandle<()>,
    generation: u64,
}

/// One client per configured workspace, keyed by its label.
///
/// Held as [`SlackApi`] rather than the concrete client so a test can
/// substitute a double and drive a real facade against it. `Debug` is
/// hand-written because a trait object is not, and it prints only the
/// labels: a client is not a thing worth printing.
#[derive(Default)]
pub struct SlackWorkspaces {
    clients: BTreeMap<String, Arc<dyn SlackApi>>,
}

impl std::fmt::Debug for SlackWorkspaces {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SlackWorkspaces").field("labels", &self.labels()).finish()
    }
}

impl SlackWorkspaces {
    /// Labels key the clients a project's binding resolves to and name the
    /// workspace in the Inspector, so they must be distinct and the token
    /// must be present.
    pub fn from_config(configs: &[SlackConfig], http: &reqwest::Client) -> Result<Self, String> {
        validate_configs(configs)?;
        let clients: BTreeMap<String, Arc<dyn SlackApi>> = configs
            .iter()
            .map(|config| {
                let client = Arc::new(SlackClient::new(http.clone(), config.token.clone()));
                (config.workspace.trim().to_owned(), client as Arc<dyn SlackApi>)
            })
            .collect();
        Ok(Self { clients })
    }

    /// A set built from caller-supplied APIs, so a test can drive a real
    /// facade against a double instead of a live workspace.
    #[cfg(any(test, feature = "testing"))]
    pub fn from_apis(apis: BTreeMap<String, Arc<dyn SlackApi>>) -> Self {
        Self { clients: apis }
    }

    pub fn is_empty(&self) -> bool {
        self.clients.is_empty()
    }

    /// Every configured label, sorted (the map is ordered).
    pub fn labels(&self) -> Vec<String> {
        self.clients.keys().cloned().collect()
    }

    pub fn client(&self, label: &str) -> Option<Arc<dyn SlackApi>> {
        self.clients.get(label).cloned()
    }

    /// Prove every token at boot. A failure is reported, never fatal:
    /// one dead workspace must not stop forge from booting.
    pub async fn verify_all(&self) -> Vec<(String, Result<AuthTest, String>)> {
        let mut out = Vec::new();
        for (label, client) in &self.clients {
            let result = client.auth_test().await.map_err(|err| err.to_string());
            out.push((label.clone(), result));
        }
        out
    }
}

/// The semantic checks a `[[slack]]` list must pass. Shared by the boot's
/// client build and the config loader, so a reload refuses what a restart
/// refuses.
pub fn validate_configs(configs: &[SlackConfig]) -> Result<(), String> {
    let mut labels: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
    for config in configs {
        let label = config.workspace.trim();
        if label.is_empty() {
            return Err("a [[slack]] entry has an empty workspace label".to_owned());
        }
        if config.token.trim().is_empty() {
            return Err(format!("slack workspace '{label}' has an empty token"));
        }
        if config.app_token.as_deref().is_some_and(|token| token.trim().is_empty()) {
            return Err(format!(
                "slack workspace '{label}' has an empty app_token; remove the key for a \
                 polling-only workspace"
            ));
        }
        // A zero interval is a spin, not a preference: refuse it by name
        // rather than silently raising it, so the setting is corrected.
        if config.poll_seconds == 0 {
            return Err(format!(
                "slack workspace '{label}' sets poll_seconds = 0; the fastest sweep is \
                 {MIN_POLL_SECONDS} s"
            ));
        }
        if config.dm_poll_seconds == 0 {
            return Err(format!(
                "slack workspace '{label}' sets dm_poll_seconds = 0; the fastest DM sweep is \
                 {MIN_DM_POLL_SECONDS} s"
            ));
        }
        if !labels.insert(label) {
            return Err(format!("two [[slack]] entries share the label '{label}'"));
        }
    }
    Ok(())
}

/// The two configurable clocks a pump runs on, with their floors applied.
/// A value below its floor is the overrun the key exists to prevent, so it
/// is raised rather than obeyed; zero is refused at load and never reaches
/// here.
fn pump_intervals(entry: Option<&SlackConfig>) -> (u64, u64) {
    (
        entry.map_or(DEFAULT_POLL_SECONDS, |config| config.poll_seconds).max(MIN_POLL_SECONDS),
        entry
            .map_or(DEFAULT_DM_POLL_SECONDS, |config| config.dm_poll_seconds)
            .max(MIN_DM_POLL_SECONDS),
    )
}

/// The distinct projects a set of subscriptions belongs to, in the order the
/// subscriptions carry them: one announcement per project a write moved.
fn projects_of(subscriptions: &[SlackSubscription]) -> Vec<String> {
    let mut projects: Vec<String> = Vec::new();
    for sub in subscriptions {
        if !projects.contains(&sub.project) {
            projects.push(sub.project.clone());
        }
    }
    projects
}

/// One composed Slack message held for a decision: the session that asked,
/// the draft itself, and the sender the blocked Slack handler awaits.
///
/// The draft rides beside the sender for the same reason the permission and
/// question requests do - the stream carries it once, so a view that
/// attached after it landed has nothing else to draw the dock from.
struct ParkedSlackDraft {
    owner: SessionSlot,
    draft: SlackDraft,
    sender: oneshot::Sender<SlackDraftAnswer>,
}

/// The Slack subsystem's state: the clients, the subscription set each pump
/// sweeps, the durable cursors and threads, the held drafts and the pump
/// handles.
///
/// The workspace holds one `Arc` of this and implements the seams above; a
/// long-lived task (a pump, a retry) holds a `Weak` so the workspace can drop
/// while it runs.
pub struct Slack {
    clients: Arc<SlackWorkspaces>,
    /// The live `[[slack]]` list, swapped by the workspace on a reload so a
    /// workspace's idle window and stale age follow the config a boot would
    /// read.
    config: Arc<parking_lot::RwLock<Vec<SlackConfig>>>,
    store: Arc<dyn SlackStore>,
    emit: Arc<dyn SlackEmit>,
    sink: Arc<dyn AskSink>,
    http: Arc<PumpHttp>,
    /// Active Slack subscriptions (`mcp__forge__slack`). The set each
    /// workspace's pump sweeps. Durable ones are also persisted through the
    /// store and reloaded here at boot.
    slack_subs: Mutex<Vec<SlackSubscription>>,
    /// **The set's generation, bumped under its guard on every mutation.**
    /// A prune or follow snapshots the set and its generation, releases the
    /// guard before the store's synchronous commit - a fsync that under disk
    /// pressure stalls every subscription read with no timeout (#3289) - and
    /// re-checks the generation inside the store's own guarded update.
    ///
    /// **The re-check refuses a completed mutation, not a racing one.** A
    /// mutation that bumped before the check turns the write into a no-op
    /// and the caller re-derives from the new set. A mutation still inside
    /// its own critical section when the check runs can land after it: a
    /// watch change edits the set before its durable insert takes the
    /// database lock this write holds, so its bump waits but its edit does
    /// not. The residues are #3293 (that insert under the guard),
    /// `remove_slack_subscriptions_for_worker` and
    /// `remove_slack_subscription_owned_by` and the conversation-name heal
    /// (which bump with no store write to order them), and a rewrite that
    /// failed part-way (it cannot create a row a prune deleted).
    slack_subs_generation: std::sync::atomic::AtomicU64,
    /// The running Slack pumps, one per workspace label, each with the
    /// signal that stops it and its task. Slack has a pump per `[[slack]]`
    /// entry where Gotify has a single server and a single handle. The task
    /// handle is kept so a pump that died can be replaced rather than
    /// blocking its label for the life of the process.
    slack_subsystem: Mutex<BTreeMap<String, SlackPump>>,
    /// The counter that mints a pump instance's generation. A label's next
    /// pump never shares its predecessor's generation, so a late liveness
    /// write from the predecessor is refused rather than drawn.
    slack_pump_generation: std::sync::atomic::AtomicU64,
    /// How many pumps this subsystem has ever spawned. The start/stop tests
    /// read it to prove two concurrent starts spawn one task, not two.
    slack_pump_spawns: std::sync::atomic::AtomicU64,
    /// How many pump clients this subsystem has built. The start tests read
    /// it to prove a start over a live pump builds none.
    slack_client_builds: std::sync::atomic::AtomicU64,
    /// A test probe run inside the start's critical section, between the
    /// registry checks and the spawn. It pins that the window holds the
    /// registry lock: a start that split the lock there would let a second
    /// start interleave, and the probe's `try_lock` would succeed.
    #[cfg(test)]
    slack_start_probe: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// Fires before each prune row is reconciled, outside the subscription
    /// guard, so a test can land a subscription between rows - the window
    /// the held guard exists to close.
    #[cfg(any(test, feature = "testing"))]
    slack_prune_row_hook: Mutex<Option<Box<dyn FnMut() + Send>>>,
    /// Fires between a follow's class check and its store write, with the
    /// subscription guard released. Test-only: the window a watch change
    /// lands in, where the generation re-check refuses the stale write
    /// (#3289).
    #[cfg(any(test, feature = "testing"))]
    slack_follow_check_hook: Mutex<Option<Box<dyn FnMut() + Send>>>,
    /// Fires inside a watch change, after its subscription write and before
    /// its anchor rewrite, outside the subscription guard. Test-only: the
    /// window two racing watch changes interleave in (#3290).
    #[cfg(any(test, feature = "testing"))]
    slack_watch_rewrite_hook: Mutex<Option<Box<dyn FnMut() + Send>>>,
    /// Per-workspace pump liveness for the Inspector's SLACK section.
    /// Keyed by label for the same reason.
    slack_connected: Mutex<BTreeMap<String, bool>>,
    /// Conversations forge has a post in flight into, keyed
    /// `(workspace, the resolved conversation)`, each entry a stamp per
    /// live call: one post call with its ledger write, or one upload's
    /// shares read. The sweep skips a conversation while any stamp is
    /// within budget, because the message can reach history before its ts
    /// is ledgered; a stamp past the request timeout is expired, never
    /// obeyed, so a stalled call cannot silence the conversation.
    slack_inflight: Mutex<HashMap<(String, String), Vec<SlackPostStamp>>>,
    /// The authenticated user's id per workspace, resolved once by the
    /// boot `auth.test` and needed to recognise `<@U...>` mentions.
    slack_user_ids: Mutex<BTreeMap<String, String>>,
    /// Display names resolved per `(workspace, user id)`, so a message from
    /// a known author costs no `users.info` call.
    slack_user_names: Mutex<BTreeMap<(String, String), String>>,
    /// The conversation listing per workspace, with when it was walked.
    /// Both sweeps and every tool call that names a conversation read the
    /// same directory; a walk per call is what the audit measured, so the
    /// listing is shared for [`CONVERSATION_TTL`].
    slack_conversations: Mutex<BTreeMap<String, (Instant, Vec<SlackConversation>)>>,
    /// The page cursor a directory walk stopped at when its budget ran out,
    /// per workspace. Process-local on purpose: a pass resumes a walk, while
    /// a restart starts a fresh one rather than trusting a position whose
    /// earlier pages it does not hold.
    slack_conversation_resumes: Mutex<BTreeMap<String, String>>,
    /// The classes classless events' bounded `conversations.info` lookups
    /// learned, per workspace and conversation, so a repeated classless
    /// event in one conversation spends no second lookup. **Successes are
    /// remembered for good** (a conversation's class does not change);
    /// failures are the separate negative cache below, and it expires.
    slack_conversation_classes: Mutex<BTreeMap<(String, String), SlackConversation>>,
    /// When each conversation's class lookup last failed, per workspace and
    /// conversation. A failing conversation costs no repeated lookups inside
    /// [`CLASS_LOOKUP_FAILURE_TTL`]; the entry is pruned as it expires.
    slack_class_lookup_failures: Mutex<BTreeMap<(String, String), Instant>>,
    /// One in-flight listing walk per workspace. The cache miss is
    /// single-flight: two callers arriving together - the two pumps at
    /// boot, or a tool call overlapping a pass - would both see an empty
    /// cache and each spend a `users.conversations` call; the per-workspace
    /// lock makes the second wait and read what the first cached.
    slack_conversation_walks: tokio::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// `(workspace, user id)` pairs whose failed lookup has been reported, so
    /// a persistent failure says so once rather than on every tick.
    slack_author_failures: Mutex<HashSet<(String, String)>>,
    /// `(workspace, user id)` pairs whose failed DRAFT tag lookup has been
    /// reported. Kept apart from the author set so a draft's miss does not
    /// spend the once-per-author line the sweep relies on.
    slack_draft_user_failures: Mutex<HashSet<(String, String)>>,
    /// `(workspace, scope, kind)` triples whose failed sweep-mark read or
    /// write has been reported, so a store that cannot answer says so once
    /// rather than on every pass. The entry lives for the process: a later
    /// success does not clear it, so a failure that clears and returns stays
    /// reported until the next restart.
    slack_sweep_mark_failures: Mutex<HashSet<(String, String, String)>>,
    /// `(workspace, conversation, parent ts)` whose failed thread read has
    /// been reported, so a persistent failure says so once rather than on
    /// every park.
    slack_thread_failures: Mutex<HashSet<(String, String, String)>>,
    /// Conversations that answered `channel_not_found` and that the
    /// directory has not named since, keyed `(workspace, conversation)`.
    /// In memory: a restart retries each once, which is the cheap direction,
    /// and the mark only decides whether the read is attempted - the
    /// subscription and the user's own records are untouched.
    slack_gone_conversations: Mutex<HashSet<(String, String)>>,
    /// When each followed thread was last read whole, keyed
    /// `(workspace, conversation, parent ts)`. In memory: a restart costs one
    /// extra whole read per thread, which is cheaper than a schema.
    slack_thread_full_reads: Mutex<HashMap<SlackThreadKey, (u64, Instant)>>,
    /// Followed threads whose next walk is their first since the row was
    /// created, keyed the same way.
    slack_thread_first_walks: Mutex<HashMap<(String, String, String), u64>>,
    /// When a walk first found each thread's conversation unclassified, so
    /// the wait is named once per thread and the cursor hold is bounded by
    /// the listing's TTL. In memory: a restart can hold a thread one TTL
    /// longer, which is the cheap direction.
    slack_unclassified_threads: Mutex<HashMap<(String, String, String), Instant>>,
    /// Consecutive passes each `(workspace, scope)` thread walk spent
    /// without reaching its persisted resume mark. In memory: a restart
    /// gives the mark a fresh run, and the sweep clears it after
    /// [`crate::slack::THREAD_RESUME_STALL_PASSES`] anyway.
    slack_thread_walk_stalls: Mutex<HashMap<(String, String), usize>>,
    /// Cache of each thread row's persisted edit stamp, keyed the same way: an
    /// edit is measured against this, never against the reply cursor. A miss
    /// reads the row, because the stamp has to outlive the process.
    slack_thread_edit_watermarks: Mutex<HashMap<SlackThreadKey, (u64, String)>>,
    /// Conversations whose own-post ledger could not be read this run,
    /// keyed `(workspace, conversation)`. The read is retried on every
    /// message; this only decides whether the failure is worth a line a
    /// reader sees, once rather than per message.
    slack_ledger_failures: Mutex<HashSet<(String, String)>>,
    /// Composed Slack messages held for the user's decision, keyed by
    /// draft id and carrying the session that asked. The owner is stored
    /// beside it so an answer is only ever applied by the session it was
    /// addressed to.
    slack_drafts: Mutex<HashMap<Uuid, ParkedSlackDraft>>,
    /// Slack messages handed to a session recently, keyed by
    /// `(project, owner, conversation, ts)`. A sweep re-runs a batch
    /// whenever a 429 lands mid-sweep, a watermark write fails, or the
    /// process dies between the two - this is what makes that re-run
    /// idempotent rather than a re-delivery.
    slack_recently_delivered: Mutex<HashMap<SlackDeliveryKey, DeliveryMark>>,
    /// Set at boot when the durable Slack subscriptions could not be
    /// read. The Inspector SLACK section reads it: without it the empty
    /// subscription set would hide the failure.
    slack_load_failed: std::sync::atomic::AtomicBool,
    /// The last time each workspace's user-id retry ran, so a failing
    /// `auth.test` is retried at most once a minute rather than per sweep.
    slack_user_id_retries: Mutex<BTreeMap<String, SystemTime>>,
    /// Set the first time [`Slack::start_slack_verification`] runs.
    /// Subsequent calls early-return to avoid spawning duplicate probes.
    slack_verification_started: std::sync::atomic::AtomicBool,
    /// How many release calls this subsystem has made, so a host test can
    /// assert a batch is handed back exactly once.
    #[cfg(any(test, feature = "testing"))]
    slack_delivery_releases: std::sync::atomic::AtomicU64,
}

/// **A refused follow is explained, not guessed at.** The write is dropped
/// to close a permanent-delivery window; the line names the thread and the
/// stale subscription on `forge_tools::slack::anchor`, a target the default
/// directives keep, so the drop stays visible under a default install.
pub(crate) fn log_stale_anchor_follow(
    workspace: &str,
    conversation: &str,
    parent_ts: &str,
    subscription: Uuid,
    class: ThreadAnchorClass,
) {
    tracing::debug!(
        target: "forge_tools::slack::anchor",
        event_name = "slack_thread_anchor_stale",
        workspace,
        conversation,
        parent = %parent_ts,
        subscription = %subscription,
        class = ?class,
        "refusing a Slack thread follow: its subscription is gone or has narrowed",
    );
}

impl Slack {
    /// Build the subsystem. `subscriptions` is what the workspace loaded from
    /// the store at boot; `load_failed` is whether that read failed, so the
    /// Inspector can say the empty set is not the truth.
    pub fn new(
        clients: Arc<SlackWorkspaces>,
        config: Vec<SlackConfig>,
        subscriptions: Vec<SlackSubscription>,
        load_failed: bool,
        seams: SlackSeams,
    ) -> Self {
        Self {
            clients,
            config: Arc::new(parking_lot::RwLock::new(config)),
            store: seams.store,
            emit: seams.emit,
            sink: seams.sink,
            http: seams.http,
            slack_subs: Mutex::new(subscriptions),
            slack_subs_generation: std::sync::atomic::AtomicU64::new(0),
            slack_subsystem: Mutex::new(BTreeMap::new()),
            slack_pump_generation: std::sync::atomic::AtomicU64::new(0),
            slack_pump_spawns: std::sync::atomic::AtomicU64::new(0),
            slack_client_builds: std::sync::atomic::AtomicU64::new(0),
            #[cfg(test)]
            slack_start_probe: Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            slack_prune_row_hook: Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            slack_follow_check_hook: Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            slack_watch_rewrite_hook: Mutex::new(None),
            slack_connected: Mutex::new(BTreeMap::new()),
            slack_inflight: Mutex::new(HashMap::new()),
            slack_user_ids: Mutex::new(BTreeMap::new()),
            slack_user_names: Mutex::new(BTreeMap::new()),
            slack_conversations: Mutex::new(BTreeMap::new()),
            slack_conversation_resumes: Mutex::new(BTreeMap::new()),
            slack_conversation_classes: Mutex::new(BTreeMap::new()),
            slack_class_lookup_failures: Mutex::new(BTreeMap::new()),
            slack_conversation_walks: tokio::sync::Mutex::new(HashMap::new()),
            slack_author_failures: Mutex::new(HashSet::new()),
            slack_draft_user_failures: Mutex::new(HashSet::new()),
            slack_sweep_mark_failures: Mutex::new(HashSet::new()),
            slack_thread_failures: Mutex::new(HashSet::new()),
            slack_gone_conversations: Mutex::new(HashSet::new()),
            slack_thread_full_reads: Mutex::new(HashMap::new()),
            slack_thread_first_walks: Mutex::new(HashMap::new()),
            slack_unclassified_threads: Mutex::new(HashMap::new()),
            slack_thread_walk_stalls: Mutex::new(HashMap::new()),
            slack_thread_edit_watermarks: Mutex::new(HashMap::new()),
            slack_ledger_failures: Mutex::new(HashSet::new()),
            slack_drafts: Mutex::new(HashMap::new()),
            slack_recently_delivered: Mutex::new(HashMap::new()),
            slack_load_failed: std::sync::atomic::AtomicBool::new(load_failed),
            slack_user_id_retries: Mutex::new(BTreeMap::new()),
            slack_verification_started: std::sync::atomic::AtomicBool::new(false),
            #[cfg(any(test, feature = "testing"))]
            slack_delivery_releases: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// The live `[[slack]]` list, for the workspace to swap on a reload.
    pub fn config_handle(&self) -> Arc<parking_lot::RwLock<Vec<SlackConfig>>> {
        Arc::clone(&self.config)
    }

    /// Whether this run configured any `[[slack]]` workspace. An empty set
    /// keeps the connector dormant.
    pub fn is_configured(&self) -> bool {
        !self.clients.is_empty()
    }

    /// A ready API for this workspace, or `None` when it is not configured.
    /// The facade's client: no per-call timeout, because a long history read
    /// or upload is not a pump request.
    pub fn api_client(&self, label: &str) -> Option<Arc<dyn SlackApi>> {
        self.clients.client(label)
    }

    /// The workspace's conversation listing, from one walk shared by both
    /// sweeps and the tool path. The listing is the same for every caller
    /// and changes slowly, so [`CONVERSATION_TTL`] bounds the walks rather
    /// than the callers each paying one. **The miss is single-flight**: the
    /// TTL cannot help a cache that is empty for two callers at once, so
    /// the first walks behind the workspace's lock and the second reads its
    /// answer instead of spending a second call.
    pub async fn list_conversations_cached(
        &self,
        api: &dyn SlackApi,
        workspace: &str,
    ) -> Result<ConversationWalk, Box<WalkFailure>> {
        let walk = {
            let mut walks = self.slack_conversation_walks.lock().await;
            Arc::clone(
                walks
                    .entry(workspace.to_owned())
                    .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
            )
        };
        // **The lock wait and the walk inside it are bounded here, not by
        // the caller's client.** The facade reaches this method with the
        // shared client that carries no timeout, so a stalled
        // `users.conversations` request would otherwise hold this
        // workspace's lock - and both pumps block on it at the head of
        // every pass - for as long as the stall lasts. **The walk gets the
        // page-derived budget of its own (#3209), not the single-request
        // timeout**: a legitimate directory of a few thousand conversations
        // needs more than 30 s for the whole walk, and failing it swept
        // nothing at all. The walk bound is
        // [`CONVERSATION_WALK_TIMEOUT`] plus one request's own timeout for
        // the page in flight plus [`WALK_TIMEOUT_MARGIN`], and the lock wait
        // one second above that, so a
        // waiter cannot outlast the walk it waits behind. The wait bound
        // guards a holder outside this method's contract: on the production
        // path the walk's own budget drops the guard first, and a caller
        // that holds the lock itself reaches the wait arm deterministically
        // (the paused-time test below does).
        let walk_bound = CONVERSATION_WALK_TIMEOUT + REQUEST_TIMEOUT + WALK_TIMEOUT_MARGIN;
        let Ok(_walk) =
            tokio::time::timeout(walk_bound + Duration::from_secs(1), walk.lock()).await
        else {
            tracing::warn!(
                target: "forge_tools::slack",
                event_name = "slack_conversation_walk_lock_timeout",
                workspace,
                timeout_secs = (walk_bound + Duration::from_secs(1)).as_secs(),
                "waiting for the shared directory walk timed out",
            );
            return Err(Box::new(WalkFailure {
                error: SlackError::Transport {
                    method: "users.conversations".to_owned(),
                    detail: "timed out waiting for the shared directory walk".to_owned(),
                },
                conversations: Vec::new(),
                pages: 0,
                resume: None,
                // The wait spent no Slack call: the meter must not charge it.
                attempted: false,
            }));
        };
        // Re-check inside the lock: the caller this one waited behind may
        // have just filled the cache.
        if let Some((at, conversations)) = self.slack_conversations.lock().get(workspace)
            && at.elapsed() < CONVERSATION_TTL
        {
            return Ok(ConversationWalk {
                conversations: conversations.clone(),
                pages: 0,
                resume: None,
                stop: WalkStop::Complete,
            });
        }
        // **A walk that ran out of budget resumes at its page cursor.** The
        // cursor is process-local: the pass is what resumes, and a restart
        // starts a fresh walk rather than trusting a position whose earlier
        // pages it does not hold.
        let start = self.slack_conversation_resumes.lock().get(workspace).cloned();
        let walk = match tokio::time::timeout(
            walk_bound,
            api.walk_conversations(start.as_deref(), CONVERSATION_WALK_TIMEOUT),
        )
        .await
        {
            Ok(Ok(walk)) => walk,
            Ok(Err(failure)) => {
                let WalkFailure { error, conversations: walked, pages, resume, attempted } =
                    *failure;
                // **The pages walked before the error are kept.** They are
                // calls Slack counted and conversations the next attempt
                // would otherwise re-walk; the failed attempt itself is
                // charged on top by the caller. A head-started walk also
                // keeps its progress: its resume cursor names the failed
                // page, so the next pass carries on from there.
                //
                // **A failure that walked no page keeps the previous
                // listing.** Inserting an empty one served it for the TTL,
                // so the next pass neither retried nor used the resume; and
                // the pages a failed walk did complete have their gone
                // verdicts cleared like a successful walk's.
                if pages > 0 {
                    let served = if start.is_some() {
                        let mut held = self
                            .slack_conversations
                            .lock()
                            .get(workspace)
                            .map(|(_, conversations)| conversations.clone())
                            .unwrap_or_default();
                        merge_listing(&mut held, walked);
                        held
                    } else {
                        walked
                    };
                    self.slack_conversations
                        .lock()
                        .insert(workspace.to_owned(), (Instant::now(), served.clone()));
                    self.clear_gone_named(workspace, &served);
                }
                // **A cursor is abandoned only when the error says it is
                // unusable.** A 429, a transport failure or the outer
                // timeout keeps it: dropping it re-walks from the head (up
                // to the page cap) exactly when the tail is starving under
                // throttling.
                // **A cursor is abandoned only when Slack rejects it**; any
                // other error keeps the walk's progress, and the failure's
                // resume names the page after the pages already walked. A
                // cursor-started failure that walked nothing stores the same
                // start back; a head-started one stores nothing. The old
                // rule kept the slice start for a resumed failure, so the
                // next pass re-read every page the failed slice had walked.
                if cursor_rejected(&error) {
                    if let Some(abandoned) =
                        self.slack_conversation_resumes.lock().remove(workspace)
                    {
                        tracing::warn!(
                            target: "forge_tools::slack",
                            event_name = "slack_conversation_resume_abandoned",
                            workspace,
                            cursor = %abandoned,
                            error = %error,
                            "a resumed directory walk was rejected by Slack; its cursor is \
                             abandoned and the next pass walks from the head",
                        );
                    }
                } else if let Some(resume) = resume {
                    self.slack_conversation_resumes.lock().insert(workspace.to_owned(), resume);
                }
                return Err(Box::new(WalkFailure {
                    error,
                    conversations: Vec::new(),
                    pages,
                    resume: None,
                    attempted,
                }));
            }
            Err(_) => {
                tracing::warn!(
                    target: "forge_tools::slack",
                    event_name = "slack_conversation_walk_timeout",
                    workspace,
                    timeout_secs = walk_bound.as_secs(),
                    "the shared users.conversations walk timed out",
                );
                // The resumed slice's cursor is kept: a hung page says
                // nothing about the cursor, and a restart from the head under
                // throttling starves the tail.
                return Err(Box::new(WalkFailure {
                    error: SlackError::Transport {
                        method: "users.conversations".to_owned(),
                        detail: "the directory walk timed out".to_owned(),
                    },
                    conversations: Vec::new(),
                    // A page was in flight, so the timeout spent an attempt
                    // Slack may count.
                    pages: 0,
                    resume: None,
                    attempted: true,
                }));
            }
        };
        // **A resumed slice keeps the pages the earlier slices walked.** Its
        // answer holds only the pages after the cursor, so it is merged into
        // the listing they built. **A walk from the head replaces the
        // listing, partial or not**: the cache may hold the previous
        // generation, whose rows the directory may no longer name, and
        // merging this generation's pages into it served the stale ones
        // alongside and cleared a gone verdict for a conversation that had
        // left. A partial answer keeps the cursor for the next pass, so a
        // directory wider than one walk's budget completes across passes
        // instead of failing or restarting.
        // **The stop is named with the workspace it belongs to.** The walk
        // itself has no label; the caller holds one, so the cap and a stuck
        // cursor are reported here, once per episode.
        match walk.stop {
            WalkStop::Stuck => tracing::warn!(
                target: "forge_tools::slack",
                event_name = "slack_conversations_cursor_stuck",
                workspace,
                pages = walk.pages,
                conversations = walk.conversations.len(),
                "users.conversations repeated a page cursor; the next pass walks from the head",
            ),
            WalkStop::PageCap => tracing::warn!(
                target: "forge_tools::slack",
                event_name = "slack_conversations_page_cap",
                workspace,
                pages = walk.pages,
                conversations = walk.conversations.len(),
                cap = MAX_CONVERSATION_PAGES,
                "the directory is wider than one walk's page cap; it resumes from the cursor \
                 next pass",
            ),
            WalkStop::Complete | WalkStop::Budget => {}
        }
        let walked = walk.conversations;
        let (conversations, resume) = if start.is_some() {
            let mut held = self
                .slack_conversations
                .lock()
                .get(workspace)
                .map(|(_, conversations)| conversations.clone())
                .unwrap_or_default();
            merge_listing(&mut held, walked);
            (held, walk.resume)
        } else {
            (walked, walk.resume)
        };
        match &resume {
            Some(resume) => {
                self.slack_conversation_resumes.lock().insert(workspace.to_owned(), resume.clone());
            }
            None => {
                self.slack_conversation_resumes.lock().remove(workspace);
            }
        }
        self.slack_conversations
            .lock()
            .insert(workspace.to_owned(), (Instant::now(), conversations.clone()));
        // **A fresh walk clears the gone verdicts for what it names,
        // whichever caller asked for the walk.** The tool path refreshes the
        // directory too, so keying the clear on the sweep's own page count
        // let continuous tool traffic keep a live conversation skipped
        // forever behind a zero-page cache hit.
        self.clear_gone_named(workspace, &conversations);
        Ok(ConversationWalk { conversations, pages: walk.pages, resume, stop: walk.stop })
    }

    /// Clear the gone verdicts for the conversations a listing names. The
    /// caller holds the workspace label, which the walk itself does not.
    fn clear_gone_named(&self, workspace: &str, conversations: &[SlackConversation]) {
        let listed: HashSet<&str> = conversations.iter().map(|held| held.id.as_str()).collect();
        self.slack_gone_conversations.lock().retain(|(held_workspace, conversation)| {
            held_workspace != workspace || !listed.contains(conversation.as_str())
        });
    }

    /// The listing a live path may use without walking: the cache whatever
    /// its age, and `None` when it is empty. See
    /// [`SlackHost::list_conversations_live`].
    pub fn list_conversations_live(&self, workspace: &str) -> Option<ConversationWalk> {
        self.slack_conversations.lock().get(workspace).map(|(_, conversations)| ConversationWalk {
            conversations: conversations.clone(),
            pages: 0,
            resume: None,
            stop: WalkStop::Complete,
        })
    }

    /// The class a conversation's bounded lookup learned, if one did.
    pub fn conversation_class(
        &self,
        workspace: &str,
        conversation: &str,
    ) -> Option<SlackConversation> {
        self.slack_conversation_classes
            .lock()
            .get(&(workspace.to_owned(), conversation.to_owned()))
            .cloned()
    }

    /// Remember the class a lookup learned. The map is bounded by the
    /// conversations the events actually named, which is small; nothing
    /// expires it because a conversation's class does not change.
    pub fn remember_conversation_class(&self, workspace: &str, conversation: SlackConversation) {
        self.slack_conversation_classes
            .lock()
            .insert((workspace.to_owned(), conversation.id.clone()), conversation);
    }

    /// Whether this conversation's class lookup failed inside the negative
    /// cache window. A hit is pruned as it lapses, so the map stays bounded
    /// by the conversations whose lookups are currently failing.
    pub fn class_lookup_failed_recently(&self, workspace: &str, conversation: &str) -> bool {
        let key = (workspace.to_owned(), conversation.to_owned());
        let mut failures = self.slack_class_lookup_failures.lock();
        match failures.get(&key) {
            Some(at) if at.elapsed() < CLASS_LOOKUP_FAILURE_TTL => true,
            Some(_) => {
                failures.remove(&key);
                false
            }
            None => false,
        }
    }

    /// Record that this conversation's class lookup failed now, so a
    /// repeated classless event costs no second call until the window
    /// lapses. The write also prunes lapsed entries: nothing else walks the
    /// map.
    pub fn remember_class_lookup_failure(&self, workspace: &str, conversation: &str) {
        let mut failures = self.slack_class_lookup_failures.lock();
        failures.retain(|_, at| at.elapsed() < CLASS_LOOKUP_FAILURE_TTL);
        failures.insert((workspace.to_owned(), conversation.to_owned()), Instant::now());
    }

    /// Register a Slack subscription in the active set. Durable ones also
    /// persist through the store; ephemeral ad-hoc-thread ones stay in
    /// memory only and drop on restart.
    pub fn add_slack_subscription(&self, sub: SlackSubscription, durable: bool) {
        let project = sub.project.clone();
        if durable && let Err(error) = self.store.insert_subscription(&sub) {
            tracing::warn!(
                target: "forge_tools::slack",
                event_name = "slack_subscription_persist_failed",
                workspace = %sub.workspace,
                project = %sub.project,
                team_role = ?sub.team_role,
                %error,
                "persisting a Slack subscription failed",
            );
        }
        {
            let mut subs = self.slack_subs.lock();
            subs.push(sub);
            self.bump_slack_subs_generation();
        }
        self.emit.subscriptions_changed(&project);
    }

    /// The dedupe key for one message handed to one destination. The owner
    /// is part of it: an orchestrator and a thread in one project are two
    /// destinations, and one key would starve the second as "already
    /// delivered". The edit ts is part of it too: a correction is a new
    /// delivery, while a sweep re-run is not. **The kind is part of it
    /// because a notice about a message carries that message's `ts`**:
    /// without it a reaction or a delete on a message already delivered
    /// would read as the message itself and be dropped as seen.
    pub(crate) fn slack_delivery_key(
        project: &str,
        team_role: Option<&str>,
        message: &SlackMessage,
    ) -> SlackDeliveryKey {
        let kind = match (&message.reaction, message.deleted) {
            (Some(reaction), _) => format!("reaction:{}:{}", reaction.name, reaction.added),
            (None, true) => "deleted".to_owned(),
            (None, false) => "message".to_owned(),
        };
        (
            project.to_owned(),
            team_role.map(str::to_owned),
            message.conversation.clone(),
            message.ts.clone(),
            message.edited.clone(),
            kind,
        )
    }

    /// **Claim the messages this batch has not already handed over, in one
    /// lock.** The check and the record are one operation: two pumps (the
    /// mention sweep and a conversation walk) can hold the same message at
    /// once, and a check-then-commit pair lets both pass and both dispatch.
    /// A failed hand-off returns its claim through
    /// [`Self::slack_delivery_release`], so the next sweep re-delivers
    /// instead of losing the messages behind a cursor that moved on. The
    /// batch is taken by value and the unclaimed remainder dropped: the
    /// claim is the only record of what this call now owns. The second
    /// value is the `ts` of the messages another hand-off holds in flight
    /// right now: their outcome is unknown, so a caller must not advance a
    /// shared cursor or a per-destination high-water past them.
    pub fn slack_delivery_claim(
        &self,
        project: &str,
        team_role: Option<&str>,
        messages: Vec<SlackMessage>,
    ) -> (Vec<SlackMessage>, Vec<String>) {
        let mut seen = self.slack_recently_delivered.lock();
        let mut claimed = Vec::new();
        let mut held = Vec::new();
        for message in messages {
            let key = Self::slack_delivery_key(project, team_role, &message);
            match seen.entry(key) {
                std::collections::hash_map::Entry::Vacant(entry) => {
                    entry.insert(DeliveryMark::InFlight(Instant::now()));
                    claimed.push(message);
                }
                std::collections::hash_map::Entry::Occupied(mut entry) => {
                    // **Another hand-off holds this message right now.** Its
                    // outcome is unknown, which is not "already delivered".
                    //
                    // **The ask refreshes the hold.** A replacement window
                    // can outlive `DELIVERY_REMEMBER`, and a sweep still
                    // asking about a message it holds is the proof the hold
                    // is live: the mark moves to now so the prune below
                    // keeps it, and no sweep re-claims what a successor is
                    // still going to run (#3225, M1).
                    if matches!(entry.get(), DeliveryMark::InFlight(..)) {
                        entry.insert(DeliveryMark::InFlight(Instant::now()));
                        held.push(message.ts);
                    }
                }
            }
        }
        // **Prune after the asks, never before them.** A mark this pass
        // refreshed is a live hold; pruning first would have re-claimed the
        // very message the window is waiting to run. An entry nobody asked
        // about for the whole remember window is still let go, so a delivery
        // that leaked without a settle path bounds itself.
        seen.retain(|_, mark| mark.at().elapsed() < DELIVERY_REMEMBER);
        (claimed, held)
    }

    /// Age every delivery mark by `age`, so a test can cross
    /// `DELIVERY_REMEMBER` without sleeping.
    #[cfg(test)]
    pub(crate) fn age_delivery_marks_for_test(&self, age: Duration) {
        let mut seen = self.slack_recently_delivered.lock();
        for mark in seen.values_mut() {
            let at = Instant::now().checked_sub(age).unwrap_or_else(Instant::now);
            *mark = match mark {
                DeliveryMark::InFlight(..) => DeliveryMark::InFlight(at),
                DeliveryMark::Delivered(..) => DeliveryMark::Delivered(at),
            };
        }
    }

    /// Record that a claimed batch was handed over: its marks become
    /// delivered, so a later sweep's re-run is a repeat rather than a fresh
    /// delivery. What commits is the prompt's own start: a parked or routed
    /// delivery commits when its words run, never at hand-off time (#3284).
    pub fn slack_delivery_commit(
        &self,
        project: &str,
        team_role: Option<&str>,
        messages: &[SlackMessage],
    ) {
        let mut seen = self.slack_recently_delivered.lock();
        for message in messages {
            seen.insert(
                Self::slack_delivery_key(project, team_role, message),
                DeliveryMark::Delivered(Instant::now()),
            );
        }
    }

    /// Give back a claim whose hand-off failed, so a later sweep retries it.
    ///
    /// **The release is by presence.** A delivery claim is never committed
    /// before its prompt starts - parked and routed blocks alike wait for
    /// it - so no token names "this claim's" hold: a sweep's re-ask of an
    /// in-flight mark refreshes it, and the prompt not having run is what
    /// makes removing whatever mark the message carries right.
    pub fn slack_delivery_release(
        &self,
        project: &str,
        team_role: Option<&str>,
        messages: &[SlackMessage],
    ) {
        #[cfg(any(test, feature = "testing"))]
        self.slack_delivery_releases.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut seen = self.slack_recently_delivered.lock();
        for message in messages {
            seen.remove(&Self::slack_delivery_key(project, team_role, message));
        }
    }

    /// The number of release calls this subsystem has made, for a host test
    /// that asserts a batch is handed back exactly once.
    #[cfg(any(test, feature = "testing"))]
    pub fn delivery_releases_for_test(&self) -> u64 {
        self.slack_delivery_releases.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Hold a composed draft and hand back its id plus the receiver the
    /// caller awaits. The draft is addressed to `caller`, so its prompt
    /// surfaces in the session that will read the reply rather than in
    /// whichever session happens to be focused.
    pub fn register_slack_draft(
        &self,
        caller: &SessionSlot,
        draft: SlackDraft,
    ) -> (Uuid, oneshot::Receiver<SlackDraftAnswer>) {
        let (sender, receiver) = oneshot::channel();
        let id = draft.id;
        self.slack_drafts
            .lock()
            .insert(id, ParkedSlackDraft { owner: caller.clone(), draft: draft.clone(), sender });
        // Delivered to whoever is attached; the emit's report on whether an
        // answering subscriber took it no longer decides the draft. It stays
        // parked until the person answers or the session goes, and a client
        // that attaches later reads it from `pending_asks`.
        let _ = self.emit.emit(SlackUpdate::PostPending { key: caller.clone(), draft });
        // **A second draft is a second ask.** The number is the ask's identity
        // on the wire, so a draft that never moves it is never announced.
        self.sink.note(caller, PendingInteractionKind::SlackDraft);
        (id, receiver)
    }

    /// End every draft `seat` still holds as abandoned.
    ///
    /// **A held draft outlives the session that raised it.** The blocked tool
    /// handler is a detached control task, so its future is not dropped when
    /// the session goes and the facade's own drop never fires; this sweep
    /// answers it, tells every view the card is over, and keeps a later
    /// occupant of the slot from inheriting a draft it never raised.
    pub fn abandon_drafts_for(&self, seat: &SessionSlot) {
        let ids: Vec<Uuid> = self
            .slack_drafts
            .lock()
            .iter()
            .filter(|(_, held)| &held.owner == seat)
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            self.resolve_slack_draft(id, seat, DraftResolution::Abandoned);
        }
    }

    /// Whether a draft with this id is still registered to `caller`, without
    /// removing it - the read the dispatch guard makes before an answer.
    pub fn slack_draft_waiting(&self, id: Uuid, caller: &SessionSlot) -> bool {
        self.slack_drafts.lock().get(&id).is_some_and(|held| &held.owner == caller)
    }

    /// Every draft currently held, as the session that asked and the draft.
    /// A snapshot: a caller that answers one races this read, which is what
    /// the answering call's own return reports. Test-only: the record read a
    /// view takes is [`AskSource::asks`].
    #[cfg(any(test, feature = "testing"))]
    pub fn held_drafts(&self) -> Vec<(SessionSlot, SlackDraft)> {
        self.slack_drafts
            .lock()
            .values()
            .map(|held| (held.owner.clone(), held.draft.clone()))
            .collect()
    }

    /// Hold a draft without announcing it or waiting on one, for a host's
    /// fixture: the ask is drawn and counted, and answering it is the
    /// test's own business.
    #[cfg(any(test, feature = "testing"))]
    pub fn seed_draft(&self, seat: &SessionSlot, draft: SlackDraft) {
        let (sender, _receiver) = oneshot::channel();
        self.slack_drafts
            .lock()
            .insert(draft.id, ParkedSlackDraft { owner: seat.clone(), draft, sender });
    }

    /// Remove every Slack subscription the thread `label` owns in
    /// `project`, from the active set and the store. Thread teardown calls
    /// this so a despawned thread cannot strand records - and so a delivery
    /// for it does not fall through to the orchestrator.
    pub fn remove_slack_subscriptions_for_worker(&self, project: &str, label: &str) {
        let removed: Vec<SlackSubscription> = {
            let mut subs = self.slack_subs.lock();
            let mut removed = Vec::new();
            subs.retain(|sub| {
                let owned = sub.project == project && sub.team_role.as_deref() == Some(label);
                if owned {
                    removed.push(sub.clone());
                }
                !owned
            });
            if !removed.is_empty() {
                self.bump_slack_subs_generation();
            }
            removed
        };

        // The participant half comes first and runs even when the thread
        // held no subscription: a participant row outlives subscriptions,
        // and a delivery addressed to a dead label falls through to the
        // orchestrator, which is the one thing teardown must never cause. Every
        // workspace is scanned because a participant-only thread has no
        // subscription naming where it joined.
        let gone =
            SlackThreadOwner { project: project.to_owned(), team_role: Some(label.to_owned()) };
        for workspace in self.clients.labels() {
            self.strip_thread_participant(&workspace, &gone);
        }
        if removed.is_empty() {
            return;
        }
        let mut workspaces: HashSet<String> = HashSet::new();
        for sub in &removed {
            if let Err(error) = self.store.remove_subscription(sub.id) {
                tracing::warn!(
                    target: "forge_tools::slack",
                    %error,
                    "removing a persisted Slack subscription failed",
                );
            }
            // The dead thread's anchors go with its subscriptions; the
            // participant strip above already removed its participation.
            // Removals are settled before the error is logged: a failed
            // pass still deleted every row it reached.
            let rewrite = self.store.rewrite_thread_anchors(&sub.workspace, sub.id, None, None);
            self.settle_removed_thread_rows(&sub.workspace, rewrite.removed);
            if let Some(error) = rewrite.error {
                tracing::warn!(
                    target: "forge_tools::slack",
                    event_name = "slack_thread_anchor_prune_failed",
                    workspace = %sub.workspace,
                    subscription = %sub.id,
                    %error,
                    "dropping a dead thread's Slack thread anchors failed; a thread it anchored \
                     may still deliver",
                );
            }
            let _ = workspaces.insert(sub.workspace.clone());
        }
        // The thread's subscriptions are all gone by now, so the
        // alive-set prune drops exactly its ownership, and the cursor
        // clear drops the cursors nothing covers any more.
        for sub in &removed {
            self.prune_slack_threads(&sub.workspace);
            self.clear_slack_cursors_after_removal(sub);
        }
        self.emit.subscriptions_changed(project);
    }

    /// Answer a held draft, returning whether one was waiting for THIS
    /// caller. That return is also how a caller asks whether a draft is
    /// still outstanding: it is true exactly once, for the entry that was
    /// there. A draft held for another session is refused rather than
    /// answered, and a caller that has gone away is not an error.
    ///
    /// The removal is the one point every removal a view could have parked
    /// on funnels through - an answer, or a dead waiter - so the stand-down
    /// is emitted here.
    pub fn resolve_slack_draft(
        &self,
        id: Uuid,
        caller: &SessionSlot,
        resolution: DraftResolution,
    ) -> bool {
        let mut drafts = self.slack_drafts.lock();
        if !drafts.get(&id).is_some_and(|held| &held.owner == caller) {
            return false;
        }
        let Some(held) = drafts.remove(&id) else { return false };
        drop(drafts);
        let ending = match &resolution {
            DraftResolution::Answered(SlackDraftAnswer::Approve) => {
                SlackDraftEnding::Answered { approved: true }
            }
            DraftResolution::Answered(SlackDraftAnswer::Decline) => {
                SlackDraftEnding::Answered { approved: false }
            }
            DraftResolution::Answered(SlackDraftAnswer::SendBack { .. }) => {
                SlackDraftEnding::SentBack
            }
            DraftResolution::Abandoned => SlackDraftEnding::Abandoned,
        };
        // A dead waiter is the abandoned path, and it has nothing to receive.
        if let DraftResolution::Answered(answer) = resolution {
            let _ = held.sender.send(answer);
        }
        let owner = held.owner;
        let _ = self.emit.emit(SlackUpdate::DraftResolved { key: owner.clone(), id, ending });
        // The settlement reaches the host's own seam too, so a source cannot
        // hold an ask the host still counts as live.
        self.sink.resolve(&owner, id);
        true
    }

    /// Record the last `ts` delivered for a conversation in a workspace,
    /// through the store so it survives a restart.
    pub fn set_slack_watermark(&self, workspace: &str, conversation: &str, ts: &str) {
        if let Err(error) = self.store.set_watermark(workspace, conversation, ts) {
            tracing::warn!(
                target: "forge_tools::slack",
                %error,
                "writing a Slack watermark failed",
            );
        }
    }

    /// Drop a conversation's cursor. The sweep calls this for a conversation
    /// no subscription covers any more, so the next subscriber seeds fresh
    /// and no tick pages a gap from a cursor nobody owns.
    pub fn clear_slack_watermark(&self, workspace: &str, conversation: &str) {
        if let Err(error) = self.store.remove_watermark(workspace, conversation) {
            tracing::warn!(
                target: "forge_tools::slack",
                event_name = "slack_watermark_clear_failed",
                workspace,
                conversation,
                %error,
                "clearing a Slack conversation cursor failed",
            );
        }
        // **The history page cursor goes with the watermark.** A cursor
        // left behind resumes a re-subscribed conversation at a page of the
        // previous subscription's backlog, skipping everything before it.
        self.clear_history_resume(workspace, conversation);
    }

    /// Drop a conversation's history page cursor. Called wherever the
    /// conversation's sweep cursor is cleared, and when a baseline seeds a
    /// fresh one: either way a stored page belongs to a walk that no longer
    /// applies.
    pub fn clear_history_resume(&self, workspace: &str, conversation: &str) {
        if !self.store.available() {
            return;
        }
        if let Err(error) = self.store.set_history_resume(workspace, conversation, None) {
            tracing::warn!(
                target: "forge_tools::slack",
                event_name = "slack_history_resume_clear_failed",
                workspace,
                conversation,
                %error,
                "clearing a Slack history page cursor failed",
            );
        }
    }

    /// Record a message forge posted, so the sweep refuses it by identity
    /// rather than by author. forge posts as the user, so this is the only
    /// thing that tells its own words from the ones the user typed. The owner is
    /// the session that posted it, so the thread's other participants still
    /// receive words it wrote.
    pub fn record_slack_own_post(
        &self,
        workspace: &str,
        conversation: &str,
        ts: &str,
        owner: Option<&SlackThreadOwner>,
    ) {
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|now| now.as_secs())
            .unwrap_or_default();
        if let Err(error) = self.store.record_own_post(workspace, conversation, ts, now, owner) {
            tracing::warn!(
                target: "forge_tools::slack",
                workspace,
                conversation = %conversation,
                %error,
                "writing a Slack own-post ledger row failed",
            );
        }
    }

    /// Whether forge posted this message itself, as `owner`. A ledger that
    /// cannot be read answers `false`: a self-post delivered once costs what
    /// a lost ledger costs, while refusing would drop what the user wrote.
    /// The failure is worth a line once, not once per message, because a
    /// persistent fault would otherwise echo every post back to the agent.
    pub fn slack_own_post_by(
        &self,
        workspace: &str,
        conversation: &str,
        ts: &str,
        owner: Option<&SlackThreadOwner>,
    ) -> bool {
        match self.store.own_post_by(workspace, conversation, ts, owner) {
            Ok(own) => {
                // A read that works again ends the failure, so a later
                // fault is a new line rather than silence.
                self.slack_ledger_failures
                    .lock()
                    .remove(&(workspace.to_owned(), conversation.to_owned()));
                own
            }
            Err(error) => {
                let first = self
                    .slack_ledger_failures
                    .lock()
                    .insert((workspace.to_owned(), conversation.to_owned()));
                if first {
                    tracing::warn!(
                        target: "forge_tools::slack",
                        event_name = "slack_own_post_ledger_unreadable",
                        workspace,
                        conversation = %conversation,
                        %error,
                        "reading the Slack own-post ledger failed; own posts are treated as not ours until it reads",
                    );
                } else {
                    tracing::debug!(
                        target: "forge_tools::slack",
                        workspace,
                        conversation = %conversation,
                        %error,
                        "reading the Slack own-post ledger failed again",
                    );
                }
                false
            }
        }
    }

    /// Whether forge posted this message at all, whoever posted it. The
    /// mention sweep uses this where delivering is not the question: a
    /// mention in forge's own words must not pull a seat into the
    /// conversation, which is what finding it in search would otherwise do.
    pub fn slack_own_post_any(&self, workspace: &str, conversation: &str, ts: &str) -> bool {
        match self.store.own_post_any(workspace, conversation, ts) {
            Ok(own) => {
                self.slack_ledger_failures
                    .lock()
                    .remove(&(workspace.to_owned(), conversation.to_owned()));
                own
            }
            Err(error) => {
                let first = self
                    .slack_ledger_failures
                    .lock()
                    .insert((workspace.to_owned(), conversation.to_owned()));
                if first {
                    tracing::warn!(
                        target: "forge_tools::slack",
                        event_name = "slack_own_post_ledger_unreadable",
                        workspace,
                        conversation = %conversation,
                        %error,
                        "reading the Slack own-post ledger failed; own posts are treated as not ours until it reads",
                    );
                }
                false
            }
        }
    }

    /// Mark one call's post in flight until the guard drops, so a sweep
    /// that runs mid-post skips the conversation instead of delivering a
    /// message whose ts is not ledgered yet. A guard covers ONE call and
    /// its ledger write: an operation of several calls takes one per call,
    /// or a slow but healthy Slack would retire the mark mid-operation.
    pub fn begin_slack_post(
        self: &Arc<Self>,
        workspace: &str,
        conversation: &str,
    ) -> SlackPostInFlight {
        let key = (workspace.to_owned(), conversation.to_owned());
        let id = NEXT_POST_STAMP.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.slack_inflight.lock().entry(key.clone()).or_default().push(SlackPostStamp {
            id,
            since: Instant::now(),
            warned: false,
        });
        SlackPostInFlight { slack: Arc::clone(self), key, id }
    }

    /// How long the oldest live post call in `conversation` has been in
    /// flight, or `None`. A stamp past the request timeout is expired
    /// rather than obeyed, so a stalled call cannot silence the
    /// conversation. A stamp crossing half the budget says so once, on the
    /// transition; both are forge's own problems, so both are warnings.
    pub fn slack_post_in_flight(&self, workspace: &str, conversation: &str) -> Option<Duration> {
        let mut inflight = self.slack_inflight.lock();
        let mut empty: Vec<(String, String)> = Vec::new();
        let mut stalled: Vec<(String, String, Duration)> = Vec::new();
        let mut oldest: Option<Duration> = None;
        for ((marked_workspace, marked_address), stamps) in inflight.iter_mut() {
            stamps.retain(|stamp| stamp.since.elapsed() <= REQUEST_TIMEOUT);
            if stamps.is_empty() {
                empty.push((marked_workspace.clone(), marked_address.clone()));
                continue;
            }
            if marked_workspace != workspace || marked_address != conversation {
                continue;
            }
            for stamp in stamps.iter_mut() {
                let age = stamp.since.elapsed();
                if age > REQUEST_TIMEOUT / 2 && !stamp.warned {
                    stamp.warned = true;
                    stalled.push((marked_workspace.clone(), marked_address.clone(), age));
                }
                if oldest.is_none_or(|current| age > current) {
                    oldest = Some(age);
                }
            }
        }
        for key in empty {
            inflight.remove(&key);
            tracing::warn!(
                target: "forge_tools::slack",
                event_name = "slack_post_mark_expired",
                workspace = %key.0,
                conversation = %key.1,
                "a post's in-flight mark outlived its request timeout; the conversation is swept again",
            );
        }
        drop(inflight);
        for (workspace, conversation, age) in stalled {
            tracing::warn!(
                target: "forge_tools::slack",
                event_name = "slack_post_in_flight_stalled",
                workspace = %workspace,
                conversation = %conversation,
                age_ms = age.as_millis(),
                "a post has been in flight for most of its request budget; the conversation is being skipped",
            );
        }
        oldest
    }

    /// Fill in the display name on this workspace's conversation
    /// subscriptions that have none. A durable record is written through
    /// the store; an ephemeral one is named in memory only. Only unnamed
    /// records are touched: a conversation renamed since it was
    /// subscribed keeps the stored name.
    pub fn name_slack_conversation(&self, workspace: &str, conversation: &str, name: &str) {
        let updated: Vec<SlackSubscription> = {
            let mut subs = self.slack_subs.lock();
            let mut updated = Vec::new();
            for sub in subs.iter_mut() {
                if sub.workspace != workspace {
                    continue;
                }
                if let SlackSubscriptionTarget::Conversation { id, name: stored @ None, .. } =
                    &mut sub.target
                    && id.as_str() == conversation
                {
                    *stored = Some(name.to_owned());
                    updated.push(sub.clone());
                }
            }
            if !updated.is_empty() {
                self.bump_slack_subs_generation();
            }
            updated
        };
        if updated.is_empty() {
            return;
        }
        // The name is what the section draws, and a watched conversation
        // starts unnamed and heals on its first message - so the heal is the
        // common way a set moves. Announced before the store work, which a
        // run with no store skips: the set a client draws is the one in
        // memory, and a project's records may heal in the same sweep.
        for project in projects_of(&updated) {
            self.emit.subscriptions_changed(&project);
        }
        if !self.store.available() {
            return;
        }
        // One guarded update per record, keyed by id: the row is re-read
        // inside the host's lock and written only if it is still there. An
        // ephemeral ad-hoc-thread subscription has no durable row, so it is
        // never promoted; and a row an unsubscribe took between the memory
        // update above and this write is not re-inserted, which for a
        // thread-owned row would resurrect it at the next boot and let its
        // delivery fall through to the orchestrator.
        for sub in &updated {
            let mut update = |stored: &mut SlackSubscription| {
                if let SlackSubscriptionTarget::Conversation { id, name: stored_name, .. } =
                    &mut stored.target
                    && id.as_str() == conversation
                    && stored_name.is_none()
                {
                    *stored_name = Some(name.to_owned());
                }
            };
            if let Err(error) = self.store.update_subscription(sub.id, &mut update) {
                tracing::warn!(
                    target: "forge_tools::slack",
                    event_name = "slack_conversation_name_write_failed",
                    workspace,
                    conversation,
                    %error,
                    "writing a Slack conversation name failed",
                );
            }
        }
    }

    /// Whether the conversation (or the `__mentions__` stream) has a sweep
    /// cursor yet. The cursor belongs to the conversation and is shared by
    /// every owner watching it, so a second subscriber seeds only when
    /// this is false.
    pub fn slack_has_cursor(&self, workspace: &str, conversation: &str) -> bool {
        matches!(self.store.watermark(workspace, conversation), Ok(Some(_)))
    }

    /// Track a thread because a delivered message anchors it, owned by the
    /// matching subscription. A new row's cursor starts at `since` - the
    /// delivered message's own ts, not the parent's: the parent of a
    /// mention can be weeks old, and a cursor seeded from it would
    /// idle-drop the thread before its first reply walk. A row that
    /// exists keeps its cursor and gains the owner if it was not there.
    pub fn follow_slack_thread(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
        anchor: &ThreadOwnerAnchor,
        since: &str,
    ) {
        // **The class check judges a snapshot of the set, not a held
        // guard.** The guard is not held across the store's commit - a fsync
        // that under disk pressure stalls every subscription read with no
        // timeout (#3289) - so a narrowing or an unsubscribe can land
        // between the check and the write. The set's generation, bumped
        // under the guard on every mutation, is re-checked inside the
        // store's own guarded update: a mutation that completed before the
        // check makes the write a no-op and the follow re-derives from the
        // new set. **It is not a lock**: a mutation whose own critical
        // section is still open when the check runs can land after it, so a
        // stale AllWatch anchor is refused against every completed change
        // but not against a racing one - the residues the generation field
        // names (#3293 among them). **The one-way rule is the contract**:
        // the follow refuses an AllWatch anchor whose live subscription no
        // longer records thread high-water; Mention, Probe and Seed anchors
        // write as computed; and a narrowing drops AllWatch anchors rather
        // than converting them. A legacy anchor is the test-only
        // subscription-less follow, governed by the alive-owner rule.
        if !self.store.available() {
            return;
        }
        let idle_days = self.slack_thread_idle_days(workspace);
        let mut attempts = 0;
        // The generation of the row this follow created, when it did: the
        // in-memory clocks settle under it after the write lands.
        let mut created: Option<u64>;
        loop {
            // Each attempt judges the row from its own snapshot; a retry
            // carries nothing forward from the stale one.
            created = None;
            let (subs, subs_generation) = self.subscription_snapshot(workspace);
            if let AnchorOrigin::Subscription(subscription) = anchor.origin() {
                let current =
                    subs.iter().find(|live| live.id == subscription).is_some_and(|live| {
                        live.workspace == workspace
                            && (anchor.class() != ThreadAnchorClass::AllWatch
                                || super::records_thread_high_water(live))
                    });
                if !current {
                    log_stale_anchor_follow(
                        workspace,
                        conversation,
                        parent_ts,
                        subscription,
                        anchor.class(),
                    );
                    return;
                }
            }
            // The class check and the write are no longer one critical
            // section: the guard is released before the store's commit, which
            // under disk pressure stalls every subscription read with no
            // timeout (#3289). This seam sits between the check and the
            // write, so a test can land a change in the window and prove the
            // generation re-check refuses the stale write. A no-op unless a
            // test installs a hook.
            Self::run_follow_check_hook(self);
            let mut stale = false;
            // One read-modify-write under the host's guard: a concurrent
            // prune that read the row first must not write back over the
            // anchor this adds.
            let mut update = |record: &mut Option<SlackThreadRecord>| {
                // **A set that moved since the snapshot is not this write's
                // to judge.** Re-derive instead of writing a decision the
                // live subscriptions no longer stand behind.
                if self.subscriptions_changed_since(subs_generation) {
                    stale = true;
                    return;
                }
                if let Some(record) = record {
                    record.add_anchor(anchor.clone());
                    return;
                }
                // A thread whose newest reply is already older than the idle
                // window would be dropped the moment the sweep listed it, and
                // the sweep anchors every parent it can see on every tick -
                // so writing the row would rewrite it forever for nothing.
                if thread_idle_days(since) >= idle_days {
                    return;
                }
                let row_generation = next_thread_generation();
                created = Some(row_generation);
                *record = Some(SlackThreadRecord {
                    cursor: since.to_owned(),
                    generation: row_generation,
                    dm_class: None,
                    edit_watermark: Some(since.to_owned()),
                    anchors: vec![anchor.clone()],
                    owners: vec![anchor.owner().clone()],
                    participants: Vec::new(),
                    participating: false,
                });
            };
            match self.store.update_thread(workspace, conversation, parent_ts, &mut update) {
                Err(error) => {
                    tracing::warn!(
                        target: "forge_tools::slack",
                        event_name = "slack_follow_thread_write_failed",
                        workspace,
                        conversation,
                        parent = %parent_ts,
                        project = %anchor.owner().project,
                        team_role = ?anchor.owner().team_role,
                        %error,
                        "reading or writing a Slack thread failed; the thread stays unfollowed",
                    );
                    return;
                }
                Ok(_) if stale => {
                    attempts += 1;
                    if attempts >= SUBSCRIPTION_RETRY_ATTEMPTS {
                        tracing::debug!(
                            target: "forge_tools::slack",
                            event_name = "slack_follow_write_contended",
                            workspace,
                            conversation,
                            parent = %parent_ts,
                            "the subscription set kept changing under a follow; the thread stays \
                             unfollowed until the next pass",
                        );
                        return;
                    }
                    continue;
                }
                Ok(_) => {}
            }
            break;
        }
        if let Some(created_generation) = created {
            let key = (workspace.to_owned(), conversation.to_owned(), parent_ts.to_owned());
            // The in-memory clocks carry the row they belong to: a stale
            // walk's entries under this key are another thread's.
            {
                // The edits this row must judge start at its seed: anything
                // older was the previous row's, and the first walk is ts-only
                // anyway.
                self.cache_slack_thread_edit_watermark(&key, created_generation, since);
                // **A later generation's mark is the re-created row's**: two
                // follows racing under one key must not leave the newer row
                // judged a full walk.
                let mut first_walks = self.slack_thread_first_walks.lock();
                if first_walks.get(&key).is_none_or(|held| *held < created_generation) {
                    first_walks.insert(key.clone(), created_generation);
                }
            }
            // **A re-created row carries no previous backoff or hold.** A
            // stale walk's whole-read stamp left here would suppress this
            // row's first whole read, and a stale first-sight would read as
            // an expired class hold.
            self.slack_thread_full_reads.lock().remove(&key);
            self.slack_unclassified_threads.lock().remove(&key);
        }
    }

    /// Join a session to a thread it posted into: add it to the row's
    /// participants and mark the user in the thread. A row created here is
    /// seeded at the seat's own post; an existing row's cursor is left
    /// alone, because it is the whole thread's delivery position and moving
    /// it would skip replies for every destination.
    ///
    /// A participant is not an owner: it outlives the subscription that
    /// anchored the thread, so the seat keeps receiving the thread's replies
    /// after the channel is quieted. The join also starts the workspace's
    /// pump, since a thread row is what keeps a subscription-less workspace
    /// worth sweeping.
    pub fn join_slack_thread(
        self: &Arc<Self>,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
        owner: &SlackThreadOwner,
        posted_ts: &str,
    ) {
        if !self.store.available() {
            return;
        }
        let mut created = false;
        let mut update = |record: &mut Option<SlackThreadRecord>| {
            let Some(record) = record.as_mut() else {
                created = true;
                // A row created here is seeded at the seat's own post: no
                // first-walk mark, because the walk's ts filter starts there
                // rather than at the thread's beginning.
                *record = Some(SlackThreadRecord {
                    cursor: posted_ts.to_owned(),
                    generation: next_thread_generation(),
                    dm_class: None,
                    edit_watermark: None,
                    anchors: Vec::new(),
                    owners: Vec::new(),
                    participants: vec![owner.clone()],
                    // forge posts as the user, so posting here IS the user
                    // being in the thread. The flag is read off that fact, and
                    // it is what lets a walk read past the cursor instead of
                    // reading the thread whole.
                    participating: true,
                });
                return;
            };
            if !record.participants.contains(owner) {
                record.participants.push(owner.clone());
            }
            // **The cursor never moves here.** It is the whole thread's
            // delivery position, shared by every destination: moving it to
            // this post would skip every reply between the old cursor and
            // the post for every seat, and would make the post itself never
            // news, so the thread's other participants would miss it.
            record.participating = true;
        };
        if let Err(error) =
            self.store.update_thread(workspace, conversation, parent_ts, &mut update)
        {
            tracing::warn!(
                target: "forge_tools::slack",
                event_name = "slack_thread_join_failed",
                workspace,
                conversation,
                parent = %parent_ts,
                project = %owner.project,
                team_role = ?owner.team_role,
                %error,
                "joining a Slack thread failed; the seat stays unjoined until it posts again",
            );
            return;
        }
        if created {
            // A re-created row starts its class hold fresh: a stale
            // first-sight left here would read as an expired hold and let
            // its first partial read persist a page cursor ahead of replies
            // a DM subscriber is still owed.
            let key = (workspace.to_owned(), conversation.to_owned(), parent_ts.to_owned());
            self.slack_unclassified_threads.lock().remove(&key);
        }
        // A participant row is what keeps this workspace worth sweeping with
        // no subscription in it. The pump gates on thread rows too, and a
        // join is the one way a row appears without a sweep already running.
        self.start_slack_subsystem();
    }

    /// Forget everything a removed thread row leaves behind: its clocks, a
    /// resume mark naming its conversation, and a participating row's loss
    /// line. This is **the drop contract**: the rewrite deleted the row
    /// from the store, and these are the traces outside it, so a row
    /// deleted without this pass leaves state behind for ever.
    fn settle_removed_thread_rows(&self, workspace: &str, removed: Vec<ThreadRowDrop>) {
        for dropped in removed {
            self.forget_thread_clocks(
                workspace,
                &dropped.conversation,
                &dropped.parent_ts,
                dropped.generation,
            );
            self.clear_thread_resume_naming(workspace, &dropped.conversation);
            if dropped.participating {
                report_participating_thread_drop(
                    workspace,
                    &dropped.conversation,
                    &dropped.parent_ts,
                    &dropped.cursor,
                );
            }
        }
    }

    /// Drop a removed thread's in-memory clocks, so a thread re-followed
    /// under the same parent starts clean. `generation` is the generation
    /// of the row being removed. **The first-walk mark is compared**: a
    /// follow that re-created the row between the delete and here has set
    /// its own mark, and wiping it would judge the new row's first walk a
    /// full one and re-offer its corrections.
    pub fn forget_thread_clocks(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
        generation: u64,
    ) {
        let key = (workspace.to_owned(), conversation.to_owned(), parent_ts.to_owned());
        self.slack_thread_full_reads.lock().remove(&key);
        {
            let mut first_walks = self.slack_thread_first_walks.lock();
            if first_walks.get(&key).copied() == Some(generation) {
                first_walks.remove(&key);
            }
        }
        self.slack_thread_edit_watermarks.lock().remove(&key);
        // The unclassified first-sight too: a row pruned and re-followed
        // under the same key must start its hold fresh, or the stale
        // instant reads as expired and the fresh row's first partial read
        // persists a page cursor ahead of replies nobody has delivered.
        self.slack_unclassified_threads.lock().remove(&key);
    }

    /// **A new watch is a reason to try a conversation again.** Its gone
    /// verdict came from an earlier read; a conversation the directory never
    /// names (a channel the user is not in) would otherwise stay skipped for
    /// the new subscription's whole life. Both watch paths call this, so the
    /// clear cannot drift out of one of them.
    fn clear_gone_verdict_on_watch(&self, workspace: &str, conversation: &str) {
        self.slack_gone_conversations
            .lock()
            .remove(&(workspace.to_owned(), conversation.to_owned()));
    }

    /// Clear a scope's persisted thread resume mark when it names a thread
    /// the walk can no longer reach: its row was pruned, its last
    /// subscription went, or its conversation moved to the other scope (a
    /// DM gaining a conversation watch leaves the DM class). A mark left
    /// pointing at a vanished thread is how the exact-match resume wedged
    /// the walk; this keeps the mark from being a stale pointer at all, on
    /// top of the at-or-after compare that already steps over one.
    fn clear_thread_resume_naming(&self, workspace: &str, conversation: &str) {
        for scope in ["conversations", "dms"] {
            // **The compare and the clear are one transaction.** Reading the
            // mark and then clearing it let a pass write a mark for another
            // conversation between the two calls, and the clear erased it.
            if let Err(error) =
                self.store.clear_thread_resume_if_names(workspace, scope, conversation)
            {
                tracing::warn!(
                    target: "forge_tools::slack",
                    event_name = "slack_thread_resume_cleanup_failed",
                    workspace,
                    scope,
                    conversation,
                    %error,
                    "clearing a Slack thread resume mark failed",
                );
            }
        }
    }

    /// Count a pass whose thread walk never reached its resume mark.
    pub fn note_thread_walk_stalled(&self, workspace: &str, scope: &str) -> usize {
        let mut stalls = self.slack_thread_walk_stalls.lock();
        let streak = stalls.entry((workspace.to_owned(), scope.to_owned())).or_insert(0);
        *streak += 1;
        *streak
    }

    /// Reset the streak after a pass whose walk reached the set from its
    /// mark.
    pub fn reset_thread_walk_stalled(&self, workspace: &str, scope: &str) {
        self.slack_thread_walk_stalls.lock().remove(&(workspace.to_owned(), scope.to_owned()));
    }

    /// The mention hits this workspace already handed over, durable.
    pub fn slack_mention_delivered(&self, workspace: &str) -> HashSet<(String, String)> {
        match self.store.mention_delivered(workspace) {
            Ok(entries) => entries.into_iter().collect(),
            Err(error) => {
                // The mention sweep runs every fifteen seconds, so a store
                // that cannot answer would otherwise report itself about 240
                // times an hour: one line per process, repeats at debug,
                // like every other mark read.
                if self.first_sweep_mark_failure(workspace, "mentions", "delivered-read") {
                    tracing::warn!(
                        target: "forge_tools::slack",
                        event_name = "slack_mention_delivered_read_failed",
                        workspace,
                        %error,
                        "reading the delivered-mention set failed; a mention inside the overlap may \
                         be offered again this tick",
                    );
                } else {
                    tracing::debug!(
                        target: "forge_tools::slack::budget",
                        event_name = "slack_mention_delivered_read_failed",
                        workspace,
                        %error,
                        "reading the delivered-mention set still fails",
                    );
                }
                HashSet::new()
            }
        }
    }

    /// Record one mention hit as handed over.
    pub fn mark_slack_mentions_delivered(&self, workspace: &str, hits: &[(String, String)]) {
        if !self.store.available() || hits.is_empty() {
            return;
        }
        if let Err(error) = self.store.mark_mentions_delivered(workspace, hits)
            // Once per process: the pass's hits are one write, and a store
            // that cannot write would otherwise say so every pass.
            && self.first_sweep_mark_failure(workspace, "mentions", "delivery-write")
        {
            tracing::warn!(
                target: "forge_tools::slack",
                event_name = "slack_mention_delivery_write_failed",
                workspace,
                hits = hits.len(),
                %error,
                "recording a pass's delivered mentions failed; the overlap may offer them again",
            );
        }
    }

    /// Record that the user is in a thread, so every later walk reads past
    /// the cursor rather than the whole thread. Bound to the row the walk
    /// listed: `generation` is the row's generation as the walk read it, and
    /// a row pruned and re-created since is a different thread.
    pub fn mark_slack_thread_participating(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
        generation: u64,
    ) {
        if !self.store.available() {
            return;
        }
        let mut update = |record: &mut Option<SlackThreadRecord>| {
            if let Some(record) = record.as_mut()
                && record.generation == generation
            {
                record.participating = true;
            }
        };
        if let Err(error) =
            self.store.update_thread(workspace, conversation, parent_ts, &mut update)
        {
            tracing::warn!(
                target: "forge_tools::slack",
                %error,
                "writing a Slack thread failed",
            );
        }
    }

    /// The idle window this workspace drops a thread after, from its
    /// `[[slack]]` entry: the followed set is per workspace, so its window
    /// is too. A workspace whose entry is gone keeps the default.
    fn slack_thread_idle_days(&self, workspace: &str) -> u64 {
        self.config
            .read()
            .iter()
            .find(|config| config.workspace.trim() == workspace)
            .map_or(DEFAULT_THREAD_IDLE_DAYS, |config| config.thread_idle_days)
    }

    /// The age a delivered block reaches before its header says so, from its
    /// `[[slack]]` entry. A workspace whose entry is gone keeps the default.
    pub fn slack_stale_after(&self, workspace: &str) -> Duration {
        let hours = self
            .config
            .read()
            .iter()
            .find(|config| config.workspace.trim() == workspace)
            .map_or(DEFAULT_STALE_AFTER_HOURS, |config| config.stale_after_hours);
        Duration::from_secs(hours.saturating_mul(3_600))
    }

    /// The conversations this workspace holds any followed thread in. The
    /// sweep widens its candidate list by this, so a thread that outlived
    /// its subscription is still walked: a thread row names its conversation
    /// id, which is what both sweep scopes key on.
    ///
    /// **A healing read, not a query-only one**: an undecodable row is
    /// quarantined and deleted while listed (one transaction, one summary
    /// warn), so the next follow re-anchors it. The listing that prunes
    /// owners and idle rows is [`Self::slack_followed_threads`], which runs
    /// once per candidate conversation.
    pub fn slack_followed_conversations(&self, workspace: &str) -> Vec<String> {
        if !self.store.available() {
            return Vec::new();
        }
        match self.store.threads_for_workspace(workspace) {
            Ok(rows) => {
                let mut conversations: Vec<String> =
                    rows.into_iter().map(|(conversation, _, _)| conversation).collect();
                conversations.sort_unstable();
                conversations.dedup();
                conversations
            }
            Err(error) => {
                tracing::warn!(
                    target: "forge_tools::slack",
                    event_name = "slack_threads_for_sweep_unreadable",
                    workspace,
                    %error,
                    "reading Slack threads for the sweep's conversation list failed",
                );
                Vec::new()
            }
        }
    }

    /// The threads tracked for a conversation, pruned while listed: an
    /// owner with no remaining subscription in the workspace is dropped
    /// from the record, a participant is kept whatever its subscriptions
    /// (that is what makes it a participant), a row with neither left is
    /// deleted, and a row idle past the workspace's window is dropped with a
    /// debug log.
    pub fn slack_followed_threads(
        &self,
        workspace: &str,
        conversation: &str,
    ) -> Vec<SlackFollowedThread> {
        if !self.store.available() {
            return Vec::new();
        }
        let rows = match self.store.threads_for(workspace, conversation) {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(
                    target: "forge_tools::slack",
                    event_name = "slack_threads_read_failed",
                    workspace,
                    conversation,
                    %error,
                    "reading Slack threads failed",
                );
                return Vec::new();
            }
        };
        let idle_days = self.slack_thread_idle_days(workspace);
        let mut out = Vec::new();
        let mut dropped_any = false;
        for (parent_ts, _record) in rows {
            // **The subscription snapshot is retaken per row, and the guard
            // is released before the row's store write**: a fsync under the
            // subscription guard stalls every subscription read with no
            // timeout (#3289). A subscription added, or a watch widened,
            // that completed before the store-side re-check bumps the
            // generation; the write refuses rather than reconciling the
            // fresh anchor as dead, and the retry re-derives from the set
            // that now holds it. The mutations the check cannot catch are
            // the generation field's residues. The
            // hook fires before the snapshot, which is the window a test
            // drives.
            Self::run_prune_row_hook(self);
            let mut attempts = 0;
            loop {
                let (subs, generation) = self.subscription_snapshot(workspace);
                let (live, alive_owners) = self.anchor_reconciliation(&subs, workspace);
                // Each row is re-read and re-pruned inside one guarded update:
                // the listing above is only the set of keys, so an owner a
                // concurrent delivery added between the listing and here is
                // judged on the row as it stands, never overwritten from a stale
                // copy.
                let mut kept = None;
                let mut stale_snapshot = false;
                // `(cursor, idle window when the row aged out, participating,
                // generation)`: what the drop line and the clock clear need,
                // captured inside the guarded update.
                let mut drop_facts: Option<(String, Option<u64>, bool, u64)> = None;
                let mut update = |record: &mut Option<SlackThreadRecord>| {
                    // **A set that moved since the snapshot is not this write's
                    // to judge.** Re-derive instead of deleting a row the live
                    // subscriptions may still hold.
                    if self.subscriptions_changed_since(generation) {
                        stale_snapshot = true;
                        return;
                    }
                    let empty;
                    let stale;
                    {
                        let Some(existing) = record.as_mut() else { return };
                        // **The boundary is the anchors list.** A row with none
                        // predates anchoring: its owners are that build's, and
                        // the alive-owner rule governs them. A row with anchors
                        // derives its owners from them: subscription anchors
                        // follow the live ids, and subscription-less legacy
                        // anchors follow the alive owners.
                        if existing.anchors.is_empty() {
                            // **A failed durable load keeps the pre-anchor
                            // owners.** The in-memory set is incomplete, and an
                            // upgraded install's rows are all legacy: pruning
                            // them against it would wipe the upgrade path.
                            if live.is_some() {
                                existing.owners.retain(|owner| {
                                    alive_owners
                                        .contains(&(owner.project.clone(), owner.team_role.clone()))
                                });
                            }
                        } else {
                            existing.reconcile_anchors(live.as_ref(), &alive_owners);
                        }
                        empty = existing.owners.is_empty() && existing.participants.is_empty();
                        // **A participating row is never idle-pruned (#3192.3).**
                        // The row is what keeps a thread the user is in swept;
                        // dropping it makes a later reply invisible - the parent
                        // is outside the newest 200, so nothing re-anchors it.
                        // The thread clock bounds the cost instead: the row is
                        // read once per cycle, not once per pass. Only a row with
                        // no destination left is dropped here.
                        stale = !empty
                            && !existing.participating
                            && thread_idle_days(&existing.cursor) >= idle_days;
                        if !empty && !stale {
                            kept = Some(SlackFollowedThread {
                                parent_ts: parent_ts.clone(),
                                generation: existing.generation,
                                dm_class: existing.dm_class,
                                owners: existing.owners.clone(),
                                participants: existing.participants.clone(),
                                participating: existing.participating,
                            });
                            return;
                        }
                        drop_facts = Some((
                            existing.cursor.clone(),
                            stale.then_some(idle_days),
                            existing.participating,
                            existing.generation,
                        ));
                    }
                    *record = None;
                };
                match self.store.update_thread(workspace, conversation, &parent_ts, &mut update) {
                    Err(error) => {
                        tracing::warn!(
                            target: "forge_tools::slack",
                            event_name = "slack_thread_prune_failed",
                            workspace,
                            conversation,
                            parent = %parent_ts,
                            %error,
                            "pruning a Slack thread failed",
                        );
                        break;
                    }
                    Ok(_) if stale_snapshot => {
                        attempts += 1;
                        if attempts >= SUBSCRIPTION_RETRY_ATTEMPTS {
                            tracing::debug!(
                                target: "forge_tools::slack",
                                event_name = "slack_thread_prune_contended",
                                workspace,
                                conversation,
                                parent = %parent_ts,
                                "the subscription set kept changing under a prune; the row is left \
                                 for the next pass",
                            );
                            break;
                        }
                        continue;
                    }
                    Ok(_) => {}
                }
                if let Some((cursor, window_days, participating, generation)) = &drop_facts {
                    self.forget_thread_clocks(workspace, conversation, &parent_ts, *generation);
                    self.clear_thread_resume_naming(workspace, conversation);
                    dropped_any = true;
                    if *participating {
                        report_participating_thread_drop(
                            workspace,
                            conversation,
                            &parent_ts,
                            cursor,
                        );
                    } else if window_days.is_some() {
                        tracing::debug!(
                            target: "forge_tools::slack",
                            workspace,
                            conversation,
                            parent = %parent_ts,
                            "dropping an idle Slack thread",
                        );
                    }
                    break;
                }
                if let Some(row) = kept {
                    out.push(row);
                }
                break;
            }
        }
        // The listing is where a thread row ends, and it runs inside the
        // pump's own sweep: when the last row in a subscription-less
        // workspace ages out here, this is the only place that can tell the
        // pump its work is done.
        if dropped_any {
            self.stop_slack_subsystem_if_idle();
        }
        out
    }

    /// A thread's reply cursor, or `None` when the thread has none yet.
    pub fn slack_thread_watermark(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
    ) -> Result<Option<String>, String> {
        self.store
            .thread(workspace, conversation, parent_ts)
            .map(|record| record.map(|record| record.cursor))
    }

    /// Record the class a listing named for a conversation on one thread
    /// row, so the verdict outlives the listing's TTL. A DM the directory
    /// later stops carrying stays classified as a DM.
    pub fn mark_slack_thread_dm_class(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
        dm_class: bool,
    ) {
        if !self.store.available() {
            return;
        }
        let mut update = |record: &mut Option<SlackThreadRecord>| {
            if let Some(record) = record.as_mut() {
                record.dm_class = Some(dm_class);
            }
        };
        match self.store.update_thread(workspace, conversation, parent_ts, &mut update) {
            Ok(_) => {
                // The class is known now: the walk no longer needs the
                // first-sight clock for this thread.
                let key = (workspace.to_owned(), conversation.to_owned(), parent_ts.to_owned());
                self.slack_unclassified_threads.lock().remove(&key);
            }
            // Once per process: a store that fails writes would otherwise
            // re-warn per thread per cycle, and the walk writes this once
            // per newly classified thread.
            Err(error) => {
                if self.first_sweep_mark_failure(workspace, "thread-class", "write") {
                    tracing::warn!(
                        target: "forge_tools::slack",
                        event_name = "slack_thread_class_write_failed",
                        workspace,
                        conversation,
                        parent = %parent_ts,
                        %error,
                        "recording a Slack thread's conversation class failed",
                    );
                } else {
                    tracing::debug!(
                        target: "forge_tools::slack::budget",
                        event_name = "slack_thread_class_write_failed",
                        workspace,
                        conversation,
                        parent = %parent_ts,
                        %error,
                        "recording a Slack thread's conversation class still fails",
                    );
                }
            }
        }
    }

    /// Advance a thread's reply cursor on the row the walk listed, through
    /// the store so it survives a restart. **A missing row is a pruned
    /// thread, not a new one**: creating one here resurrected an ownerless
    /// row at the walk's cursor, and a row re-created under the same key
    /// carries a fresh generation whose position this walk never read.
    pub fn set_slack_thread_watermark(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
        ts: &str,
        generation: u64,
        destinations: &[SlackThreadOwner],
    ) {
        if !self.store.available() {
            return;
        }
        let mut update = |record: &mut Option<SlackThreadRecord>| {
            if let Some(record) = record.as_mut()
                && record.generation == generation
                // **The compare rides the write's own transaction.** A
                // follower added between the walk's destination snapshot and
                // this write has not seen the block; advancing the cursor
                // would put those replies above it forever for that owner.
                && record
                    .owners
                    .iter()
                    .chain(record.participants.iter())
                    .all(|owner| destinations.contains(owner))
                // **The cursor only moves forward.** The block's gate reads
                // this cursor and writes its high-water in a separate
                // transaction: two walks of one thread can land their writes
                // in either order, and a stale backwards write landing
                // between the gate's read and the block's write breaks the
                // gate's premise - the block records a high-water above the
                // watermark for replies it never carried, and the walk's
                // filter hides them unless an edit stamp newer than the
                // thread's edit watermark re-offers them (an unedited reply
                // is lost). It also costs the next walk a re-read of replies
                // an earlier pass already carried - the block, or an earlier
                // walk when its record is below them - and that re-read is a
                // duplicate for any destination whose durable high-water does
                // not cover them: below them, or never written while the row
                // trailed the conversation watermark.
                && ts > record.cursor.as_str()
            {
                ts.clone_into(&mut record.cursor);
            }
        };
        if let Err(error) =
            self.store.update_thread(workspace, conversation, parent_ts, &mut update)
        {
            // Once per process: a store that fails writes would otherwise
            // re-warn per thread per pass.
            if self.first_sweep_mark_failure(workspace, "thread-cursor", "write") {
                tracing::warn!(
                    target: "forge_tools::slack",
                    event_name = "slack_thread_cursor_write_failed",
                    workspace,
                    conversation,
                    parent = %parent_ts,
                    %error,
                    "reading or writing a Slack thread cursor failed",
                );
            } else {
                tracing::debug!(
                    target: "forge_tools::slack::budget",
                    event_name = "slack_thread_cursor_write_failed",
                    workspace,
                    conversation,
                    parent = %parent_ts,
                    %error,
                    "reading or writing a Slack thread cursor still fails",
                );
            }
        }
    }

    /// The generation of a followed thread's row right now. `Ok(None)` when
    /// it does not exist; an error means the store could not be read, which
    /// is not "no row" and must not be treated as one.
    pub fn slack_thread_generation(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
    ) -> Result<Option<u64>, String> {
        if !self.store.available() {
            return Ok(None);
        }
        self.store
            .thread(workspace, conversation, parent_ts)
            .map(|record| record.map(|record| record.generation))
    }

    /// How long the walk has held this thread because no listing names its
    /// conversation: `None` on the first sight, `Some(age)` after.
    pub fn unclassified_thread_age(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
    ) -> Option<Duration> {
        let key = (workspace.to_owned(), conversation.to_owned(), parent_ts.to_owned());
        let mut seen = self.slack_unclassified_threads.lock();
        match seen.entry(key) {
            std::collections::hash_map::Entry::Occupied(entry) => Some(entry.get().elapsed()),
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(Instant::now());
                None
            }
        }
    }

    /// The newest reply of a thread already handed to `owner`, durable with
    /// the thread row. The reply cursor is shared and holds on a failed
    /// hand-off, so this per-destination high-water is what keeps a revisit
    /// idempotent for the destinations that already received the replies.
    pub fn slack_thread_delivery(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
        owner: &SlackThreadOwner,
    ) -> Option<String> {
        match self.store.thread_delivery(workspace, conversation, parent_ts, owner) {
            Ok(delivered) => delivered,
            Err(error) => {
                // Once per process: a store that cannot answer would
                // otherwise say so per destination per thread walked. The
                // miss only costs a possible duplicate, which the delivery
                // memory absorbs.
                if self.first_sweep_mark_failure(workspace, "thread-delivery", "read") {
                    tracing::warn!(
                        target: "forge_tools::slack",
                        event_name = "slack_thread_delivery_read_failed",
                        workspace,
                        conversation,
                        parent = %parent_ts,
                        %error,
                        "reading a Slack thread delivery high-water failed; a revisit may \
                         re-deliver to this destination",
                    );
                }
                None
            }
        }
    }

    /// Record that `owner` was handed the thread's replies through `ts`.
    pub fn set_slack_thread_delivery(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
        owner: &SlackThreadOwner,
        ts: &str,
        generation: u64,
    ) {
        if !self.store.available() {
            return;
        }
        if let Err(error) = self.store.set_thread_delivery(
            workspace,
            conversation,
            parent_ts,
            owner,
            ts,
            generation,
        )
            // Once per process: this runs once per destination per thread
            // walked, so a dead store would otherwise say so per hand-off.
            && self.first_sweep_mark_failure(workspace, "thread-delivery", "write")
        {
            tracing::warn!(
                target: "forge_tools::slack",
                event_name = "slack_thread_delivery_write_failed",
                workspace,
                conversation,
                parent = %parent_ts,
                project = %owner.project,
                team_role = ?owner.team_role,
                %error,
                "writing a Slack thread delivery high-water failed; a revisit may re-deliver",
            );
        }
    }

    /// A thread's newest judged edit stamp. The map is a cache; a miss reads
    /// the row, so a restart judges edits against what the last process
    /// delivered instead of re-offering the thread's whole edit history.
    pub fn slack_thread_edit_watermark(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
    ) -> Option<String> {
        let key = (workspace.to_owned(), conversation.to_owned(), parent_ts.to_owned());
        // **A cached stamp belongs to the row it was read from.** A row
        // pruned and re-created under the same key is a different thread and
        // must not inherit the old stamp.
        if let Some((cached_generation, mark)) =
            self.slack_thread_edit_watermarks.lock().get(&key).cloned()
        {
            let same_row = self
                .store
                .thread(workspace, conversation, parent_ts)
                .ok()
                .flatten()
                .is_some_and(|record| record.generation == cached_generation);
            if same_row {
                return Some(mark);
            }
        }
        if !self.store.available() {
            return None;
        }
        // A stamped row answers from a plain read; only a row that predates
        // the field needs the guarded seed below, so a cache miss on a
        // current row costs no write. A read that fails falls through to the
        // guarded seed, which reports the store error.
        if let Ok(Some(record)) = self.store.thread(workspace, conversation, parent_ts)
            && let Some(mark) = record.edit_watermark
        {
            self.cache_slack_thread_edit_watermark(&key, record.generation, &mark);
            return Some(mark);
        }
        // The seed is a read-modify-write like any other: a row written
        // before the stamp existed gains one inside the same guard, so a
        // follow that lands in between cannot have its owner overwritten by
        // a stale copy, and a row a prune took is not written back into
        // existence.
        let mut mark: Option<String> = None;
        let mut seed_generation: Option<u64> = None;
        let mut update = |record: &mut Option<SlackThreadRecord>| {
            let Some(record) = record.as_mut() else {
                return;
            };
            seed_generation = Some(record.generation);
            // A row written before the stamp was stored has none. Its cursor
            // approximates it, and both costs are bounded to the upgrade: an
            // edit that landed before it and sits below the cursor but was
            // never judged is dropped, and an already-handed correction above
            // the cursor is re-offered once.
            let seed = if let Some(existing) = record.edit_watermark.clone() {
                existing
            } else {
                let seed = record.cursor.clone();
                record.edit_watermark = Some(seed.clone());
                seed
            };
            mark = Some(seed);
        };
        if let Err(error) =
            self.store.update_thread(workspace, conversation, parent_ts, &mut update)
        {
            tracing::warn!(
                target: "forge_tools::slack",
                event_name = "slack_thread_edit_stamp_read_failed",
                workspace,
                conversation,
                parent = %parent_ts,
                %error,
                "reading or writing a Slack thread failed; its edit stamp was not stored",
            );
            // The closure still read the row's cursor; a write that failed
            // must not make the caller re-offer the thread's whole edit
            // history.
            return mark;
        }
        // No row: nothing durable to stamp, and a row created later seeds
        // its own, so nothing is cached against its key.
        let mark = mark?;
        let generation = seed_generation?;
        // Forward only, like every other cache write: a concurrent advance
        // that landed while the seed was being stored must not be rolled
        // back here.
        self.cache_slack_thread_edit_watermark(&key, generation, &mark);
        Some(mark)
    }

    /// Advance a thread's judged edit stamp, through the store so a restart
    /// does not re-offer the correction it clears. The mark only moves
    /// forward: a caller that read a stale value must not roll a newer one
    /// back. Bound to the row the caller listed: `generation` is the row's
    /// generation as the walk read it, and a row pruned and re-created since
    /// takes no stamp from this walk.
    pub fn set_slack_thread_edit_watermark(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
        ts: &str,
        generation: u64,
    ) {
        let key = (workspace.to_owned(), conversation.to_owned(), parent_ts.to_owned());
        if !self.store.available() {
            self.cache_slack_thread_edit_watermark(&key, generation, ts);
            return;
        }
        // **No row means no mark.** The stamp belonged to a row that no
        // longer exists; caching it would let a stale walk's larger mark
        // outlive a re-follow's own seed and drop an edit stamped between
        // the two. A row created later seeds its own. A row re-created under
        // the same key is a different thread: neither its stamp nor the
        // cache moves.
        let mut cached: Option<String> = None;
        let mut update = |record: &mut Option<SlackThreadRecord>| {
            let Some(record) = record.as_mut() else {
                return;
            };
            if record.generation != generation {
                return;
            }
            match record.edit_watermark.as_deref() {
                // The mark only moves forward: a caller that read a stale
                // value must not roll a newer one back.
                Some(mark) if ts <= mark => cached = Some(mark.to_owned()),
                _ => {
                    record.edit_watermark = Some(ts.to_owned());
                    cached = Some(ts.to_owned());
                }
            }
        };
        if let Err(error) =
            self.store.update_thread(workspace, conversation, parent_ts, &mut update)
        {
            tracing::warn!(
                target: "forge_tools::slack",
                event_name = "slack_thread_edit_stamp_advance_failed",
                workspace,
                conversation,
                parent = %parent_ts,
                %error,
                "reading or writing a Slack thread failed; its edit stamp was not advanced",
            );
            return;
        }
        if let Some(mark) = cached {
            self.cache_slack_thread_edit_watermark(&key, generation, &mark);
        }
    }

    /// Cache a thread's edit stamp, moving it forward only within one row
    /// generation. **The generation is part of the entry**: a stamp cached
    /// for a row that was pruned and re-created is another thread's and is
    /// replaced, never advanced over.
    fn cache_slack_thread_edit_watermark(
        &self,
        key: &(String, String, String),
        generation: u64,
        ts: &str,
    ) {
        let mut marks = self.slack_thread_edit_watermarks.lock();
        match marks.get(key) {
            Some((held_generation, mark)) if *held_generation == generation => {
                if ts > mark.as_str() {
                    marks.insert(key.clone(), (generation, ts.to_owned()));
                }
            }
            // **A later generation's entry is the re-created row's**; a
            // stale write must not replace it, or the new row inherits the
            // old row's stamp.
            Some((held_generation, _)) if *held_generation > generation => {}
            _ => {
                marks.insert(key.clone(), (generation, ts.to_owned()));
            }
        }
    }

    /// Watch `conversation` because a mention arrived in it, owned by
    /// whoever subscribes to mentions in that workspace - not the orchestrator,
    /// and not whichever session happens to be active. `All` mode is
    /// deliberate: pulled into a conversation by a mention, the agent
    /// should see what is said next rather than only the next mention.
    /// The cursor starts at `since` (the mention that pulled us in), so
    /// the channel's history is not swept. Returns whether a record was
    /// added. A label that is empty or the conversation id itself (the
    /// search path's fallback) stores as no name.
    pub fn auto_subscribe_slack_conversation(
        &self,
        workspace: &str,
        conversation: &str,
        since: &str,
        name: Option<&str>,
    ) -> bool {
        let owner = {
            let subs = self.slack_subs.lock();
            let owner = subs.iter().find(|sub| {
                sub.workspace == workspace
                    && matches!(sub.target, SlackSubscriptionTarget::Mentions)
            });
            let Some(owner) = owner else { return false };
            let covered = subs.iter().any(|sub| {
                sub.workspace == workspace
                    && sub.project == owner.project
                    && sub.team_role == owner.team_role
                    && matches!(
                        &sub.target,
                        SlackSubscriptionTarget::Conversation { id, .. } if id == conversation
                    )
            });
            if covered {
                return false;
            }
            (owner.project.clone(), owner.team_role.clone())
        };

        // The cursor starts at the mention that pulled us in - but only when
        // the conversation has no cursor yet. The cursor is shared by
        // every owner watching the conversation, and another owner's
        // pending window must survive this auto-subscribe; the mention
        // itself was delivered through search, not this cursor.
        if !self.slack_has_cursor(workspace, conversation) {
            self.set_slack_watermark(workspace, conversation, since);
            // A fresh baseline means any stored page cursor is the previous
            // subscription's: it would resume past everything before it.
            self.clear_history_resume(workspace, conversation);
        }

        self.add_slack_subscription(
            SlackSubscription {
                id: Uuid::new_v4(),
                workspace: workspace.to_owned(),
                project: owner.0,
                team_role: owner.1,
                target: SlackSubscriptionTarget::Conversation {
                    id: conversation.to_owned(),
                    name: name
                        .filter(|label| !label.is_empty() && *label != conversation)
                        .map(str::to_owned),
                    mode: SlackWatchMode::All,
                },
                created_at: SystemTime::now(),
            },
            true,
        );
        // The mention-pulled conversation joins the conversation scope, so
        // a DM-scope resume mark naming a thread here is now unreachable.
        self.clear_thread_resume_naming(workspace, conversation);
        // The same watch, through the mention path: a verdict from an
        // earlier read must not skip the subscription this mention just
        // created, and the directory never names a conversation the user is
        // not in, so nothing else would clear it.
        self.clear_gone_verdict_on_watch(workspace, conversation);
        true
    }

    /// Per-workspace pump liveness, for the Inspector's SLACK section.
    /// One entry per workspace a pump has reported on.
    pub fn slack_connected_workspaces(&self) -> BTreeMap<String, bool> {
        self.slack_connected.lock().clone()
    }

    /// The workspaces whose pump is running. Test-only: the Inspector draws
    /// liveness, not the handle.
    #[cfg(any(test, feature = "testing"))]
    pub fn pump_labels(&self) -> Vec<String> {
        self.slack_subsystem.lock().keys().cloned().collect()
    }

    /// Seed one workspace's authenticated user id, standing in for the boot
    /// `auth.test`. Test-only, so a sweep test needs no live token.
    #[cfg(any(test, feature = "testing"))]
    pub fn seed_user_id(&self, workspace: &str, user_id: &str) {
        self.slack_user_ids.lock().insert(workspace.to_owned(), user_id.to_owned());
    }

    /// Age every live post mark for one conversation past its request
    /// budget, standing in for a call that used all of it. Test-only: what
    /// the expiry means is the production read's.
    #[cfg(any(test, feature = "testing"))]
    pub fn expire_post_marks(&self, workspace: &str, conversation: &str) {
        let key = (workspace.to_owned(), conversation.to_owned());
        let mut inflight = self.slack_inflight.lock();
        let Some(stamps) = inflight.get_mut(&key) else { return };
        let stale = Instant::now()
            .checked_sub(REQUEST_TIMEOUT + Duration::from_secs(1))
            .unwrap_or_else(Instant::now);
        for stamp in stamps {
            stamp.since = stale;
        }
    }

    /// Watch a conversation for this owner, handing back the record that
    /// already exists when there is one - a second record renders as a second
    /// Inspector row for one channel. A watch whose mode differs updates that
    /// record, since the caller asked for something it did not have and there
    /// is no other route to change a mode. The check and the write share one
    /// guard, so two subscribes racing cannot both create.
    pub fn watch_slack_conversation(
        &self,
        workspace: &str,
        project: &str,
        team_role: Option<&str>,
        conversation: &str,
        mode: SlackWatchMode,
        durable: bool,
    ) -> SlackSubscription {
        // The announcement is made after the guards drop: it reads both
        // connectors' sets, and a second lock on the one held here is a
        // deadlock rather than a warning.
        let (sub, moved) = {
            let mut subs = self.slack_subs.lock();
            let pair = if let Some(existing) = subs.iter_mut().find(|sub| {
                sub.workspace == workspace
                    && sub.project == project
                    && sub.team_role.as_deref() == team_role
                    && matches!(
                        &sub.target,
                        SlackSubscriptionTarget::Conversation { id, .. } if id == conversation
                    )
            }) {
                let mut moved = false;
                if let SlackSubscriptionTarget::Conversation { mode: stored, .. } =
                    &mut existing.target
                {
                    // A same-mode watch writes the record it already holds,
                    // so the section moved for neither.
                    moved = *stored != mode;
                    *stored = mode;
                }
                if durable && let Err(error) = self.store.insert_subscription(existing) {
                    tracing::warn!(
                        target: "forge_tools::slack",
                        %error,
                        "persisting a Slack subscription failed",
                    );
                }
                (existing.clone(), moved)
            } else {
                let sub = SlackSubscription {
                    id: Uuid::new_v4(),
                    workspace: workspace.to_owned(),
                    project: project.to_owned(),
                    team_role: team_role.map(str::to_owned),
                    target: SlackSubscriptionTarget::Conversation {
                        id: conversation.to_owned(),
                        name: None,
                        mode,
                    },
                    created_at: SystemTime::now(),
                };
                if durable && let Err(error) = self.store.insert_subscription(&sub) {
                    tracing::warn!(
                        target: "forge_tools::slack",
                        %error,
                        "persisting a Slack subscription failed",
                    );
                }
                subs.push(sub.clone());
                (sub, true)
            };
            // A set that moved gets a new generation, so a prune or follow
            // holding the prior one refuses its stale write (#3289).
            if pair.1 {
                self.bump_slack_subs_generation();
            }
            pair
        };
        if moved {
            self.emit.subscriptions_changed(project);
        }
        // **A conversation can change scope.** Watching a DM as a named
        // chat moves it off the DM class's walk; a thread resume mark the
        // DM scope left pointing into it would never be reached again.
        self.clear_thread_resume_naming(workspace, conversation);
        self.clear_gone_verdict_on_watch(workspace, conversation);
        // **A mode change rewrites the anchors its subscription put on the
        // conversation.** Narrowing to mentions DROPS the subscription's
        // AllWatch anchors: the owner leaves the row unless another anchor
        // or a participant holds it, and a row left with no owners and no
        // participants is removed there. Widening converts its Mention
        // anchors back to AllWatch. The class is provenance, not a delivery
        // filter: a row that stands delivers to its owners under either
        // class. A brand-new subscription runs the same rewrite and it is a
        // no-op by construction: its id is fresh, so no anchor can carry it
        // - only a mode change has anchors to move.
        if moved {
            Self::run_watch_rewrite_hook(self);
            // **The rewrite runs under the subscription guard, and its
            // direction comes from the mode the live record now holds.**
            // Two watch changes racing on one subscription must apply
            // serially: a narrowing whose rewrite ran on the mode it was
            // called with, after a widening had already landed, deleted the
            // AllWatch anchors the widening had just converted - the live
            // subscription ended all-replies with no anchor, and thread
            // replies stopped until a sweep re-anchored the parent (#3290).
            // Under the guard the late rewrite sees the live mode and
            // becomes a no-op against the widening's work. **This thread-row
            // rewrite is the one store write that keeps the guard**: a mode
            // change's cost, a user action, not the sweep's - the prune and
            // follow paths run often and release it (#3289). The watch's own
            // durable subscription insert also runs under the guard, which is
            // #3293's pre-existing site, not a pattern this rewrite follows.
            let rewrite = {
                let subs = self.slack_subs.lock();
                let live_mode = subs.iter().find(|live| live.id == sub.id).and_then(|live| {
                    match &live.target {
                        SlackSubscriptionTarget::Conversation { id, mode, .. }
                            if id == conversation =>
                        {
                            Some(*mode)
                        }
                        _ => None,
                    }
                });
                match live_mode {
                    Some(SlackWatchMode::MentionsOnly) => self.store.rewrite_thread_anchors(
                        workspace,
                        sub.id,
                        Some(ThreadAnchorClass::AllWatch),
                        None,
                    ),
                    Some(SlackWatchMode::All) => self.store.rewrite_thread_anchors(
                        workspace,
                        sub.id,
                        Some(ThreadAnchorClass::Mention),
                        Some(ThreadAnchorClass::AllWatch),
                    ),
                    // The subscription went away under this call; its removal
                    // path owns the anchors.
                    None => ThreadAnchorRewrite::default(),
                }
            };
            // Removals are settled before the error is logged: a failed
            // pass still deleted every row it reached.
            self.settle_removed_thread_rows(workspace, rewrite.removed);
            if let Some(error) = rewrite.error {
                tracing::warn!(
                    target: "forge_tools::slack",
                    event_name = "slack_thread_anchor_rewrite_failed",
                    workspace,
                    conversation,
                    subscription = %sub.id,
                    %error,
                    "rewriting a changed watch's Slack thread anchors failed; an owner the new \
                     mode no longer covers may still receive replies",
                );
            }
        }
        // **A legacy row (no anchors) keeps the old owner rule**: its owners
        // were the previous build's materialized set, and the alive-owner
        // check governs them exactly as before the anchors existed.
        self.prune_thread_owners_for_conversation(workspace, conversation);
        sub
    }

    /// Install a hook that fires before each prune row is reconciled,
    /// outside the subscription guard. Test-only: the between-rows window is
    /// where a subscription can land without deadlocking on the guard, so it
    /// is how a race test drives the state the guard closes over.
    #[cfg(any(test, feature = "testing"))]
    pub fn set_prune_row_hook(&self, hook: Box<dyn FnMut() + Send>) {
        *self.slack_prune_row_hook.lock() = Some(hook);
    }

    /// Run the between-rows hook, if a test installed one.
    fn run_prune_row_hook(slack: &Self) {
        #[cfg(not(any(test, feature = "testing")))]
        let _ = slack;
        #[cfg(any(test, feature = "testing"))]
        if let Some(hook) = slack.slack_prune_row_hook.lock().as_mut() {
            hook();
        }
    }

    /// Install a hook that fires between a follow's class check and its
    /// store write, with the subscription guard released. Test-only: the
    /// window a watch change lands in, proving the generation re-check
    /// refuses the stale write (#3289).
    #[cfg(any(test, feature = "testing"))]
    pub fn set_follow_check_hook(&self, hook: Box<dyn FnMut() + Send>) {
        *self.slack_follow_check_hook.lock() = Some(hook);
    }

    /// Install a hook that fires inside a watch change, after its
    /// subscription write and before its anchor rewrite. Test-only: the
    /// window two racing watch changes interleave in (#3290).
    #[cfg(any(test, feature = "testing"))]
    pub fn set_watch_rewrite_hook(&self, hook: Box<dyn FnMut() + Send>) {
        *self.slack_watch_rewrite_hook.lock() = Some(hook);
    }

    /// Run the between-check-and-write hook, if a test installed one.
    fn run_follow_check_hook(slack: &Self) {
        #[cfg(not(any(test, feature = "testing")))]
        let _ = slack;
        #[cfg(any(test, feature = "testing"))]
        if let Some(hook) = slack.slack_follow_check_hook.lock().as_mut() {
            hook();
        }
    }

    /// Run the watch-rewrite hook, if a test installed one. **The hook is
    /// taken out and put back**, so a hook that parks a race does not hold
    /// its own mutex and block the change it is racing. The take is its own
    /// statement: a `lock()` temporary in the `if let` scrutinee would live
    /// through the body and hold exactly that mutex.
    fn run_watch_rewrite_hook(slack: &Self) {
        #[cfg(not(any(test, feature = "testing")))]
        let _ = slack;
        #[cfg(any(test, feature = "testing"))]
        let taken = slack.slack_watch_rewrite_hook.lock().take();
        #[cfg(any(test, feature = "testing"))]
        if let Some(mut hook) = taken {
            hook();
            *slack.slack_watch_rewrite_hook.lock() = Some(hook);
        }
    }

    /// Bump the subscription set's generation. **The caller holds the set's
    /// lock**: the bump and the mutation it publishes are one critical
    /// section, or a snapshot could land between them and read a set the
    /// generation still calls current.
    fn bump_slack_subs_generation(&self) {
        self.slack_subs_generation.fetch_add(1, std::sync::atomic::Ordering::Release);
    }

    /// **The live set for `workspace` and the generation it was read at**,
    /// both taken under the one guard. The guard is released with this
    /// return; a write that follows re-checks the generation under the
    /// store's own guard and re-derives when it has moved (#3289).
    fn subscription_snapshot(&self, workspace: &str) -> (Vec<SlackSubscription>, u64) {
        let subs = self.slack_subs.lock();
        let generation = self.slack_subs_generation.load(std::sync::atomic::Ordering::Acquire);
        let snapshot = subs.iter().filter(|sub| sub.workspace == workspace).cloned().collect();
        (snapshot, generation)
    }

    /// Whether the subscription set has moved since `generation` was read.
    fn subscriptions_changed_since(&self, generation: u64) -> bool {
        self.slack_subs_generation.load(std::sync::atomic::Ordering::Acquire) != generation
    }

    /// The live ids (each carrying whether it records thread high-water) and
    /// the alive owners an anchor prune reconciles against, derived from a
    /// set snapshot the caller took under the subscription guard. **No caller
    /// holds the guard across this derivation and the row's store write**:
    /// the snapshot is taken under the guard, the guard is released, and the
    /// store-side generation re-check refuses a reconciliation a completed
    /// change has overtaken (a subscription added or a watch widened between
    /// the two would otherwise have its fresh anchor reconciled as dead, and
    /// a row it was the last owner of deleted with nothing left to re-anchor
    /// it). A mutation racing inside the re-check's own window is the
    /// residue the generation field's doc names.
    fn anchor_reconciliation(
        &self,
        subscriptions: &[SlackSubscription],
        workspace: &str,
    ) -> AnchorReconciliation {
        // A failed durable load skips reconciliation: an empty set would
        // read as every subscription being dead. The skip lasts for the
        // process - the read is never retried - and covers the pre-anchor
        // owners too, whose rows are the whole of an upgraded install's.
        // Each live id carries whether its subscription records thread
        // high-water, so an AllWatch anchor a stale snapshot wrote after a
        // narrowing is reconciled away here.
        let live: Option<HashMap<Uuid, bool>> =
            (!self.slack_subscription_load_failed()).then(|| {
                subscriptions
                    .iter()
                    .filter(|subscription| subscription.workspace == workspace)
                    .map(|subscription| {
                        (subscription.id, super::records_thread_high_water(subscription))
                    })
                    .collect()
            });
        let alive = subscriptions
            .iter()
            .filter(|subscription| subscription.workspace == workspace)
            .map(|subscription| (subscription.project.clone(), subscription.team_role.clone()))
            .collect();
        (live, alive)
    }

    /// Drop each thread row's owners that no live subscription of theirs
    /// still `owns_threads` the conversation, and delete a row left with no
    /// owner and no participant. A watch-mode change and a subscription
    /// removal are the two ways an owner stops owning a conversation it
    /// already anchored; this prune is the mode-change one.
    fn prune_thread_owners_for_conversation(&self, workspace: &str, conversation: &str) {
        if !self.store.available() {
            return;
        }
        let rows = match self.store.threads_for_workspace(workspace) {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(
                    target: "forge_tools::slack",
                    event_name = "slack_threads_for_watch_prune_unreadable",
                    workspace,
                    conversation,
                    %error,
                    "reading Slack threads at a watch change failed; an owner the new mode no \
                     longer covers may still receive replies",
                );
                return;
            }
        };
        for (held_conversation, parent_ts, _record) in rows {
            if held_conversation != conversation {
                continue;
            }
            // **The subscription snapshot is taken per row and the guard is
            // released before the row's store write**: a fsync under the
            // subscription guard stalls every subscription read with no
            // timeout (#3289). A subscription added, or a watch widened,
            // that completed before the store-side re-check bumps the
            // generation; the write refuses rather than reconciling the
            // fresh anchor as dead, and the retry re-derives from the set
            // that now holds it. The mutations the check cannot catch are
            // the generation field's residues. The
            // hook fires before the snapshot.
            Self::run_prune_row_hook(self);
            let mut attempts = 0;
            loop {
                let (subs, generation) = self.subscription_snapshot(workspace);
                let (live, alive) = self.anchor_reconciliation(&subs, workspace);
                let mut dropped: Option<(String, bool, u64)> = None;
                let mut stale_snapshot = false;
                let mut update = |record: &mut Option<SlackThreadRecord>| {
                    // **A set that moved since the snapshot is not this
                    // write's to judge.** Re-derive instead of deleting a row
                    // the live subscriptions may still hold.
                    if self.subscriptions_changed_since(generation) {
                        stale_snapshot = true;
                        return;
                    }
                    let Some(existing) = record.as_mut() else { return };
                    // **The boundary is the anchors list.** A row with none
                    // predates anchoring and keeps its pre-anchor rule: an
                    // owner whose live subscriptions no longer own the
                    // conversation is dropped. A row with anchors derives its
                    // owners from them: the mode rewrite already dropped the
                    // changed subscription's AllWatch anchor, a dead id is
                    // reconciled here, and the subscription-less legacy
                    // anchors follow the alive set.
                    if existing.anchors.is_empty() {
                        // **A failed durable load keeps the pre-anchor
                        // owners**: the in-memory set is incomplete, and an
                        // upgraded install's rows are all legacy.
                        if live.is_some() {
                            existing.owners.retain(|owner| {
                                thread_owner_owns(
                                    subs.as_slice(),
                                    workspace,
                                    &held_conversation,
                                    existing.dm_class,
                                    owner,
                                )
                            });
                        }
                    } else {
                        existing.reconcile_anchors(live.as_ref(), &alive);
                    }
                    if existing.owners.is_empty() && existing.participants.is_empty() {
                        dropped = Some((
                            existing.cursor.clone(),
                            existing.participating,
                            existing.generation,
                        ));
                        *record = None;
                    }
                };
                match self.store.update_thread(
                    workspace,
                    &held_conversation,
                    &parent_ts,
                    &mut update,
                ) {
                    Err(error) => {
                        tracing::warn!(
                            target: "forge_tools::slack",
                            event_name = "slack_thread_watch_prune_failed",
                            workspace,
                            conversation = %held_conversation,
                            parent = %parent_ts,
                            %error,
                            "pruning a Slack thread owner at a watch change failed",
                        );
                        break;
                    }
                    Ok(_) if stale_snapshot => {
                        attempts += 1;
                        if attempts >= SUBSCRIPTION_RETRY_ATTEMPTS {
                            tracing::debug!(
                                target: "forge_tools::slack",
                                event_name = "slack_thread_watch_prune_contended",
                                workspace,
                                conversation = %held_conversation,
                                parent = %parent_ts,
                                "the subscription set kept changing under a prune; the row is \
                                 left for the next pass",
                            );
                            break;
                        }
                        continue;
                    }
                    Ok(_) => {}
                }
                if let Some((cursor, participating, generation)) = &dropped {
                    self.forget_thread_clocks(
                        workspace,
                        &held_conversation,
                        &parent_ts,
                        *generation,
                    );
                    self.clear_thread_resume_naming(workspace, &held_conversation);
                    if *participating {
                        report_participating_thread_drop(
                            workspace,
                            &held_conversation,
                            &parent_ts,
                            cursor,
                        );
                    }
                }
                break;
            }
        }
    }

    /// The owners of every DM-class subscription in `workspace`, whichever
    /// project owns it: the walk delivers a DM thread's replies to all of
    /// them, and a correction's coverage proof must count them as
    /// destinations (#3284).
    pub fn slack_dm_owners_for_workspace(&self, workspace: &str) -> Vec<SlackThreadOwner> {
        self.slack_subs
            .lock()
            .iter()
            .filter(|sub| {
                sub.workspace == workspace
                    && matches!(sub.target, SlackSubscriptionTarget::DirectMessages)
            })
            .map(|sub| SlackThreadOwner {
                project: sub.project.clone(),
                team_role: sub.team_role.clone(),
            })
            .collect()
    }

    /// Every Slack subscription owned in `project`, whichever session
    /// owns it. Backs the pump, which needs the whole set.
    pub fn slack_subscriptions_for_project(&self, project: &str) -> Vec<SlackSubscription> {
        self.slack_subs.lock().iter().filter(|s| s.project == project).cloned().collect()
    }

    /// Remove the subscription `id` in `project` only when its owner
    /// matches `owner` (`None` = an orchestrator subscription, `Some(label)` =
    /// that thread's), from both the active set and the store.
    /// Returns the row as it stood (`None` when nothing matched). Backs
    /// the owner-scoped `slack__unsubscribe` so a caller removes only
    /// what it subscribed.
    pub fn remove_slack_subscription_owned_by(
        &self,
        project: &str,
        id: Uuid,
        owner: Option<&str>,
    ) -> Option<SlackSubscription> {
        let removed_sub = {
            let subs = self.slack_subs.lock();
            subs.iter()
                .find(|s| s.id == id && s.project == project && s.team_role.as_deref() == owner)
                .cloned()
        };
        let removed_sub = removed_sub?;
        {
            let mut subs = self.slack_subs.lock();
            subs.retain(|s| s.id != id);
            self.bump_slack_subs_generation();
        }
        if let Err(error) = self.store.remove_subscription(id) {
            tracing::warn!(
                target: "forge_tools::slack",
                %error,
                "removing a persisted Slack subscription failed",
            );
        }
        // **The removed subscription's anchors go with it**, across every
        // thread row in the workspace; a row left with no owners and no
        // participants is removed, and participants keep theirs. Removals
        // are settled before the error is logged: a failed pass still
        // deleted every row it reached.
        let rewrite = self.store.rewrite_thread_anchors(&removed_sub.workspace, id, None, None);
        self.settle_removed_thread_rows(&removed_sub.workspace, rewrite.removed);
        if let Some(error) = rewrite.error {
            tracing::warn!(
                target: "forge_tools::slack",
                event_name = "slack_thread_anchor_prune_failed",
                workspace = %removed_sub.workspace,
                subscription = %id,
                %error,
                "dropping the removed subscription's Slack thread anchors failed; a thread it \
                 anchored may still deliver",
            );
        }
        self.prune_slack_threads(&removed_sub.workspace);
        self.clear_slack_cursors_after_removal(&removed_sub);
        // A conversation losing its last watcher may also leave the walk's
        // scope, so a resume mark naming it would never be reached again.
        if let SlackSubscriptionTarget::Conversation { id, .. } = &removed_sub.target {
            self.clear_thread_resume_naming(&removed_sub.workspace, id);
        }
        self.emit.subscriptions_changed(project);
        Some(removed_sub)
    }

    /// Clear the sweep cursors the removed subscription was the last
    /// cover for. "Has cursor" must mean a live pending window: a cursor
    /// left behind by the last unsubscribe replays the whole gap to a
    /// later subscriber as fresh deliveries, and the mention cursor has
    /// no baseline arm at all, so its clearing is what makes the
    /// re-subscribe seed fresh.
    pub fn clear_slack_cursors_after_removal(&self, removed: &SlackSubscription) {
        if !self.store.available() {
            return;
        }
        // **The coverage re-check and the cursor drop share the subscription
        // guard.** The check and the write must be one critical section: a
        // watcher that lands between them would have baselined from the old
        // cursor (`slack_has_cursor` saw it) and then have its cursor
        // removed under it, losing the socket-down span when the mention or
        // socket walk resumes. The drop is a redb commit under the guard,
        // which is the trade #3289 accepts for this path: an unsubscribe is
        // a user action, unlike the per-pass prune and follow writes (#3284,
        // judge L4; #3293's class).
        let covered = |subs: &[SlackSubscription], conversation: &str| {
            subs.iter().any(|sub| {
                sub.workspace == removed.workspace
                    && match &sub.target {
                        SlackSubscriptionTarget::Conversation { id, .. } => id == conversation,
                        SlackSubscriptionTarget::Mentions => conversation == MENTION_CURSOR,
                        SlackSubscriptionTarget::DirectMessages => false,
                    }
            })
        };
        let drop_cursor = |conversation: &str| {
            let subs = self.slack_subs.lock();
            if covered(&subs, conversation) {
                return;
            }
            match self.store.remove_watermark(&removed.workspace, conversation) {
                Ok(true) => tracing::debug!(
                    target: "forge_tools::slack",
                    workspace = %removed.workspace,
                    conversation,
                    "cleared a sweep cursor with no watcher left",
                ),
                Ok(false) => {}
                Err(error) => tracing::warn!(
                    target: "forge_tools::slack",
                    event_name = "slack_sweep_cursor_clear_failed",
                    workspace = %removed.workspace,
                    conversation,
                    %error,
                    "clearing a Slack sweep cursor failed",
                ),
            }
            // The page cursor belongs to the same walk: a re-subscribed
            // conversation must not resume at a page of the old backlog.
            self.clear_history_resume(&removed.workspace, conversation);
        };
        match &removed.target {
            SlackSubscriptionTarget::Conversation { id, .. } => {
                drop_cursor(id);
            }
            SlackSubscriptionTarget::Mentions => {
                drop_cursor(MENTION_CURSOR);
            }
            SlackSubscriptionTarget::DirectMessages => {
                // The class covered every DM cursor the sweep baselined;
                // the ones no remaining subscription names are stale now.
                // **Known residue, out of this cut:** this branch clears
                // every DM cursor regardless of another DM subscriber; the
                // class has no per-conversation coverage check (reported for
                // filing).
                let cursors = match self.store.watermark_conversations(&removed.workspace) {
                    Ok(cursors) => cursors,
                    Err(error) => {
                        tracing::warn!(
                            target: "forge_tools::slack",
                            event_name = "slack_sweep_cursors_read_failed",
                            workspace = %removed.workspace,
                            %error,
                            "reading Slack cursors for cleanup failed",
                        );
                        return;
                    }
                };
                for conversation in cursors {
                    drop_cursor(&conversation);
                }
            }
        }
    }

    /// Drop one session from every thread row's participants in `workspace`,
    /// deleting a row left with neither owners nor participants. Teardown's
    /// counterpart to [`Self::prune_slack_threads`]: a participant outlives
    /// its subscriptions by design, so removing subscriptions alone would
    /// keep a despawned thread's Slack threads delivering - and delivery for a
    /// dead label falls through to the project orchestrator.
    fn strip_thread_participant(&self, workspace: &str, owner: &SlackThreadOwner) {
        if !self.store.available() {
            return;
        }
        let Ok(rows) = self.store.threads_for_workspace(workspace) else {
            tracing::warn!(
                target: "forge_tools::slack",
                event_name = "slack_threads_for_teardown_unreadable",
                workspace,
                project = %owner.project,
                team_role = ?owner.team_role,
                "reading Slack threads at thread teardown failed; its participation may be stranded",
            );
            return;
        };
        for (conversation, parent_ts, record) in rows {
            if !record.participants.contains(owner) {
                continue;
            }
            // `(cursor, participating, generation)`: what the drop line and
            // the clock clear need, captured inside the guarded update.
            let mut dropped: Option<(String, bool, u64)> = None;
            let mut update = |record: &mut Option<SlackThreadRecord>| {
                let Some(existing) = record.as_mut() else { return };
                existing.participants.retain(|participant| participant != owner);
                if existing.owners.is_empty() && existing.participants.is_empty() {
                    dropped = Some((
                        existing.cursor.clone(),
                        existing.participating,
                        existing.generation,
                    ));
                    *record = None;
                }
            };
            if let Err(error) =
                self.store.update_thread(workspace, &conversation, &parent_ts, &mut update)
            {
                tracing::warn!(
                    target: "forge_tools::slack",
                    event_name = "slack_thread_teardown_write_failed",
                    workspace,
                    conversation,
                    parent = %parent_ts,
                    %error,
                    "dropping a despawned thread's participation failed; its Slack threads may still deliver to the orchestrator",
                );
                continue;
            }
            if let Some((cursor, participating, generation)) = &dropped {
                self.forget_thread_clocks(workspace, &conversation, &parent_ts, *generation);
                self.clear_thread_resume_naming(workspace, &conversation);
                if *participating {
                    report_participating_thread_drop(workspace, &conversation, &parent_ts, cursor);
                }
            }
        }
    }

    /// Prune every followed thread in `workspace` against the same
    /// predicate the sweep's listing uses: an owner survives only while
    /// it holds ANY remaining subscription in the workspace, while a
    /// participant outlives its subscriptions and drops only with the row's
    /// idle window. Runs when a subscription is removed, so a thread whose
    /// conversation is no longer swept does not freeze until some sweep
    /// happens to list it - [`Self::slack_followed_threads`] re-prunes as a
    /// backstop. The surviving set decides because an owner key removed with
    /// one subscription may still hold others: a Mentions target anchors
    /// threads in every conversation its mentions touched.
    pub fn prune_slack_threads(&self, workspace: &str) {
        if !self.store.available() {
            return;
        }
        let rows = match self.store.threads_for_workspace(workspace) {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(
                    target: "forge_tools::slack",
                    event_name = "slack_threads_for_prune_unreadable",
                    workspace,
                    %error,
                    "reading Slack threads for pruning failed",
                );
                return;
            }
        };
        let idle_days = self.slack_thread_idle_days(workspace);
        for (conversation, parent_ts, _record) in rows {
            // **The subscription snapshot is retaken per row, and the guard
            // is released before the row's store write**: a fsync under the
            // subscription guard stalls every subscription read with no
            // timeout (#3289). A subscription added, or a watch widened,
            // that completed before the store-side re-check bumps the
            // generation; the write refuses rather than reconciling the
            // fresh anchor as dead, and the retry re-derives from the set
            // that now holds it. The mutations the check cannot catch are
            // the generation field's residues. The
            // hook fires before the snapshot, which is the window a test
            // drives.
            Self::run_prune_row_hook(self);
            let mut attempts = 0;
            loop {
                let (subs, generation) = self.subscription_snapshot(workspace);
                let (live, alive_owners) = self.anchor_reconciliation(&subs, workspace);
                // The row is re-read and re-pruned inside one guarded update,
                // so an owner a concurrent delivery added between the listing
                // and here survives: the filter runs on the row as it stands.
                // `(cursor, idle window when the row aged out, participating,
                // generation)`: what the drop line and the clock clear need,
                // captured inside the guarded update.
                let mut dropped_facts: Option<(String, Option<u64>, bool, u64)> = None;
                let mut stale_snapshot = false;
                let mut update = |record: &mut Option<SlackThreadRecord>| {
                    // **A set that moved since the snapshot is not this
                    // write's to judge.** Re-derive instead of deleting a row
                    // the live subscriptions may still hold.
                    if self.subscriptions_changed_since(generation) {
                        stale_snapshot = true;
                        return;
                    }
                    let Some(existing) = record.as_mut() else { return };
                    // **The boundary is the anchors list**: a row with none
                    // predates anchoring and keeps its alive-owner rule; a
                    // row with anchors follows the live ids, and its
                    // subscription-less legacy anchors follow the alive
                    // owners.
                    if existing.anchors.is_empty() {
                        // **A failed durable load keeps the pre-anchor
                        // owners**: the in-memory set is incomplete, and an
                        // upgraded install's rows are all legacy.
                        if live.is_some() {
                            existing.owners.retain(|owner| {
                                alive_owners
                                    .contains(&(owner.project.clone(), owner.team_role.clone()))
                            });
                        }
                    } else {
                        existing.reconcile_anchors(live.as_ref(), &alive_owners);
                    }
                    let empty = existing.owners.is_empty() && existing.participants.is_empty();
                    // **A participating row is never idle-pruned (#3192.3).**
                    // The thread clock bounds the cost; only a row with no
                    // destination left is dropped.
                    let idle = !empty
                        && !existing.participating
                        && thread_idle_days(&existing.cursor) >= idle_days;
                    if empty || idle {
                        dropped_facts = Some((
                            existing.cursor.clone(),
                            idle.then_some(idle_days),
                            existing.participating,
                            existing.generation,
                        ));
                        *record = None;
                    }
                };
                match self.store.update_thread(workspace, &conversation, &parent_ts, &mut update) {
                    Err(error) => {
                        tracing::warn!(
                            target: "forge_tools::slack",
                            event_name = "slack_thread_prune_failed",
                            workspace,
                            conversation = %conversation,
                            parent = %parent_ts,
                            %error,
                            "pruning a Slack thread failed",
                        );
                        break;
                    }
                    Ok(_) if stale_snapshot => {
                        attempts += 1;
                        if attempts >= SUBSCRIPTION_RETRY_ATTEMPTS {
                            tracing::debug!(
                                target: "forge_tools::slack",
                                event_name = "slack_thread_prune_contended",
                                workspace,
                                conversation = %conversation,
                                parent = %parent_ts,
                                "the subscription set kept changing under a prune; the row is \
                                 left for the next pass",
                            );
                            break;
                        }
                        continue;
                    }
                    Ok(_) => {}
                }
                if let Some((cursor, _, participating, generation)) = &dropped_facts {
                    if *participating {
                        report_participating_thread_drop(
                            workspace,
                            &conversation,
                            &parent_ts,
                            cursor,
                        );
                    }
                    self.forget_thread_clocks(workspace, &conversation, &parent_ts, *generation);
                    self.clear_thread_resume_naming(workspace, &conversation);
                }
                break;
            }
        }
    }

    /// Prove each workspace's token once, logging the team it belongs to
    /// or the failure. Idempotent, and a no-op with no `[[slack]]` entry.
    pub fn start_slack_verification(self: &Arc<Self>) {
        if self.clients.is_empty() {
            return;
        }
        if self.slack_verification_started.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            let Some(slack) = weak.upgrade() else { return };
            for (label, result) in slack.clients.verify_all().await {
                match result {
                    Ok(auth) => {
                        // Kept because the pump needs the id to recognise
                        // `<@U...>` mentions, and `auth.test` is the only
                        // call that reports it.
                        slack.slack_user_ids.lock().insert(label.clone(), auth.user_id.clone());
                        tracing::info!(
                            target: "forge_tools::slack",
                            workspace = %label,
                            team = %auth.team,
                            user = %auth.user,
                            "slack workspace verified",
                        );
                    }
                    Err(error) => tracing::warn!(
                        target: "forge_tools::slack",
                        event_name = "slack_boot_auth_test_failed",
                        workspace = %label,
                        %error,
                        "slack auth.test failed; the mention stream stays down until it succeeds",
                    ),
                }
            }
        });
    }

    /// Whether boot could not read the durable Slack subscriptions.
    ///
    /// **The skip is permanent for the process.** The read is never
    /// retried, so every consumer treats the in-memory set as incomplete
    /// for as long as this answers true: no reconciliation by id and no
    /// alive-owner pruning, because an empty or partial set is not the
    /// truth.
    pub fn slack_subscription_load_failed(&self) -> bool {
        self.slack_load_failed.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Re-prove one workspace's token in the background, so a boot-time
    /// auth failure heals itself instead of leaving the mention stream
    /// down until restart. Rate-limited to one attempt a minute per
    /// workspace; the caller is the host's user-id miss.
    pub fn retry_slack_user_id(self: &Arc<Self>, label: &str) {
        const RETRY_INTERVAL: Duration = Duration::from_secs(60);
        {
            let mut retries = self.slack_user_id_retries.lock();
            if retries
                .get(label)
                .is_some_and(|last| last.elapsed().is_ok_and(|elapsed| elapsed < RETRY_INTERVAL))
            {
                return;
            }
            retries.insert(label.to_owned(), SystemTime::now());
        }
        let Some(api) = self.clients.client(label) else { return };
        let weak = Arc::downgrade(self);
        let label = label.to_owned();
        tokio::spawn(async move {
            let result = api.auth_test().await;
            let Some(slack) = weak.upgrade() else { return };
            match result {
                Ok(auth) => {
                    slack.slack_user_ids.lock().insert(label.clone(), auth.user_id);
                    tracing::info!(
                        target: "forge_tools::slack",
                        workspace = %label,
                        user = %auth.user,
                        "slack user id recovered on retry",
                    );
                }
                Err(error) => tracing::warn!(
                    target: "forge_tools::slack",
                    event_name = "slack_user_id_retry_failed",
                    workspace = %label,
                    %error,
                    "slack user-id retry failed; the mention stream stays down",
                ),
            }
        });
    }

    /// Start one pump per configured workspace that has something to watch:
    /// a subscription, or a followed thread that outlived one. Idempotent
    /// per workspace, and a no-op with no `[[slack]]` entry. **A start from
    /// outside a runtime is a no-op too** (a synchronous test calls the
    /// pump-side writers without one): a pump cannot exist without a task
    /// to run it.
    pub fn start_slack_subsystem(self: &Arc<Self>) {
        if self.clients.is_empty() {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        for label in self.clients.labels() {
            // **The watch decision, the replacement check and the handle's
            // insertion are one critical section.** A concurrent stop that
            // read "idle" before this start observed the subscription would
            // otherwise remove the handle this start just inserted, leaving
            // a live subscription with no pump; two starts racing one label
            // would both spawn; and a pump that died must be replaceable
            // rather than blocking the label forever.
            let mut guard = self.slack_subsystem.lock();
            if let Some(existing) = guard.get(&label) {
                if !existing.task.is_finished() {
                    continue;
                }
                // A pump that finished on its own is reaped under the same
                // lock that mints its replacement's generation, so its late
                // writes can never land on the new instance's label.
                guard.remove(&label);
            }
            // A workspace is worth a pump when it has something to watch: a
            // subscription, or a followed thread that outlived its
            // subscription. A participant row keeps delivery alive with no
            // subscription at all, which is what #2877 is about.
            let subscribed = self.slack_subs.lock().iter().any(|sub| sub.workspace == label);
            if !subscribed && self.slack_followed_conversations(&label).is_empty() {
                continue;
            }
            // **A client is built only on the path that will actually
            // spawn.** Building one is a reqwest client plus a synchronous
            // CA-bundle read, and the pump-side writers call start once per
            // handed message; behind the registry check, a live pump costs
            // them nothing.
            #[cfg(test)]
            if let Some(probe) = self.slack_start_probe.lock().clone() {
                probe();
            }
            let host: Arc<dyn SlackHost> = Arc::new(SlackSubsystemHost::new(self));
            // **A pump that cannot build its client must not leave a handle
            // behind.** The pump refuses to start without one, and its own
            // map entry would then read as running forever; the check is
            // made before the entry exists.
            if let Err(error) = host.client(&label, REQUEST_TIMEOUT) {
                tracing::warn!(
                    target: "forge_tools::slack",
                    event_name = "slack_pump_without_client",
                    workspace = %label,
                    %error,
                    "no client for this workspace; its pump stays down",
                );
                continue;
            }
            let (poll_seconds, dm_poll_seconds) = {
                let config = self.config.read();
                let entry = config.iter().find(|config| config.workspace.trim() == label.as_str());
                // Clamped because the two clocks share one token's allowance: a
                // value below the floor is the overrun the key exists to
                // prevent (a 1 s conversation clock spends the whole share
                // every pass), and zero is refused at load.
                pump_intervals(entry)
            };
            let (shutdown_tx, shutdown_rx) = oneshot::channel();
            let generation =
                self.slack_pump_generation.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            self.slack_pump_spawns.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            // Spawning under the lock is safe: the pump's first work reaches
            // the Slack's own locks, never this map's.
            let task = runtime.spawn(crate::slack::run_workspace_pump(
                host,
                label.clone(),
                poll_seconds,
                dm_poll_seconds,
                generation,
                shutdown_rx,
            ));
            guard.insert(label.clone(), SlackPump { shutdown: shutdown_tx, task, generation });
            drop(guard);
        }
    }

    /// Stop the Slack pump for any workspace with nothing left to watch - no
    /// subscription and no followed thread - and mark it disconnected.
    /// Pumps are per workspace, so one workspace losing its subscriptions
    /// must not keep another's pump alive - nor leave its own running with
    /// nothing to watch.
    pub fn stop_slack_subsystem_if_idle(&self) {
        // **The idle decision, the removal, the stop signal and the liveness
        // write are one critical section**, the same one a start holds: a
        // start that observed a subscription either inserted its handle
        // before this pass (which then sees the subscription and keeps it)
        // or runs after it (and finds no handle to duplicate). The oneshot
        // send is non-blocking, so it is safe under the lock - and sending
        // after the release would leave a window where a start inserts a
        // second pump while the old one is still running. **The removal is
        // what revokes the old generation**: from here its liveness writes
        // are refused by the registry check, so the "disconnected" written
        // below cannot be undone by a pass still in flight.
        {
            let mut handles = self.slack_subsystem.lock();
            let running: Vec<String> = handles.keys().cloned().collect();
            for label in running {
                let subscribed = self.slack_subs.lock().iter().any(|sub| sub.workspace == label);
                // A followed thread outlives its subscription, so the
                // workspace stays pumped while one exists (#2877).
                if subscribed || !self.slack_followed_conversations(&label).is_empty() {
                    continue;
                }
                if let Some(pump) = handles.remove(&label) {
                    let _ = pump.shutdown.send(());
                    self.slack_connected.lock().insert(label, false);
                }
            }
        }
        // **A replacement may overlap the stopping pump briefly.** A start
        // that lands after this pass inserts a fresh pump while the old one
        // is still unwinding its in-flight pass; both may spend API calls
        // for a moment. The overlap is accepted - it is bounded by one
        // pass, and the generation check keeps the old instance from
        // writing anything the registry will draw.
    }

    /// `(label, failure)` pairs whose failed author lookup has not been
    /// reported yet, recording this one. The once-per-user line the sweep
    /// relies on.
    pub fn first_author_failure(&self, workspace: &str, user: &str) -> bool {
        self.slack_author_failures.lock().insert((workspace.to_owned(), user.to_owned()))
    }

    /// The same once-per-user line for a held draft's tag lookup, kept apart
    /// from the sweep's so neither spends the other's.
    pub fn first_draft_user_failure(&self, workspace: &str, user: &str) -> bool {
        self.slack_draft_user_failures.lock().insert((workspace.to_owned(), user.to_owned()))
    }

    /// The once-per-process line for a failed sweep-mark read or write,
    /// per (workspace, scope, kind). The store call is retried either way;
    /// this only decides whether the failure is worth a line a reader sees,
    /// since a store that cannot answer would otherwise report itself every
    /// pass. A later success does not clear the entry.
    pub fn first_sweep_mark_failure(&self, workspace: &str, scope: &str, kind: &str) -> bool {
        self.slack_sweep_mark_failures.lock().insert((
            workspace.to_owned(),
            scope.to_owned(),
            kind.to_owned(),
        ))
    }

    /// The once-per-thread line for a draft's failed parent read.
    pub fn first_thread_failure(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
    ) -> bool {
        self.slack_thread_failures.lock().insert((
            workspace.to_owned(),
            conversation.to_owned(),
            parent_ts.to_owned(),
        ))
    }

    /// The Socket Mode credential for the pump, or `None` when the entry
    /// names no `app_token`: an app token is the switch between polling-only
    /// and push, and an entry without one keeps the sweep as its only path.
    fn socket_client(
        &self,
        workspace: &str,
        timeout: Duration,
    ) -> Result<Option<Arc<dyn crate::slack::SocketApi>>, String> {
        let app_token = {
            let config = self.config.read();
            config
                .iter()
                .find(|config| config.workspace.trim() == workspace)
                .and_then(|config| config.app_token.clone())
        };
        let Some(app_token) = app_token else { return Ok(None) };
        let http = (self.http)(timeout)?;
        Ok(Some(Arc::new(crate::slack::SlackSocketClient::new(http, app_token))))
    }

    /// A ready API for the pump: the host's HTTP factory with this call's
    /// timeout, and the workspace's own token.
    fn pump_client(&self, workspace: &str, timeout: Duration) -> Result<Arc<dyn SlackApi>, String> {
        let token = {
            let config = self.config.read();
            config
                .iter()
                .find(|config| config.workspace.trim() == workspace)
                .ok_or_else(|| format!("no [[slack]] entry named '{workspace}'"))?
                .token
                .clone()
        };
        self.slack_client_builds.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let http = (self.http)(timeout)?;
        Ok(Arc::new(SlackClient::new(http, token)))
    }
}

impl AskSource for Slack {
    fn asks(&self, seat: &SessionSlot) -> Vec<Ask> {
        self.slack_drafts
            .lock()
            .values()
            .filter(|held| &held.owner == seat)
            .map(|held| Ask {
                id: held.draft.id,
                kind: PendingInteractionKind::SlackDraft,
                payload: PendingAsk::SlackDraft(Box::new(held.draft.clone())),
            })
            .collect()
    }

    fn held(&self, seat: &SessionSlot) -> Vec<(PendingInteractionKind, usize)> {
        let count = self.slack_drafts.lock().values().filter(|held| &held.owner == seat).count();
        vec![(PendingInteractionKind::SlackDraft, count)]
    }

    fn kinds(&self) -> &'static [PendingInteractionKind] {
        const KINDS: &[PendingInteractionKind] = &[PendingInteractionKind::SlackDraft];
        KINDS
    }
}

/// One live post call in a conversation: its identity, when it started,
/// and whether the stall line has been said for it.
pub struct SlackPostStamp {
    pub id: u64,
    pub since: Instant,
    pub warned: bool,
}

/// Stamps are identified by a process-wide counter, so a guard's `Drop`
/// removes its own stamp even after its entry was expired and its key
/// taken again by a later post.
static NEXT_POST_STAMP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Clears one call's in-flight stamp however it ends, a failed call or a
/// panic included. It removes only its own stamp, never a later call's.
pub struct SlackPostInFlight {
    slack: Arc<Slack>,
    key: (String, String),
    id: u64,
}

impl Drop for SlackPostInFlight {
    fn drop(&mut self) {
        let mut inflight = self.slack.slack_inflight.lock();
        if let Some(stamps) = inflight.get_mut(&self.key) {
            stamps.retain(|stamp| stamp.id != self.id);
            if stamps.is_empty() {
                inflight.remove(&self.key);
            }
        }
    }
}

/// The [`SlackHost`] one pump drives: a `Weak<Slack>` behind the port, so
/// the subsystem can drop while a pump runs and every port call then
/// degrades to a no-op.
pub struct SlackSubsystemHost(std::sync::Weak<Slack>);

impl SlackSubsystemHost {
    pub fn new(slack: &Arc<Slack>) -> Self {
        Self(Arc::downgrade(slack))
    }
}

#[async_trait::async_trait]
impl SlackHost for SlackSubsystemHost {
    fn client(&self, workspace: &str, timeout: Duration) -> Result<Arc<dyn SlackApi>, String> {
        let slack = self.0.upgrade().ok_or("the slack subsystem is gone")?;
        slack.pump_client(workspace, timeout)
    }

    fn socket_api(
        &self,
        workspace: &str,
        timeout: Duration,
    ) -> Result<Option<Arc<dyn crate::slack::SocketApi>>, String> {
        let slack = self.0.upgrade().ok_or("the slack subsystem is gone")?;
        slack.socket_client(workspace, timeout)
    }

    fn user_id(&self, workspace: &str) -> Option<String> {
        let slack = self.0.upgrade()?;
        let cached = slack.slack_user_ids.lock().get(workspace).cloned();
        if cached.is_some() {
            return cached;
        }
        // A boot-time auth failure would otherwise keep the mention
        // stream down until restart; the retry heals it in the
        // background.
        slack.retry_slack_user_id(workspace);
        None
    }

    fn user_name(&self, workspace: &str, user: &str) -> Option<String> {
        let slack = self.0.upgrade()?;
        slack.slack_user_names.lock().get(&(workspace.to_owned(), user.to_owned())).cloned()
    }

    fn set_user_name(&self, workspace: &str, user: &str, name: &str) {
        let Some(slack) = self.0.upgrade() else { return };
        slack
            .slack_user_names
            .lock()
            .insert((workspace.to_owned(), user.to_owned()), name.to_owned());
    }

    fn subscriptions(&self, workspace: &str) -> Vec<SlackSubscription> {
        let Some(slack) = self.0.upgrade() else { return Vec::new() };
        slack.slack_subs.lock().iter().filter(|sub| sub.workspace == workspace).cloned().collect()
    }

    fn watermark(&self, workspace: &str, conversation: &str) -> Result<Option<String>, String> {
        let slack = self.0.upgrade().ok_or("the slack subsystem is gone")?;
        slack.store.watermark(workspace, conversation)
    }

    fn set_watermark(&self, workspace: &str, conversation: &str, ts: &str) {
        let Some(slack) = self.0.upgrade() else { return };
        slack.set_slack_watermark(workspace, conversation, ts);
    }

    fn clear_watermark(&self, workspace: &str, conversation: &str) {
        let Some(slack) = self.0.upgrade() else { return };
        slack.clear_slack_watermark(workspace, conversation);
    }

    fn conversation_gone(&self, workspace: &str, conversation: &str) -> bool {
        let Some(slack) = self.0.upgrade() else { return false };
        slack
            .slack_gone_conversations
            .lock()
            .contains(&(workspace.to_owned(), conversation.to_owned()))
    }

    fn set_conversation_gone(&self, workspace: &str, conversation: &str, gone: bool) {
        let Some(slack) = self.0.upgrade() else { return };
        let key = (workspace.to_owned(), conversation.to_owned());
        let mut set = slack.slack_gone_conversations.lock();
        if gone {
            set.insert(key);
        } else {
            set.remove(&key);
        }
    }

    fn retain_conversation_gone(&self, workspace: &str, watched: &HashSet<String>) {
        let Some(slack) = self.0.upgrade() else { return };
        slack.slack_gone_conversations.lock().retain(|(held_workspace, conversation)| {
            held_workspace != workspace || watched.contains(conversation)
        });
    }

    fn followed_threads(&self, workspace: &str, conversation: &str) -> Vec<SlackFollowedThread> {
        let Some(slack) = self.0.upgrade() else { return Vec::new() };
        slack.slack_followed_threads(workspace, conversation)
    }

    fn followed_conversations(&self, workspace: &str) -> Vec<String> {
        let Some(slack) = self.0.upgrade() else { return Vec::new() };
        slack.slack_followed_conversations(workspace)
    }

    fn sweep_resume(&self, workspace: &str, scope: &str) -> Result<Option<String>, String> {
        let slack = self.0.upgrade().ok_or("the slack subsystem is gone")?;
        slack.store.sweep_resume(workspace, scope)
    }

    fn set_sweep_resume(
        &self,
        workspace: &str,
        scope: &str,
        conversation: Option<&str>,
    ) -> Result<(), String> {
        let Some(slack) = self.0.upgrade() else { return Ok(()) };
        slack.store.set_sweep_resume(workspace, scope, conversation)
    }

    fn thread_resume(&self, workspace: &str, scope: &str) -> Result<Option<String>, String> {
        let slack = self.0.upgrade().ok_or("the slack subsystem is gone")?;
        slack.store.thread_resume(workspace, scope)
    }

    fn set_thread_resume(
        &self,
        workspace: &str,
        scope: &str,
        position: Option<&str>,
    ) -> Result<(), String> {
        let Some(slack) = self.0.upgrade() else { return Ok(()) };
        slack.store.set_thread_resume(workspace, scope, position)
    }

    fn sweep_instant(&self, workspace: &str, scope: &str) -> Result<Option<String>, String> {
        let slack = self.0.upgrade().ok_or("the slack subsystem is gone")?;
        slack.store.sweep_instant(workspace, scope)
    }

    fn set_sweep_instant(&self, workspace: &str, scope: &str, instant: &str) -> Result<(), String> {
        let Some(slack) = self.0.upgrade() else { return Ok(()) };
        slack.store.set_sweep_instant(workspace, scope, instant)
    }

    fn history_resume(
        &self,
        workspace: &str,
        conversation: &str,
    ) -> Result<Option<String>, String> {
        let slack = self.0.upgrade().ok_or("the slack subsystem is gone")?;
        slack.store.history_resume(workspace, conversation)
    }

    fn set_history_resume(
        &self,
        workspace: &str,
        conversation: &str,
        cursor: Option<&str>,
    ) -> Result<(), String> {
        let Some(slack) = self.0.upgrade() else { return Ok(()) };
        slack.store.set_history_resume(workspace, conversation, cursor)
    }

    fn reply_resume(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
    ) -> Result<Option<String>, String> {
        let slack = self.0.upgrade().ok_or("the slack subsystem is gone")?;
        slack.store.reply_resume(workspace, conversation, parent_ts)
    }

    fn set_reply_resume(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
        cursor: Option<&str>,
        generation: u64,
    ) -> Result<(), String> {
        let Some(slack) = self.0.upgrade() else { return Ok(()) };
        slack.store.set_reply_resume(workspace, conversation, parent_ts, cursor, generation)
    }

    fn note_thread_walk_stalled(&self, workspace: &str, scope: &str) -> usize {
        let Some(slack) = self.0.upgrade() else { return 0 };
        slack.note_thread_walk_stalled(workspace, scope)
    }

    fn reset_thread_walk_stalled(&self, workspace: &str, scope: &str) {
        let Some(slack) = self.0.upgrade() else { return };
        slack.reset_thread_walk_stalled(workspace, scope);
    }

    fn mention_delivered(&self, workspace: &str) -> HashSet<(String, String)> {
        let Some(slack) = self.0.upgrade() else { return HashSet::new() };
        slack.slack_mention_delivered(workspace)
    }

    fn mark_mentions_delivered(&self, workspace: &str, hits: &[(String, String)]) {
        let Some(slack) = self.0.upgrade() else { return };
        slack.mark_slack_mentions_delivered(workspace, hits);
    }

    async fn list_conversations_cached(
        &self,
        api: &dyn SlackApi,
        workspace: &str,
    ) -> Result<ConversationWalk, Box<WalkFailure>> {
        let slack = self.0.upgrade().ok_or_else(|| {
            Box::new(WalkFailure {
                error: SlackError::Transport {
                    method: "users.conversations".to_owned(),
                    detail: "the slack subsystem is gone".to_owned(),
                },
                conversations: Vec::new(),
                pages: 0,
                resume: None,
                // Nothing reached Slack: the meter charges neither pages
                // nor an attempt.
                attempted: false,
            })
        })?;
        slack.list_conversations_cached(api, workspace).await
    }

    fn list_conversations_live(&self, workspace: &str) -> Option<ConversationWalk> {
        self.0.upgrade().and_then(|slack| slack.list_conversations_live(workspace))
    }

    fn conversation_class(&self, workspace: &str, conversation: &str) -> Option<SlackConversation> {
        self.0.upgrade().and_then(|slack| slack.conversation_class(workspace, conversation))
    }

    fn remember_conversation_class(&self, workspace: &str, conversation: SlackConversation) {
        if let Some(slack) = self.0.upgrade() {
            slack.remember_conversation_class(workspace, conversation);
        }
    }

    fn class_lookup_failed_recently(&self, workspace: &str, conversation: &str) -> bool {
        self.0
            .upgrade()
            .is_some_and(|slack| slack.class_lookup_failed_recently(workspace, conversation))
    }

    fn remember_class_lookup_failure(&self, workspace: &str, conversation: &str) {
        if let Some(slack) = self.0.upgrade() {
            slack.remember_class_lookup_failure(workspace, conversation);
        }
    }

    fn thread_watermark(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
    ) -> Result<Option<String>, String> {
        let slack = self.0.upgrade().ok_or("the slack subsystem is gone")?;
        slack.slack_thread_watermark(workspace, conversation, parent_ts)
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
        let Some(slack) = self.0.upgrade() else { return };
        slack.set_slack_thread_watermark(
            workspace,
            conversation,
            parent_ts,
            ts,
            generation,
            destinations,
        );
    }

    fn thread_generation(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
    ) -> Result<Option<u64>, String> {
        let slack = self.0.upgrade().ok_or("the slack subsystem is gone")?;
        slack.slack_thread_generation(workspace, conversation, parent_ts)
    }

    fn unclassified_thread_age(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
    ) -> Option<Duration> {
        let slack = self.0.upgrade()?;
        slack.unclassified_thread_age(workspace, conversation, parent_ts)
    }

    fn mark_thread_participating(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
        generation: u64,
    ) {
        let Some(slack) = self.0.upgrade() else { return };
        slack.mark_slack_thread_participating(workspace, conversation, parent_ts, generation);
    }

    fn mark_thread_dm_class(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
        dm_class: bool,
    ) {
        let Some(slack) = self.0.upgrade() else { return };
        slack.mark_slack_thread_dm_class(workspace, conversation, parent_ts, dm_class);
    }

    fn thread_full_read_at(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
    ) -> Option<Instant> {
        let slack = self.0.upgrade()?;
        let key = (workspace.to_owned(), conversation.to_owned(), parent_ts.to_owned());
        let (held_generation, at) = *slack.slack_thread_full_reads.lock().get(&key)?;
        // **The stamp belongs to the row it was taken on.** A row pruned and
        // re-created under the same key starts its own clock. A store error
        // is not "no row": the stamp is withheld either way, but reading it
        // as no clock would defeat the whole-read backoff for every followed
        // thread, so it is reported.
        let row = match slack.store.thread(workspace, conversation, parent_ts) {
            Ok(row) => row,
            Err(error) => {
                report_thread_clock_read_failure(
                    &slack,
                    workspace,
                    conversation,
                    parent_ts,
                    &error,
                );
                return None;
            }
        };
        row.is_some_and(|record| record.generation == held_generation).then_some(at)
    }

    fn mark_thread_full_read(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
        at: Instant,
        generation: u64,
    ) {
        let Some(slack) = self.0.upgrade() else { return };
        // **The backoff belongs to the row the walk listed.** A stale walk
        // of a pruned row must not stamp a backoff on the row that replaced
        // it and suppress its first whole read. A store error is not "no
        // row": the clock is skipped either way, but the operator hears
        // about it once per process.
        let row = match slack.store.thread(workspace, conversation, parent_ts) {
            Ok(row) => row,
            Err(error) => {
                report_thread_clock_read_failure(
                    &slack,
                    workspace,
                    conversation,
                    parent_ts,
                    &error,
                );
                return;
            }
        };
        if row.is_some_and(|record| record.generation == generation) {
            let key = (workspace.to_owned(), conversation.to_owned(), parent_ts.to_owned());
            // **A later generation's stamp is the re-created row's**: the
            // follow that re-created it between this read and here owns the
            // entry, and this walk's stamp would suppress its first whole
            // read.
            let mut reads = slack.slack_thread_full_reads.lock();
            if reads.get(&key).is_none_or(|(held, _)| *held <= generation) {
                reads.insert(key, (generation, at));
            }
        }
    }

    fn thread_first_walk(&self, workspace: &str, conversation: &str, parent_ts: &str) -> bool {
        let Some(slack) = self.0.upgrade() else { return false };
        let key = (workspace.to_owned(), conversation.to_owned(), parent_ts.to_owned());
        let Some(held_generation) = slack.slack_thread_first_walks.lock().get(&key).copied() else {
            return false;
        };
        // A failing store read answers false, which judges the thread a tail
        // read - and nothing would ever say why, so it is reported.
        let row = match slack.store.thread(workspace, conversation, parent_ts) {
            Ok(row) => row,
            Err(error) => {
                report_thread_clock_read_failure(
                    &slack,
                    workspace,
                    conversation,
                    parent_ts,
                    &error,
                );
                return false;
            }
        };
        row.is_some_and(|record| record.generation == held_generation)
    }

    fn clear_thread_first_walk(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
        generation: u64,
    ) {
        let Some(slack) = self.0.upgrade() else { return };
        // A re-created row's first walk is its own; a stale walk must not
        // clear the marker the follow just set.
        let row = match slack.store.thread(workspace, conversation, parent_ts) {
            Ok(row) => row,
            Err(error) => {
                report_thread_clock_read_failure(
                    &slack,
                    workspace,
                    conversation,
                    parent_ts,
                    &error,
                );
                return;
            }
        };
        if row.is_some_and(|record| record.generation == generation) {
            // **The compare and the removal are one lock.** A follow that
            // re-created the row and set its own mark between the read and
            // here leaves a value that is not this walk's; removing the key
            // unconditionally would delete the new row's mark.
            let key = (workspace.to_owned(), conversation.to_owned(), parent_ts.to_owned());
            let mut marks = slack.slack_thread_first_walks.lock();
            if marks.get(&key).copied() == Some(generation) {
                marks.remove(&key);
            }
        }
    }

    fn thread_edit_watermark(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
    ) -> Option<String> {
        let slack = self.0.upgrade()?;
        slack.slack_thread_edit_watermark(workspace, conversation, parent_ts)
    }

    fn set_thread_edit_watermark(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
        ts: &str,
        generation: u64,
    ) {
        let Some(slack) = self.0.upgrade() else { return };
        slack.set_slack_thread_edit_watermark(workspace, conversation, parent_ts, ts, generation);
    }

    fn thread_delivery(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
        owner: &SlackThreadOwner,
    ) -> Option<String> {
        let slack = self.0.upgrade()?;
        slack.slack_thread_delivery(workspace, conversation, parent_ts, owner)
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
        let Some(slack) = self.0.upgrade() else { return };
        slack.set_slack_thread_delivery(workspace, conversation, parent_ts, owner, ts, generation);
    }

    fn first_author_failure(&self, workspace: &str, user: &str) -> bool {
        let Some(slack) = self.0.upgrade() else { return true };
        slack.first_author_failure(workspace, user)
    }

    fn first_draft_user_failure(&self, workspace: &str, user: &str) -> bool {
        let Some(slack) = self.0.upgrade() else { return true };
        slack.first_draft_user_failure(workspace, user)
    }

    fn first_sweep_mark_failure(&self, workspace: &str, scope: &str, kind: &str) -> bool {
        let Some(slack) = self.0.upgrade() else { return true };
        slack.first_sweep_mark_failure(workspace, scope, kind)
    }

    fn follow_thread_anchored(
        &self,
        workspace: &str,
        conversation: &str,
        parent_ts: &str,
        anchor: ThreadOwnerAnchor,
        since: &str,
    ) {
        let Some(slack) = self.0.upgrade() else { return };
        slack.follow_slack_thread(workspace, conversation, parent_ts, &anchor, since);
        // **A followed row is work, and work starts its pump.** The pump-side
        // writer runs beside the stop/start handshake, so a stop that judged
        // the workspace idle between this row's write and here must not
        // leave it with no pump: start re-checks under the registry lock and
        // is a no-op when a pump already runs, the same way `join_slack_thread`
        // covers the seat's own join.
        slack.start_slack_subsystem();
    }

    fn set_connected(&self, workspace: &str, connected: bool) {
        let Some(slack) = self.0.upgrade() else { return };
        slack.slack_connected.lock().insert(workspace.to_owned(), connected);
    }

    fn set_connected_if_current(&self, workspace: &str, generation: u64, connected: bool) {
        let Some(slack) = self.0.upgrade() else { return };
        // **Liveness belongs to a pump instance, not to a label.** The pump
        // map is the registry: the write lands only while the entry still
        // holds this generation, and a stop removes the entry under this
        // same lock. A stopping pump's in-flight pass therefore cannot draw
        // the workspace connected again.
        let pumps = slack.slack_subsystem.lock();
        if pumps.get(workspace).is_some_and(|pump| pump.generation == generation) {
            slack.slack_connected.lock().insert(workspace.to_owned(), connected);
        }
    }

    fn name_conversation(&self, workspace: &str, conversation: &str, name: &str) {
        let Some(slack) = self.0.upgrade() else { return };
        slack.name_slack_conversation(workspace, conversation, name);
    }

    fn auto_subscribe(&self, workspace: &str, message: &SlackMessage) -> bool {
        let Some(slack) = self.0.upgrade() else { return false };
        let added = slack.auto_subscribe_slack_conversation(
            workspace,
            &message.conversation,
            &message.ts,
            Some(&message.conversation_label),
        );
        if added {
            // **A new subscription is work, and work starts its pump.** A
            // stop that judged the workspace idle between this add and here
            // must not leave the subscription with no pump; start re-checks
            // under the registry lock.
            slack.start_slack_subsystem();
        }
        added
    }

    fn own_post_by(
        &self,
        workspace: &str,
        conversation: &str,
        ts: &str,
        owner: &SlackThreadOwner,
    ) -> bool {
        self.0
            .upgrade()
            .is_some_and(|slack| slack.slack_own_post_by(workspace, conversation, ts, Some(owner)))
    }

    fn own_post_any(&self, workspace: &str, conversation: &str, ts: &str) -> bool {
        self.0.upgrade().is_some_and(|slack| slack.slack_own_post_any(workspace, conversation, ts))
    }

    fn post_in_flight(&self, workspace: &str, conversation: &str) -> Option<Duration> {
        self.0.upgrade().and_then(|slack| slack.slack_post_in_flight(workspace, conversation))
    }

    fn deliver(
        &self,
        project: &str,
        team_role: Option<&str>,
        messages: &[SlackMessage],
        class: crate::slack::DeliveryClass,
        corrections: &[crate::slack::SlackEditCorrection],
    ) -> crate::slack::SlackDelivery {
        let Some(slack) = self.0.upgrade() else {
            return crate::slack::SlackDelivery::Failed;
        };
        // Direct, not via the command bus: the pump needs the delivery's
        // own outcome, and a bus round-trip reports only that the command
        // was accepted - a mid-delivery failure would read as success and
        // advance the cursor past an undelivered message.
        slack.emit.deliver(project, team_role, messages, class, corrections)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slack::{
        MENTION_OVERLAP, MENTION_POLL_SECONDS, MessagePage, PostedMessage, SearchPage,
        SlackBookmark, SlackFile, SlackPin, SlackUser, SweepScope, sweep_scope,
    };
    use forge_primitives::slack::DEFAULT_POLL_SECONDS;
    use std::collections::BTreeSet;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use forge_primitives::slack::{
        DEFAULT_STALE_AFTER_HOURS, DEFAULT_THREAD_IDLE_DAYS, SlackDraftOperation,
        SlackSubscriptionTarget, SlackWatchMode,
    };

    fn cfg(workspace: &str, token: &str) -> SlackConfig {
        SlackConfig {
            workspace: workspace.to_owned(),
            token: token.to_owned(),
            app_token: None,
            poll_seconds: 30,
            dm_poll_seconds: 150,
            thread_idle_days: 14,
            stale_after_hours: 24,
        }
    }

    fn sub_for(project: &str, team_role: Option<&str>) -> SlackSubscription {
        SlackSubscription {
            id: Uuid::new_v4(),
            workspace: "acme".to_owned(),
            project: project.to_owned(),
            team_role: team_role.map(str::to_owned),
            target: SlackSubscriptionTarget::DirectMessages,
            created_at: SystemTime::UNIX_EPOCH,
        }
    }

    fn sub_for_conversation(project: &str, team_role: Option<&str>, id: &str) -> SlackSubscription {
        let mut sub = sub_for(project, team_role);
        sub.target = SlackSubscriptionTarget::Conversation {
            id: id.to_owned(),
            name: None,
            mode: SlackWatchMode::All,
        };
        sub
    }

    fn sub_mentions_for(project: &str, team_role: Option<&str>) -> SlackSubscription {
        let mut sub = sub_for(project, team_role);
        sub.target = SlackSubscriptionTarget::Mentions;
        sub
    }

    fn owner(project: &str, team_role: Option<&str>) -> SlackThreadOwner {
        SlackThreadOwner { project: project.to_owned(), team_role: team_role.map(str::to_owned) }
    }

    /// The subscription-less legacy anchor a fixture follows with when only
    /// the owner matters: the alive-owner rule governs it.
    fn legacy_anchor(owner: SlackThreadOwner) -> ThreadOwnerAnchor {
        ThreadOwnerAnchor::legacy(owner)
    }

    fn anchor(project: &str, team_role: Option<&str>) -> ThreadOwnerAnchor {
        legacy_anchor(owner(project, team_role))
    }

    /// One conversation as a directory walk returns it.
    fn listing(id: &str) -> SlackConversation {
        SlackConversation {
            id: id.to_owned(),
            name: Some(id.to_lowercase()),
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

    /// A sink for a test that asserts what a warn line carries.
    #[derive(Clone, Default)]
    struct LogCapture(std::sync::Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for LogCapture {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().extend_from_slice(buf);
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

    fn draft(workspace: &str, conversation: &str) -> SlackDraft {
        SlackDraft {
            id: Uuid::new_v4(),
            workspace: workspace.to_owned(),
            conversation: conversation.to_owned(),
            conversation_label: conversation.to_owned(),
            thread_ts: None,
            text: "hello".to_owned(),
            operation: SlackDraftOperation::Post,
            thread: None,
            tagged: Vec::new(),
        }
    }

    fn answered(approved: bool) -> DraftResolution {
        DraftResolution::Answered(if approved {
            SlackDraftAnswer::Approve
        } else {
            SlackDraftAnswer::Decline
        })
    }

    fn sent_back(note: &str) -> DraftResolution {
        DraftResolution::Answered(SlackDraftAnswer::SendBack { note: note.to_owned() })
    }

    /// A ts shaped like Slack's and set to now, because a followed thread
    /// starts at a parent that was just delivered - an epoch-era fixture
    /// would read as idle and be dropped.
    fn recent_ts() -> String {
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).expect("past the epoch");
        format!("{}.{:06}", now.as_secs(), now.subsec_micros())
    }

    fn now_secs() -> u64 {
        SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).expect("past the epoch").as_secs()
    }

    fn message(conversation: &str, ts: &str) -> SlackMessage {
        SlackMessage {
            workspace: "acme".to_owned(),
            conversation: conversation.to_owned(),
            conversation_label: conversation.to_owned(),
            ts: ts.to_owned(),
            thread_ts: None,
            user: Some("U9".to_owned()),
            author: None,
            text: "hello".to_owned(),
            parent_user_id: None,
            latest_reply: None,
            edited: None,
            files: Vec::new(),
            deleted: false,
            reaction: None,
        }
    }

    fn caller() -> SessionSlot {
        SessionSlot::orchestrator("TestOrg", "forge")
    }

    /// One interleaved follow: the thread row it lands on and the owner it
    /// adds, keyed the way the store keys rows.
    type RacingFollow = ((String, String, String), SlackThreadOwner);

    /// The durable store, in memory: the same shape as the redb one, so the
    /// subsystem's policy is what these tests exercise and a host's own
    /// store keeps the schema.
    /// A Slack API that answers the directory walk and nothing else, so the
    /// cache test pays no other call.
    #[derive(Default)]
    struct CountingApi {
        calls: std::sync::atomic::AtomicUsize,
        /// How long a listing walk takes, so a witness can make two callers
        /// overlap on the single-flight lock.
        delay: std::sync::Mutex<Option<Duration>>,
        /// The listing the walk answers with.
        listed: std::sync::Mutex<Vec<SlackConversation>>,
        /// Scripted bounded slices, handed out in order so a test can drive
        /// the resume of a walk that ran out of budget. Empty is the one
        /// whole-list walk the other tests want.
        walks: std::sync::Mutex<std::collections::VecDeque<ConversationWalk>>,
        /// Scripted failures, handed out in order before `walks`: a walk that
        /// died on a page, carrying the pages it kept.
        walk_failures: std::sync::Mutex<std::collections::VecDeque<Box<WalkFailure>>>,
        /// The `start` cursor of every walk call, in order.
        starts: std::sync::Mutex<Vec<Option<String>>>,
        /// Blocks `users.info` when set, so a test can narrow a watch while
        /// the event path is inside its author lookup.
        user_info_gate: std::sync::Mutex<Option<Arc<tokio::sync::Semaphore>>>,
        /// Set once `users.info` has entered the gate.
        user_info_entered: AtomicBool,
    }

    impl CountingApi {
        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }

        fn starts(&self) -> Vec<Option<String>> {
            self.starts.lock().expect("lock").clone()
        }
    }

    #[async_trait::async_trait]
    impl SlackApi for CountingApi {
        async fn auth_test(&self) -> Result<AuthTest, SlackError> {
            unreachable!("the cache test never authenticates")
        }

        async fn list_conversations(&self) -> Result<(Vec<SlackConversation>, usize), SlackError> {
            let delay = *self.delay.lock().expect("lock");
            if let Some(delay) = delay {
                tokio::time::sleep(delay).await;
            }
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok((self.listed.lock().expect("lock").clone(), 1))
        }

        async fn walk_conversations(
            &self,
            start: Option<&str>,
            _budget: Duration,
        ) -> Result<ConversationWalk, Box<WalkFailure>> {
            self.starts.lock().expect("lock").push(start.map(str::to_owned));
            if let Some(failure) = self.walk_failures.lock().expect("lock").pop_front() {
                return Err(failure);
            }
            if let Some(slice) = self.walks.lock().expect("lock").pop_front() {
                return Ok(slice);
            }
            let delay = *self.delay.lock().expect("lock");
            if let Some(delay) = delay {
                tokio::time::sleep(delay).await;
            }
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(ConversationWalk {
                conversations: self.listed.lock().expect("lock").clone(),
                pages: 1,
                resume: None,
                stop: WalkStop::Complete,
            })
        }

        async fn history(
            &self,
            _channel: &str,
            _oldest: Option<&str>,
            _newest: Option<&str>,
            _limit: u32,
            _cursor: Option<&str>,
        ) -> Result<MessagePage, SlackError> {
            unreachable!("the cache test never reads history")
        }

        async fn replies(
            &self,
            _channel: &str,
            _ts: &str,
            _oldest: Option<&str>,
            _limit: u32,
            _cursor: Option<&str>,
        ) -> Result<MessagePage, SlackError> {
            unreachable!("the cache test never reads replies")
        }

        async fn post_message(
            &self,
            _channel: &str,
            _text: &str,
            _thread_ts: Option<&str>,
        ) -> Result<PostedMessage, SlackError> {
            unreachable!("the cache test never posts")
        }

        async fn update_message(
            &self,
            _channel: &str,
            _ts: &str,
            _text: &str,
        ) -> Result<(), SlackError> {
            unreachable!("the cache test never edits")
        }

        async fn delete_message(&self, _channel: &str, _ts: &str) -> Result<(), SlackError> {
            unreachable!("the cache test never deletes")
        }

        async fn set_reaction(
            &self,
            _channel: &str,
            _ts: &str,
            _name: &str,
            _add: bool,
        ) -> Result<(), SlackError> {
            unreachable!("the cache test never reacts")
        }

        async fn get_bytes(&self, _url: &str) -> Result<Vec<u8>, SlackError> {
            unreachable!("the cache test never downloads")
        }

        async fn post_bytes(&self, _url: &str, _body: Vec<u8>) -> Result<(), SlackError> {
            unreachable!("the cache test never uploads")
        }

        async fn file_info(&self, _id: &str) -> Result<SlackFile, SlackError> {
            unreachable!("the cache test never reads a file")
        }

        async fn get_upload_url(
            &self,
            _name: &str,
            _length: usize,
        ) -> Result<(String, String), SlackError> {
            unreachable!("the cache test never asks for an upload url")
        }

        async fn complete_upload(
            &self,
            _file_id: &str,
            _channel: &str,
            _thread_ts: Option<&str>,
        ) -> Result<Vec<SlackFile>, SlackError> {
            unreachable!("the cache test never completes an upload")
        }

        async fn search_messages(
            &self,
            _query: &str,
            _count: u32,
            _cursor: Option<&str>,
        ) -> Result<SearchPage, SlackError> {
            unreachable!("the cache test never searches")
        }

        async fn user_info(&self, _user: &str) -> Result<SlackUser, SlackError> {
            let gate = self.user_info_gate.lock().expect("lock").clone();
            let Some(gate) = gate else { unreachable!("the cache test never looks a user up") };
            self.user_info_entered.store(true, Ordering::SeqCst);
            let _permit = gate.acquire().await.expect("the test keeps the gate open");
            Err(SlackError::Api {
                method: "users.info".to_owned(),
                error: "user_not_found".to_owned(),
                needed: None,
            })
        }

        async fn list_users(&self) -> Result<Vec<SlackUser>, SlackError> {
            unreachable!("the cache test never lists users")
        }

        async fn pins(&self, _channel: &str) -> Result<Vec<SlackPin>, SlackError> {
            unreachable!("the cache test never reads pins")
        }

        async fn bookmarks(&self, _channel: &str) -> Result<Vec<SlackBookmark>, SlackError> {
            unreachable!("the cache test never reads bookmarks")
        }
    }

    #[derive(Default)]
    struct TestStore {
        inner: Mutex<TestStoreInner>,
        /// Widens the per-call read into a window a concurrent write can land
        /// in, so `concurrent_followers_keep_every_owner` can tell the
        /// guarded read-modify-write from the two-call pair it replaced.
        slow_read: AtomicBool,
        /// Removes every stored subscription the next time the per-call read
        /// is used, and records that it did: the old name heal read the
        /// durable ids there and then wrote back, so an unsubscribe landing
        /// between the two was invisible to it.
        remove_on_next_list: AtomicBool,
        removed_on_list: AtomicBool,
        /// How many times the durable listing was taken, so a witness can
        /// pin that the guarded shape never takes it.
        list_calls: AtomicUsize,
        /// Adds an owner to one thread after a workspace-wide listing has
        /// cloned its rows: the follow lands between a prune's listing and
        /// its per-row work.
        follow_during_list: Mutex<Option<RacingFollow>>,
        /// Adds an owner to one thread at the per-row read `follow_at_read`
        /// names: before a guarded update's clone, so its closure keeps the
        /// owner, or after a plain read's clone, so the whole-record write
        /// that follows loses it.
        follow_during_thread: Mutex<Option<RacingFollow>>,
        /// Which per-row read (1-based) the armed follow lands on. A witness
        /// arms this on the read it means, rather than the first read a
        /// seed happens to make.
        follow_at_read: AtomicUsize,
        /// Per-row reads taken, so the follow can be armed by number.
        thread_reads: AtomicUsize,
        /// Thread writes attempted, so a witness can pin that a read path
        /// wrote nothing at all.
        thread_writes: AtomicUsize,
        /// Fails every thread write while leaving reads working: a witness
        /// for what a failed seed write still answers.
        fail_thread_writes: AtomicBool,
        /// Fails every per-row thread read, so the read-side clock error
        /// arms can be driven: a store that cannot answer must read as no
        /// clock, named once per process.
        fail_thread_reads: AtomicBool,
        /// Holds the next thread update open inside the store's own lock, so
        /// a witness can prove a concurrent subscription read does not wait
        /// on a subscription guard spanning the write (#3289).
        block_thread_update: Mutex<Option<BlockingThreadUpdate>>,
        /// Fires at the top of the next watermark drop, so a witness can
        /// prove the unsubscribe cleanup's check-and-drop is one critical
        /// section under the subscription guard (#3289).
        before_remove_watermark: Mutex<Option<Box<dyn FnMut() + Send>>>,
        /// Fires at the top of the next anchor rewrite, so a witness can
        /// prove the watch-change rewrite runs under the subscription guard
        /// (#3290).
        before_anchor_rewrite: Mutex<Option<Box<dyn FnMut() + Send>>>,
        /// Fails every thread-delivery read, so the host's error arm is
        /// exercised: a store that cannot answer must read as "not
        /// delivered", once per process.
        fail_thread_delivery_reads: AtomicBool,
        /// Fails every mention-set read, so the warn-once arm can be pinned.
        fail_mention_reads: AtomicBool,
        /// Fails the workspace-wide thread listing, so the prune warn's
        /// error cause can be pinned.
        fail_thread_listing: AtomicBool,
        /// Fails the anchor rewrite after this many removals (0 = never), so
        /// a mid-pass store error can be driven after earlier rows already
        /// went: the caller must settle what came back before it logs.
        fail_rewrite_after_removals: AtomicUsize,
        /// Runs at the start of the next guarded update, before its clone: a
        /// concurrent change that lands while the seed is being stored.
        before_thread_update: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    }

    /// One armed block for [`TestStore::block_thread_update`]: `entered`
    /// fires once the update is inside the store's own lock, and the update
    /// proceeds when `release` fires or disconnects. Standing in for a redb
    /// commit under disk pressure.
    struct BlockingThreadUpdate {
        entered: std::sync::mpsc::Sender<()>,
        release: std::sync::mpsc::Receiver<()>,
    }

    #[derive(Default)]
    struct TestStoreInner {
        available: bool,
        subscriptions: Vec<SlackSubscription>,
        watermarks: BTreeSet<(String, String, String)>,
        threads: std::collections::BTreeMap<(String, String, String), SlackThreadRecord>,
        /// The outbound ledger, keyed `(workspace, conversation, ts)`. The
        /// value is the session that recorded it; `None` is a row written
        /// without an owner, which refuses every session - the shape the
        /// durable store's old rows take.
        own_posts: std::collections::BTreeMap<(String, String, String), Option<SlackThreadOwner>>,
        /// The per-scope resume marks, keyed `(workspace, scope, kind)`.
        sweep_marks: std::collections::BTreeMap<(String, String, String), String>,
        /// Per-destination reply high-waters, keyed
        /// `(workspace, conversation, parent, project, role)`.
        thread_deliveries:
            std::collections::BTreeMap<(String, String, String, String, String), String>,
        /// Mention hits already handed over, keyed `(workspace, conversation,
        /// ts)`.
        mention_delivered: std::collections::BTreeSet<(String, String, String)>,
    }

    impl TestStore {
        fn present() -> Self {
            Self {
                inner: Mutex::new(TestStoreInner { available: true, ..Default::default() }),
                ..Default::default()
            }
        }

        fn absent() -> Self {
            Self::default()
        }

        fn subscriptions(&self) -> Vec<SlackSubscription> {
            self.inner.lock().subscriptions.clone()
        }

        fn watermark(&self, workspace: &str, conversation: &str) -> Option<String> {
            self.inner
                .lock()
                .watermarks
                .iter()
                .find(|(w, c, _)| w == workspace && c == conversation)
                .map(|(_, _, ts)| ts.clone())
        }

        fn thread(
            &self,
            workspace: &str,
            conversation: &str,
            parent_ts: &str,
        ) -> Option<SlackThreadRecord> {
            self.inner
                .lock()
                .threads
                .get(&(workspace.to_owned(), conversation.to_owned(), parent_ts.to_owned()))
                .cloned()
        }

        /// Apply the pending interleaved follow, if it names this workspace:
        /// the store gains an owner the caller's copy does not carry.
        fn inject_follow(&self, inner: &mut TestStoreInner, workspace: &str) {
            let Some(((w, conversation, parent), owner)) = self.follow_during_thread.lock().take()
            else {
                return;
            };
            if w != workspace {
                return;
            }
            if let Some(record) = inner.threads.get_mut(&(w, conversation, parent)) {
                // A follow lands as an anchor, the way the real host's does;
                // the row's owners follow from it.
                record.add_anchor(ThreadOwnerAnchor::legacy(owner));
            }
        }

        /// Count this per-row read and answer whether the armed follow lands
        /// on it. The caller picks the side of its clone: a guarded update
        /// injects before the clone so its closure sees the owner, a plain
        /// read injects after so the caller's copy does not carry it.
        fn follow_now(&self) -> bool {
            let read = self.thread_reads.fetch_add(1, Ordering::SeqCst) + 1;
            self.follow_at_read.load(Ordering::SeqCst) == read
        }
    }

    impl SlackStore for TestStore {
        fn available(&self) -> bool {
            self.inner.lock().available
        }

        fn insert_subscription(&self, subscription: &SlackSubscription) -> Result<(), String> {
            let mut inner = self.inner.lock();
            // A run with no store refuses every write, the port's own
            // default: the fake has to do the same or the no-store test
            // writes durably while claiming it does not.
            if !inner.available {
                return Ok(());
            }
            inner.subscriptions.retain(|sub| sub.id != subscription.id);
            inner.subscriptions.push(subscription.clone());
            Ok(())
        }

        fn list_subscriptions(&self) -> Result<Vec<SlackSubscription>, String> {
            self.list_calls.fetch_add(1, Ordering::SeqCst);
            let mut inner = self.inner.lock();
            let rows = inner.subscriptions.clone();
            if self.remove_on_next_list.swap(false, Ordering::SeqCst) {
                inner.subscriptions.clear();
                self.removed_on_list.store(true, Ordering::SeqCst);
            }
            Ok(rows)
        }

        fn remove_subscription(&self, id: Uuid) -> Result<bool, String> {
            let mut inner = self.inner.lock();
            if !inner.available {
                return Ok(false);
            }
            let before = inner.subscriptions.len();
            inner.subscriptions.retain(|sub| sub.id != id);
            Ok(inner.subscriptions.len() != before)
        }

        fn update_subscription(
            &self,
            id: Uuid,
            update: &mut dyn FnMut(&mut SlackSubscription),
        ) -> Result<bool, String> {
            let mut inner = self.inner.lock();
            if !inner.available {
                return Ok(false);
            }
            let Some(subscription) = inner.subscriptions.iter_mut().find(|sub| sub.id == id) else {
                return Ok(false);
            };
            update(subscription);
            Ok(true)
        }

        fn watermark(&self, workspace: &str, conversation: &str) -> Result<Option<String>, String> {
            Ok(self.watermark(workspace, conversation))
        }

        fn set_watermark(
            &self,
            workspace: &str,
            conversation: &str,
            ts: &str,
        ) -> Result<(), String> {
            let mut inner = self.inner.lock();
            if !inner.available {
                return Ok(());
            }
            inner.watermarks.retain(|(w, c, _)| !(w == workspace && c == conversation));
            inner.watermarks.insert((workspace.to_owned(), conversation.to_owned(), ts.to_owned()));
            Ok(())
        }

        fn remove_watermark(&self, workspace: &str, conversation: &str) -> Result<bool, String> {
            if let Some(mut probe) = self.before_remove_watermark.lock().take() {
                probe();
            }
            let mut inner = self.inner.lock();
            if !inner.available {
                return Ok(false);
            }
            let before = inner.watermarks.len();
            inner.watermarks.retain(|(w, c, _)| !(w == workspace && c == conversation));
            Ok(inner.watermarks.len() != before)
        }

        fn watermark_conversations(&self, workspace: &str) -> Result<Vec<String>, String> {
            Ok(self
                .inner
                .lock()
                .watermarks
                .iter()
                .filter(|(w, _, _)| w == workspace)
                .map(|(_, c, _)| c.clone())
                .collect())
        }

        fn thread(
            &self,
            workspace: &str,
            conversation: &str,
            parent_ts: &str,
        ) -> Result<Option<SlackThreadRecord>, String> {
            if self.fail_thread_reads.load(Ordering::SeqCst) {
                return Err("the thread read failed".to_owned());
            }
            let row = self.thread(workspace, conversation, parent_ts);
            // The follow lands after the read cloned its row: the stale copy
            // a two-call shape writes back does not carry it.
            if self.follow_now() {
                self.inject_follow(&mut self.inner.lock(), workspace);
            }
            if self.slow_read.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(row)
        }

        fn set_thread(
            &self,
            workspace: &str,
            conversation: &str,
            parent_ts: &str,
            record: &SlackThreadRecord,
        ) -> Result<(), String> {
            let mut inner = self.inner.lock();
            if !inner.available {
                return Ok(());
            }
            self.thread_writes.fetch_add(1, Ordering::SeqCst);
            if self.fail_thread_writes.load(Ordering::SeqCst) {
                return Err("the thread write failed".to_owned());
            }
            inner.threads.insert(
                (workspace.to_owned(), conversation.to_owned(), parent_ts.to_owned()),
                record.clone(),
            );
            Ok(())
        }

        fn update_thread(
            &self,
            workspace: &str,
            conversation: &str,
            parent_ts: &str,
            update: &mut dyn FnMut(&mut Option<SlackThreadRecord>),
        ) -> Result<(Option<SlackThreadRecord>, bool), String> {
            if let Some(before) = self.before_thread_update.lock().take() {
                before();
            }
            let key = (workspace.to_owned(), conversation.to_owned(), parent_ts.to_owned());
            let mut inner = self.inner.lock();
            if !inner.available {
                return Ok((None, false));
            }
            if let Some(block) = self.block_thread_update.lock().take() {
                let _ = block.entered.send(());
                let _ = block.release.recv();
            }
            // A guarded update's read and write are one critical section, so
            // a follow that lands on this read is in the store before the
            // closure runs, and the closure keeps the owner.
            if self.follow_now() {
                self.inject_follow(&mut inner, workspace);
            }
            let before = inner.threads.get(&key).cloned();
            let mut record = before.clone();
            update(&mut record);
            // An unchanged row is not written, the real port's own rule: a
            // probe re-follows its newest page every minute and must not pay
            // a commit for an owner the row already holds.
            if record == before {
                return Ok((record, false));
            }
            self.thread_writes.fetch_add(1, Ordering::SeqCst);
            if self.fail_thread_writes.load(Ordering::SeqCst) {
                return Err("the thread write failed".to_owned());
            }
            if let Some(record) = record {
                inner.threads.insert(key, record.clone());
                Ok((Some(record), true))
            } else {
                inner.threads.remove(&key);
                Ok((None, true))
            }
        }

        fn threads_for(
            &self,
            workspace: &str,
            conversation: &str,
        ) -> Result<Vec<(String, SlackThreadRecord)>, String> {
            Ok(self
                .inner
                .lock()
                .threads
                .iter()
                .filter(|((w, c, _), _)| w == workspace && c == conversation)
                .map(|((_, _, parent), record)| (parent.clone(), record.clone()))
                .collect())
        }

        fn rewrite_thread_anchors(
            &self,
            workspace: &str,
            subscription: Uuid,
            from: Option<ThreadAnchorClass>,
            to: Option<ThreadAnchorClass>,
        ) -> ThreadAnchorRewrite {
            if let Some(mut probe) = self.before_anchor_rewrite.lock().take() {
                probe();
            }
            if self.fail_thread_listing.load(Ordering::SeqCst) {
                return ThreadAnchorRewrite {
                    removed: Vec::new(),
                    error: Some("the thread listing cannot be read".to_owned()),
                };
            }
            let mut inner = self.inner.lock();
            let keys: Vec<(String, String, String)> = inner
                .threads
                .keys()
                .filter(|(held_workspace, _, _)| held_workspace == workspace)
                .cloned()
                .collect();
            let fail_after = self.fail_rewrite_after_removals.load(Ordering::SeqCst);
            let mut removed = Vec::new();
            let mut error = None;
            for key in keys {
                let mut dropped = None;
                let empty = match inner.threads.get_mut(&key) {
                    Some(record) => {
                        let before = record.clone();
                        record.rewrite_anchors(subscription, from, to);
                        if *record != before {
                            dropped = Some(ThreadRowDrop {
                                conversation: key.1.clone(),
                                parent_ts: key.2.clone(),
                                generation: record.generation,
                                cursor: record.cursor.clone(),
                                participating: record.participating,
                            });
                        }
                        record.owners.is_empty() && record.participants.is_empty()
                    }
                    None => false,
                };
                if empty {
                    inner.threads.remove(&key);
                }
                if let Some(dropped) = dropped.filter(|_| empty) {
                    removed.push(dropped);
                    if fail_after != 0 && removed.len() == fail_after {
                        error = Some("the thread write failed".to_owned());
                        break;
                    }
                }
            }
            ThreadAnchorRewrite { removed, error }
        }

        fn threads_for_workspace(
            &self,
            workspace: &str,
        ) -> Result<Vec<(String, String, SlackThreadRecord)>, String> {
            if self.fail_thread_listing.load(Ordering::SeqCst) {
                return Err("the thread listing cannot be read".to_owned());
            }
            let follow = self.follow_during_list.lock().take();
            let mut inner = self.inner.lock();
            let rows: Vec<(String, String, SlackThreadRecord)> = inner
                .threads
                .iter()
                .filter(|((w, _, _), _)| w == workspace)
                .map(|((_, conversation, parent), record)| {
                    (conversation.clone(), parent.clone(), record.clone())
                })
                .collect();
            // The follow lands after the listing was cloned: the store gains
            // an owner the caller's copy does not carry, which is the
            // interleaving a per-row re-read survives and a stale write back
            // does not.
            if let Some(((w, conversation, parent), owner)) = follow
                && w == workspace
                && let Some(record) = inner.threads.get_mut(&(w, conversation, parent))
            {
                // A follow lands as an anchor, the way the real host's does.
                record.add_anchor(ThreadOwnerAnchor::legacy(owner));
            }
            Ok(rows)
        }

        fn remove_thread(
            &self,
            workspace: &str,
            conversation: &str,
            parent_ts: &str,
        ) -> Result<bool, String> {
            let mut inner = self.inner.lock();
            if !inner.available {
                return Ok(false);
            }
            inner.thread_deliveries.retain(|(w, c, p, _, _), _| {
                !(w == workspace && c == conversation && p == parent_ts)
            });
            Ok(inner
                .threads
                .remove(&(workspace.to_owned(), conversation.to_owned(), parent_ts.to_owned()))
                .is_some())
        }

        fn thread_delivery(
            &self,
            workspace: &str,
            conversation: &str,
            parent_ts: &str,
            owner: &SlackThreadOwner,
        ) -> Result<Option<String>, String> {
            if self.fail_thread_delivery_reads.load(Ordering::SeqCst) {
                return Err("the delivery read failed".to_owned());
            }
            Ok(self
                .inner
                .lock()
                .thread_deliveries
                .get(&(
                    workspace.to_owned(),
                    conversation.to_owned(),
                    parent_ts.to_owned(),
                    owner.project.clone(),
                    owner.team_role.clone().unwrap_or_default(),
                ))
                .cloned())
        }

        fn set_thread_delivery(
            &self,
            workspace: &str,
            conversation: &str,
            parent_ts: &str,
            owner: &SlackThreadOwner,
            ts: &str,
            generation: u64,
        ) -> Result<(), String> {
            let mut inner = self.inner.lock();
            if !inner.available {
                return Ok(());
            }
            let same_row = inner
                .threads
                .get(&(workspace.to_owned(), conversation.to_owned(), parent_ts.to_owned()))
                .is_some_and(|record| record.generation == generation);
            if !same_row {
                return Ok(());
            }
            let entry = inner
                .thread_deliveries
                .entry((
                    workspace.to_owned(),
                    conversation.to_owned(),
                    parent_ts.to_owned(),
                    owner.project.clone(),
                    owner.team_role.clone().unwrap_or_default(),
                ))
                .or_default();
            if ts > entry.as_str() {
                *entry = ts.to_owned();
            }
            Ok(())
        }

        fn mention_delivered(&self, workspace: &str) -> Result<Vec<(String, String)>, String> {
            if self.fail_mention_reads.load(Ordering::SeqCst) {
                return Err("the mention set cannot be read".to_owned());
            }
            Ok(self
                .inner
                .lock()
                .mention_delivered
                .iter()
                .filter(|(w, _, _)| w == workspace)
                .map(|(_, conversation, ts)| (conversation.clone(), ts.clone()))
                .collect())
        }

        fn mark_mentions_delivered(
            &self,
            workspace: &str,
            hits: &[(String, String)],
        ) -> Result<(), String> {
            let mut inner = self.inner.lock();
            if !inner.available {
                return Ok(());
            }
            for (conversation, ts) in hits {
                inner.mention_delivered.insert((
                    workspace.to_owned(),
                    conversation.clone(),
                    ts.clone(),
                ));
            }
            Ok(())
        }

        fn sweep_resume(&self, workspace: &str, scope: &str) -> Result<Option<String>, String> {
            Ok(self
                .inner
                .lock()
                .sweep_marks
                .get(&(workspace.to_owned(), scope.to_owned(), "conversation".to_owned()))
                .cloned())
        }

        fn set_sweep_resume(
            &self,
            workspace: &str,
            scope: &str,
            conversation: Option<&str>,
        ) -> Result<(), String> {
            let mut inner = self.inner.lock();
            let key = (workspace.to_owned(), scope.to_owned(), "conversation".to_owned());
            match conversation {
                Some(conversation) => {
                    inner.sweep_marks.insert(key, conversation.to_owned());
                }
                None => {
                    inner.sweep_marks.remove(&key);
                }
            }
            Ok(())
        }

        fn thread_resume(&self, workspace: &str, scope: &str) -> Result<Option<String>, String> {
            Ok(self
                .inner
                .lock()
                .sweep_marks
                .get(&(workspace.to_owned(), scope.to_owned(), "thread".to_owned()))
                .cloned())
        }

        fn set_thread_resume(
            &self,
            workspace: &str,
            scope: &str,
            position: Option<&str>,
        ) -> Result<(), String> {
            let mut inner = self.inner.lock();
            let key = (workspace.to_owned(), scope.to_owned(), "thread".to_owned());
            match position {
                Some(position) => {
                    inner.sweep_marks.insert(key, position.to_owned());
                }
                None => {
                    inner.sweep_marks.remove(&key);
                }
            }
            Ok(())
        }

        fn clear_thread_resume_if_names(
            &self,
            workspace: &str,
            scope: &str,
            conversation: &str,
        ) -> Result<bool, String> {
            let mut inner = self.inner.lock();
            let key = (workspace.to_owned(), scope.to_owned(), "thread".to_owned());
            let names = inner.sweep_marks.get(&key).is_some_and(|mark| {
                mark.split_once('\u{0}').is_some_and(|(marked, _)| marked == conversation)
            });
            if names {
                inner.sweep_marks.remove(&key);
            }
            Ok(names)
        }

        fn sweep_instant(&self, workspace: &str, scope: &str) -> Result<Option<String>, String> {
            Ok(self
                .inner
                .lock()
                .sweep_marks
                .get(&(workspace.to_owned(), scope.to_owned(), "instant".to_owned()))
                .cloned())
        }

        fn set_sweep_instant(
            &self,
            workspace: &str,
            scope: &str,
            instant: &str,
        ) -> Result<(), String> {
            self.inner.lock().sweep_marks.insert(
                (workspace.to_owned(), scope.to_owned(), "instant".to_owned()),
                instant.to_owned(),
            );
            Ok(())
        }

        fn history_resume(
            &self,
            workspace: &str,
            conversation: &str,
        ) -> Result<Option<String>, String> {
            Ok(self
                .inner
                .lock()
                .sweep_marks
                .get(&(workspace.to_owned(), conversation.to_owned(), "history".to_owned()))
                .cloned())
        }

        fn set_history_resume(
            &self,
            workspace: &str,
            conversation: &str,
            cursor: Option<&str>,
        ) -> Result<(), String> {
            let mut inner = self.inner.lock();
            let key = (workspace.to_owned(), conversation.to_owned(), "history".to_owned());
            match cursor {
                Some(cursor) => {
                    inner.sweep_marks.insert(key, cursor.to_owned());
                }
                None => {
                    inner.sweep_marks.remove(&key);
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
            Ok(self
                .inner
                .lock()
                .sweep_marks
                .get(&(
                    workspace.to_owned(),
                    format!("{conversation}/{parent_ts}"),
                    "reply".to_owned(),
                ))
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
            let mut inner = self.inner.lock();
            // The write lands only on the row it was read from.
            let current = inner
                .threads
                .get(&(workspace.to_owned(), conversation.to_owned(), parent_ts.to_owned()))
                .map(|record| record.generation);
            if current != Some(generation) {
                return Ok(());
            }
            let key =
                (workspace.to_owned(), format!("{conversation}/{parent_ts}"), "reply".to_owned());
            match cursor {
                Some(cursor) => {
                    inner.sweep_marks.insert(key, cursor.to_owned());
                }
                None => {
                    inner.sweep_marks.remove(&key);
                }
            }
            Ok(())
        }

        fn own_post_by(
            &self,
            workspace: &str,
            conversation: &str,
            ts: &str,
            owner: Option<&SlackThreadOwner>,
        ) -> Result<bool, String> {
            let inner = self.inner.lock();
            let key = (workspace.to_owned(), conversation.to_owned(), ts.to_owned());
            match inner.own_posts.get(&key) {
                // Not an own post at all.
                None => Ok(false),
                // A row written without an owner refuses every session, the
                // durable store's behaviour for a row that predates owners.
                Some(None) => Ok(true),
                Some(Some(poster)) => Ok(owner == Some(poster)),
            }
        }

        fn own_post_any(
            &self,
            workspace: &str,
            conversation: &str,
            ts: &str,
        ) -> Result<bool, String> {
            Ok(self.inner.lock().own_posts.contains_key(&(
                workspace.to_owned(),
                conversation.to_owned(),
                ts.to_owned(),
            )))
        }

        fn record_own_post(
            &self,
            workspace: &str,
            conversation: &str,
            ts: &str,
            _now: u64,
            owner: Option<&SlackThreadOwner>,
        ) -> Result<(), String> {
            let mut inner = self.inner.lock();
            if !inner.available {
                return Ok(());
            }
            inner.own_posts.insert(
                (workspace.to_owned(), conversation.to_owned(), ts.to_owned()),
                owner.cloned(),
            );
            Ok(())
        }
    }

    /// One delivery the emit seam was asked to make: the project, the
    /// owner, and the batch.
    type Delivered = (String, Option<String>, Vec<SlackMessage>);

    /// The frames and host actions, recorded rather than sent.
    #[derive(Default)]
    struct TestEmit {
        updates: Mutex<Vec<SlackUpdate>>,
        announced: Mutex<Vec<String>>,
        delivered: Mutex<Vec<Delivered>>,
        answerable: AtomicBool,
        delivery_ok: AtomicBool,
    }

    impl TestEmit {
        fn answering() -> Self {
            Self {
                answerable: AtomicBool::new(true),
                delivery_ok: AtomicBool::new(true),
                ..Default::default()
            }
        }

        fn take_updates(&self) -> Vec<SlackUpdate> {
            std::mem::take(&mut *self.updates.lock())
        }

        fn take_announced(&self) -> Vec<String> {
            std::mem::take(&mut *self.announced.lock())
        }
    }

    impl SlackEmit for TestEmit {
        fn emit(&self, update: SlackUpdate) -> bool {
            self.updates.lock().push(update);
            self.answerable.load(Ordering::SeqCst)
        }

        fn subscriptions_changed(&self, project: &str) {
            self.announced.lock().push(project.to_owned());
        }

        fn deliver(
            &self,
            project: &str,
            team_role: Option<&str>,
            messages: &[SlackMessage],
            _class: crate::slack::DeliveryClass,
            _corrections: &[crate::slack::SlackEditCorrection],
        ) -> crate::slack::SlackDelivery {
            self.delivered.lock().push((
                project.to_owned(),
                team_role.map(str::to_owned),
                messages.to_vec(),
            ));
            if self.delivery_ok.load(Ordering::SeqCst) {
                crate::slack::SlackDelivery::Committed {
                    dispatched: messages.iter().map(|message| message.ts.clone()).collect(),
                }
            } else {
                crate::slack::SlackDelivery::Failed
            }
        }
    }

    #[derive(Default)]
    struct TestSink {
        noted: Mutex<Vec<(SessionSlot, PendingInteractionKind)>>,
        resolved: Mutex<Vec<(SessionSlot, Uuid)>>,
    }

    impl AskSink for TestSink {
        fn note(&self, seat: &SessionSlot, kind: PendingInteractionKind) {
            self.noted.lock().push((seat.clone(), kind));
        }

        fn resolve(&self, seat: &SessionSlot, id: Uuid) {
            self.resolved.lock().push((seat.clone(), id));
        }
    }

    struct Harness {
        slack: Arc<Slack>,
        store: Arc<TestStore>,
        emit: Arc<TestEmit>,
        sink: Arc<TestSink>,
    }

    fn harness() -> Harness {
        harness_with(vec![cfg("acme", "xoxp-test")])
    }

    fn harness_with(config: Vec<SlackConfig>) -> Harness {
        harness_loading(config, false)
    }

    /// A harness whose boot could not read the durable subscription set:
    /// the in-memory set starts empty and reconciliation is skipped for the
    /// process.
    fn harness_with_load_failure() -> Harness {
        harness_loading(vec![cfg("acme", "xoxp-test")], true)
    }

    fn harness_loading(config: Vec<SlackConfig>, load_failed: bool) -> Harness {
        let clients = Arc::new(
            SlackWorkspaces::from_config(&config, &reqwest::Client::new()).expect("clients"),
        );
        let store = Arc::new(TestStore::present());
        let emit = Arc::new(TestEmit::answering());
        let sink = Arc::new(TestSink::default());
        let http: Arc<PumpHttp> = Arc::new(|_timeout| Ok(reqwest::Client::new()));
        let slack = Arc::new(Slack::new(
            clients,
            config,
            Vec::new(),
            load_failed,
            SlackSeams {
                store: Arc::clone(&store) as Arc<dyn SlackStore>,
                emit: Arc::clone(&emit) as Arc<dyn SlackEmit>,
                sink: Arc::clone(&sink) as Arc<dyn AskSink>,
                http,
            },
        ));
        Harness { slack, store, emit, sink }
    }

    /// A host over a subsystem with one C1 subscription owned by
    /// `project`/`team_role` already in place.
    fn host_with_c1_subscriber(
        project: &str,
        team_role: Option<&str>,
    ) -> (SlackSubsystemHost, Arc<Slack>, Arc<TestStore>) {
        let h = harness();
        h.slack.add_slack_subscription(sub_for_conversation(project, team_role, "C1"), true);
        (SlackSubsystemHost::new(&h.slack), Arc::clone(&h.slack), h.store)
    }

    /// A subsystem whose workspace client is a fake, so a started pump never
    /// reaches the network.
    fn slack_with_fake_client() -> Arc<Slack> {
        slack_with_fake_client_config(vec![cfg("acme", "xoxp-test")])
    }

    fn slack_with_fake_client_config(config: Vec<SlackConfig>) -> Arc<Slack> {
        let clients = Arc::new(SlackWorkspaces {
            clients: {
                let mut clients = BTreeMap::new();
                clients.insert(
                    "acme".to_owned(),
                    Arc::new(CountingApi::default()) as Arc<dyn SlackApi>,
                );
                clients
            },
        });
        let store = Arc::new(TestStore::present());
        let emit = Arc::new(TestEmit::answering());
        let sink = Arc::new(TestSink::default());
        let http: Arc<PumpHttp> = Arc::new(|_timeout| Ok(reqwest::Client::new()));
        Arc::new(Slack::new(
            clients,
            config,
            Vec::new(),
            false,
            SlackSeams {
                store: Arc::clone(&store) as Arc<dyn SlackStore>,
                emit: Arc::clone(&emit) as Arc<dyn SlackEmit>,
                sink: Arc::clone(&sink) as Arc<dyn AskSink>,
                http,
            },
        ))
    }

    /// **A pump that died is replaceable.** The map keeps the task handle,
    /// so a start over a finished entry spawns a fresh pump instead of
    /// skipping the label for the life of the process.
    #[tokio::test]
    async fn a_finished_pump_is_replaced_on_start() {
        let slack = slack_with_fake_client();
        // A finished task stands in for a pump that died.
        let finished = tokio::spawn(async {});
        while !finished.is_finished() {
            tokio::task::yield_now().await;
        }
        let (shutdown, _rx) = oneshot::channel();
        slack
            .slack_subsystem
            .lock()
            .insert("acme".to_owned(), SlackPump { shutdown, task: finished, generation: 0 });
        slack.add_slack_subscription(sub_for_conversation("acme", None, "C1"), true);
        slack.start_slack_subsystem();
        {
            let pumps = slack.slack_subsystem.lock();
            let pump = pumps.get("acme").expect("a fresh pump replaced the finished one");
            assert!(!pump.task.is_finished(), "the replacement is a live task");
        }
        // Cleanup: signal the replacement and clear the map.
        let drained: Vec<SlackPump> = {
            let mut pumps = slack.slack_subsystem.lock();
            std::mem::take(&mut *pumps).into_values().collect()
        };
        for pump in drained {
            let _ = pump.shutdown.send(());
        }
    }

    /// **A concurrent start and stop leave exactly one pump or none.** The
    /// watch decision, the replacement check and the mutation share one
    /// lock, so an unsubscribe landing mid-start cannot leave a live
    /// subscription with no pump, and two starts cannot spawn twice. The
    /// pump is driven by a fake client that never reaches the network.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_concurrent_start_and_stop_leave_one_pump_or_none() {
        let slack = slack_with_fake_client();
        // **The assertion is instance identity, not map membership.** The
        // map holds one entry per label whatever happens, so a count cannot
        // fail; a generation reused by two instances, or a finished entry
        // left behind, can.
        let mut seen_generations: Vec<u64> = Vec::new();
        // A start with a subscription always spawns one live pump, so the
        // identity assertions below are exercised even if every race round
        // is won by the stop.
        slack.add_slack_subscription(sub_for_conversation("acme", None, "C1"), true);
        slack.start_slack_subsystem();
        {
            let pumps = slack.slack_subsystem.lock();
            let pump = pumps.get("acme").expect("the start spawned a pump");
            assert!(!pump.task.is_finished(), "the spawned pump is live");
            seen_generations.push(pump.generation);
        }
        // A stop with nothing left to watch leaves no pump and no connected
        // glyph.
        slack.slack_subs.lock().clear();
        slack.stop_slack_subsystem_if_idle();
        assert!(slack.slack_subsystem.lock().is_empty(), "the stop removed the pump");
        assert_ne!(
            slack.slack_connected.lock().get("acme"),
            Some(&true),
            "a stopped label is never drawn connected",
        );
        for _ in 0..50 {
            slack.add_slack_subscription(sub_for_conversation("acme", None, "C1"), true);
            let starter = Arc::clone(&slack);
            let stopper = Arc::clone(&slack);
            let start = tokio::spawn(async move { starter.start_slack_subsystem() });
            let stop = tokio::spawn(async move {
                stopper.slack_subs.lock().clear();
                stopper.stop_slack_subsystem_if_idle();
            });
            let _ = start.await;
            let _ = stop.await;
            let entry = slack
                .slack_subsystem
                .lock()
                .get("acme")
                .map(|pump| (pump.generation, pump.task.is_finished()));
            match entry {
                Some((generation, finished)) => {
                    assert!(!finished, "a finished pump is reaped, never left in the map");
                    assert!(
                        !seen_generations.contains(&generation),
                        "two pump instances must not share a generation ({generation})",
                    );
                    seen_generations.push(generation);
                }
                None => {
                    // A stop that won with nothing left to watch leaves no
                    // pump and never a connected glyph.
                    assert_ne!(
                        slack.slack_connected.lock().get("acme"),
                        Some(&true),
                        "a label with no pump is never drawn connected",
                    );
                }
            }
            // Reset for the next round: signal any pump and clear the map.
            let drained: Vec<SlackPump> = {
                let mut pumps = slack.slack_subsystem.lock();
                std::mem::take(&mut *pumps).into_values().collect()
            };
            for pump in drained {
                let _ = pump.shutdown.send(());
            }
        }
        assert!(!seen_generations.is_empty(), "the race started pumps at least once");
    }

    /// **A stopped pump can never write liveness again.** The registry
    /// accepts a write only from the generation it currently holds; a stop
    /// removes the entry under the same lock that writes "disconnected", so
    /// an in-flight pass's late success is refused rather than drawn.
    #[tokio::test]
    async fn a_stopped_pumps_liveness_write_is_refused() {
        let slack = slack_with_fake_client();
        let host = SlackSubsystemHost::new(&slack);
        slack.add_slack_subscription(sub_for_conversation("acme", None, "C1"), true);
        slack.start_slack_subsystem();
        let revoked =
            slack.slack_subsystem.lock().get("acme").expect("the start spawned a pump").generation;
        // The stop removes the entry and writes "disconnected" under the
        // pump lock.
        slack.slack_subs.lock().clear();
        slack.stop_slack_subsystem_if_idle();
        assert_eq!(
            slack.slack_connected.lock().get("acme"),
            Some(&false),
            "the stop writes the disconnected glyph",
        );
        // The in-flight pass returns Ok after the stop and tries to draw the
        // workspace connected with the revoked generation.
        host.set_connected_if_current("acme", revoked, true);
        assert_eq!(
            slack.slack_connected.lock().get("acme"),
            Some(&false),
            "a stopped pump can never write liveness again",
        );
        // A replacement mints a fresh generation, and its write lands.
        slack.add_slack_subscription(sub_for_conversation("acme", None, "C1"), true);
        slack.start_slack_subsystem();
        let current =
            slack.slack_subsystem.lock().get("acme").expect("the replacement started").generation;
        assert_ne!(current, revoked, "a replacement never shares its predecessor's generation");
        host.set_connected_if_current("acme", current, true);
        assert_eq!(
            slack.slack_connected.lock().get("acme"),
            Some(&true),
            "the current generation writes liveness",
        );
        // **The refusal holds in the replacement direction too**: once a
        // replacement is installed, the old instance's write is refused even
        // though the label has a pump again - a presence-only check would
        // let it through.
        host.set_connected_if_current("acme", revoked, false);
        assert_eq!(
            slack.slack_connected.lock().get("acme"),
            Some(&true),
            "an old generation cannot overwrite its replacement's liveness",
        );
        // Cleanup: signal the replacement and clear the map.
        let drained: Vec<SlackPump> = {
            let mut pumps = slack.slack_subsystem.lock();
            std::mem::take(&mut *pumps).into_values().collect()
        };
        for pump in drained {
            let _ = pump.shutdown.send(());
        }
    }

    /// **A pump-side auto-subscribe starts its pump.** The auto-subscribe
    /// runs beside the stop/start handshake: with no pump (an idle stop
    /// already happened), the add must leave a live pump for the label, not
    /// a subscription nobody sweeps.
    #[tokio::test]
    async fn a_pump_side_auto_subscribe_starts_the_pump() {
        let slack = slack_with_fake_client();
        let host = SlackSubsystemHost::new(&slack);
        // The mention subscriber the auto-subscribe takes its owner from;
        // added directly, so nothing has started a pump yet.
        let mut mentions = sub_for("forge", None);
        mentions.target = SlackSubscriptionTarget::Mentions;
        slack.add_slack_subscription(mentions, true);
        slack.stop_slack_subsystem_if_idle();
        assert!(slack.slack_subsystem.lock().is_empty(), "no pump is running");
        let message = message("C1", "100.1");
        assert!(
            host.auto_subscribe("acme", &message),
            "the mention adds a conversation subscription"
        );
        let pumps = slack.slack_subsystem.lock();
        let pump = pumps.get("acme").expect("the pump-side add started the pump");
        assert!(!pump.task.is_finished(), "the started pump is live");
        drop(pumps);
        let drained: Vec<SlackPump> = {
            let mut pumps = slack.slack_subsystem.lock();
            std::mem::take(&mut *pumps).into_values().collect()
        };
        for pump in drained {
            let _ = pump.shutdown.send(());
        }
    }

    /// **A pump-side thread follow starts its pump.** A followed row is the
    /// only work some workspaces have; the follow must not leave it with no
    /// pump after an idle stop.
    #[tokio::test]
    async fn a_pump_side_thread_follow_starts_the_pump() {
        let slack = slack_with_fake_client();
        let host = SlackSubsystemHost::new(&slack);
        assert!(slack.slack_subsystem.lock().is_empty(), "no pump is running");
        host.follow_thread(
            "acme",
            "C1",
            "1765000000.000000",
            SlackThreadOwner { project: "forge".to_owned(), team_role: None },
            &recent_ts(),
        );
        let pumps = slack.slack_subsystem.lock();
        let pump = pumps.get("acme").expect("the pump-side follow started the pump");
        assert!(!pump.task.is_finished(), "the started pump is live");
        drop(pumps);
        let drained: Vec<SlackPump> = {
            let mut pumps = slack.slack_subsystem.lock();
            std::mem::take(&mut *pumps).into_values().collect()
        };
        for pump in drained {
            let _ = pump.shutdown.send(());
        }
    }

    /// **Two concurrent starts spawn one pump.** The count is of spawned
    /// tasks, not map slots: the map holds one entry per label whatever
    /// happens, so a slot cannot show a double spawn. **This test's limit**:
    /// it cannot force the check-to-insert interleaving itself - the lock
    /// spans that window by construction - so the window is pinned by
    /// `the_start_check_and_insert_hold_the_registry_lock` below.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn two_concurrent_starts_spawn_one_pump() {
        let slack = slack_with_fake_client();
        slack.add_slack_subscription(sub_for_conversation("acme", None, "C1"), true);
        let before = slack.slack_pump_spawns.load(std::sync::atomic::Ordering::SeqCst);
        let first = Arc::clone(&slack);
        let second = Arc::clone(&slack);
        let one = tokio::spawn(async move { first.start_slack_subsystem() });
        let two = tokio::spawn(async move { second.start_slack_subsystem() });
        let _ = one.await;
        let _ = two.await;
        let after = slack.slack_pump_spawns.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(after - before, 1, "two concurrent starts spawn exactly one pump");
        let pumps = slack.slack_subsystem.lock();
        assert_eq!(pumps.len(), 1, "one entry per label");
        assert!(!pumps.get("acme").expect("the pump").task.is_finished(), "the pump is live");
        drop(pumps);
        let drained: Vec<SlackPump> = {
            let mut pumps = slack.slack_subsystem.lock();
            std::mem::take(&mut *pumps).into_values().collect()
        };
        for pump in drained {
            let _ = pump.shutdown.send(());
        }
    }

    /// **The check-to-insert window holds the registry lock.** The probe
    /// runs inside the start's critical section, between the liveness/work
    /// decision and the spawn; if the start released the lock there, a
    /// second start could interleave and the probe's `try_lock` would
    /// succeed. This pins the atomicity at the point the code could be
    /// split, which the concurrent test cannot force.
    #[tokio::test]
    async fn the_start_check_and_insert_hold_the_registry_lock() {
        let slack = slack_with_fake_client();
        slack.add_slack_subscription(sub_for_conversation("acme", None, "C1"), true);
        let probed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = Arc::clone(&probed);
        let weak = Arc::downgrade(&slack);
        *slack.slack_start_probe.lock() = Some(Arc::new(move || {
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
            let slack = weak.upgrade().expect("the subsystem is alive");
            assert!(
                slack.slack_subsystem.try_lock().is_none(),
                "the start's check-to-insert window must hold the registry lock",
            );
        }));
        slack.start_slack_subsystem();
        assert!(probed.load(std::sync::atomic::Ordering::SeqCst), "the probe ran inside start");
        *slack.slack_start_probe.lock() = None;
        let drained: Vec<SlackPump> = {
            let mut pumps = slack.slack_subsystem.lock();
            std::mem::take(&mut *pumps).into_values().collect()
        };
        for pump in drained {
            let _ = pump.shutdown.send(());
        }
    }

    /// **A start over a live pump builds no client.** The pump-side writers
    /// call start once per handed message; the client build (a reqwest
    /// client plus a CA-bundle read) must sit behind the registry check, so
    /// a live pump costs them nothing.
    #[tokio::test]
    async fn a_start_over_a_live_pump_builds_no_client() {
        let slack = slack_with_fake_client();
        let mut mentions = sub_for("forge", None);
        mentions.target = SlackSubscriptionTarget::Mentions;
        slack.add_slack_subscription(mentions, true);
        slack.add_slack_subscription(sub_for_conversation("forge", None, "C1"), true);
        slack.start_slack_subsystem();
        assert_eq!(slack.slack_subsystem.lock().len(), 1, "the first start spawned");
        let builds = slack.slack_client_builds.load(std::sync::atomic::Ordering::SeqCst);
        let host = SlackSubsystemHost::new(&slack);
        // The two pump-side writers, both on the delivery hot path.
        host.follow_thread(
            "acme",
            "C1",
            "1765000000.000000",
            SlackThreadOwner { project: "forge".to_owned(), team_role: None },
            &recent_ts(),
        );
        let message = message("C2", "100.1");
        assert!(host.auto_subscribe("acme", &message), "the mention adds C2");
        assert_eq!(
            slack.slack_client_builds.load(std::sync::atomic::Ordering::SeqCst),
            builds,
            "a live pump costs the pump-side writers no client build",
        );
        assert_eq!(slack.slack_subsystem.lock().len(), 1, "still one pump");
        let drained: Vec<SlackPump> = {
            let mut pumps = slack.slack_subsystem.lock();
            std::mem::take(&mut *pumps).into_values().collect()
        };
        for pump in drained {
            let _ = pump.shutdown.send(());
        }
    }

    /// **An unbuildable client is refused before the handle exists.** A
    /// clients-map label with no `[[slack]]` entry makes `pump_client` fail;
    /// the start must not leave a map entry that reads as running forever.
    #[tokio::test]
    async fn an_unbuildable_client_is_refused_before_the_handle() {
        let slack = slack_with_fake_client_config(Vec::new());
        slack.add_slack_subscription(sub_for_conversation("acme", None, "C1"), true);
        slack.start_slack_subsystem();
        assert!(
            slack.slack_subsystem.lock().is_empty(),
            "no handle is inserted for a workspace whose client cannot build",
        );
    }

    /// **The shared listing is one walk a minute per workspace.** Both
    /// sweeps and every tool call that names a conversation read the same
    /// directory; the cache answers inside the TTL and walks again after.
    #[tokio::test]
    async fn the_shared_listing_is_one_walk_a_minute_per_workspace() {
        let h = harness();
        let api = Arc::new(CountingApi::default());

        let walk =
            h.slack.list_conversations_cached(api.as_ref(), "acme").await.expect("the first walk");
        assert_eq!(walk.pages, 1, "a cold cache walks and counts the pages it spent");
        assert_eq!(api.calls(), 1);

        let hit =
            h.slack.list_conversations_cached(api.as_ref(), "acme").await.expect("the cache hit");
        assert_eq!(hit.pages, 0, "inside the TTL the cache answers and spends no call");
        assert_eq!(api.calls(), 1);

        let beta = h.slack.list_conversations_cached(api.as_ref(), "beta").await.expect("the walk");
        assert_eq!(beta.pages, 1, "another workspace keys its own walk");
        assert_eq!(api.calls(), 2);

        // Age the acme entry past the TTL: the next read walks again.
        let at = std::time::Instant::now()
            .checked_sub(CONVERSATION_TTL + Duration::from_secs(1))
            .expect("the clock is past the TTL");
        h.slack.slack_conversations.lock().get_mut("acme").expect("the acme entry").0 = at;

        let again =
            h.slack.list_conversations_cached(api.as_ref(), "acme").await.expect("the walk");
        assert_eq!(again.pages, 1, "past the TTL the next read walks");
        assert_eq!(api.calls(), 3);
    }

    /// **A fresh listing walk clears the gone verdicts for what it names,
    /// whichever caller asked for it.** The tool path uses this same walk,
    /// so continuous tool traffic cannot keep a live conversation skipped
    /// behind a zero-page cache hit.
    #[tokio::test]
    async fn a_fresh_listing_walk_clears_the_gone_verdict() {
        let h = harness();
        let api = Arc::new(CountingApi::default());
        api.listed.lock().expect("lock").push(listing("C1"));
        h.slack.slack_gone_conversations.lock().insert(("acme".to_owned(), "C1".to_owned()));
        h.slack.slack_gone_conversations.lock().insert(("acme".to_owned(), "C9".to_owned()));
        // Another workspace's verdict for the same conversation id: the
        // clear is per workspace.
        h.slack.slack_gone_conversations.lock().insert(("beta".to_owned(), "C1".to_owned()));

        let walk = h.slack.list_conversations_cached(api.as_ref(), "acme").await.expect("the walk");

        assert_eq!(walk.pages, 1, "the cold cache walked");
        let gone = h.slack.slack_gone_conversations.lock();
        assert!(
            !gone.contains(&("acme".to_owned(), "C1".to_owned())),
            "the listing named it, so the verdict clears",
        );
        assert!(
            gone.contains(&("acme".to_owned(), "C9".to_owned())),
            "a conversation the listing does not name keeps its verdict",
        );
        assert!(
            gone.contains(&("beta".to_owned(), "C1".to_owned())),
            "another workspace's verdict for the same id is untouched",
        );
    }

    /// **The cache-hit path does not clear a gone verdict.** Only a fresh
    /// walk is evidence; a cached answer is the same listing that sent the
    /// conversation gone, and clearing on it would re-arm the retry for the
    /// whole TTL.
    #[tokio::test]
    async fn the_cached_listing_does_not_clear_a_gone_verdict() {
        let h = harness();
        let api = Arc::new(CountingApi::default());
        api.listed.lock().expect("lock").push(listing("C1"));
        let first =
            h.slack.list_conversations_cached(api.as_ref(), "acme").await.expect("the walk");
        assert_eq!(first.pages, 1, "the cold cache walked");
        let calls = api.calls();

        h.slack.slack_gone_conversations.lock().insert(("acme".to_owned(), "C1".to_owned()));
        let hit = h.slack.list_conversations_cached(api.as_ref(), "acme").await.expect("the hit");

        assert_eq!(hit.pages, 0, "the cache answered");
        assert_eq!(api.calls(), calls, "no extra walk behind the hit");
        assert!(
            h.slack.slack_gone_conversations.lock().contains(&("acme".to_owned(), "C1".to_owned())),
            "a cache hit is not evidence and does not clear the verdict",
        );
    }

    /// **A cache miss is single-flight.** Two callers arriving together -
    /// the two pumps at boot, or a tool call overlapping a pass - would each
    /// walk the listing, and the TTL cannot help a cache that is empty for
    /// both. The second waits behind the workspace's walk and reads what
    /// the first cached, spending no call of its own.
    #[tokio::test]
    async fn two_concurrent_listing_misses_share_one_walk() {
        let h = harness();
        let api = Arc::new(CountingApi::default());
        *api.delay.lock().expect("lock") = Some(Duration::from_millis(50));

        let (first, second) = tokio::join!(
            h.slack.list_conversations_cached(api.as_ref(), "acme"),
            h.slack.list_conversations_cached(api.as_ref(), "acme"),
        );
        let first = first.expect("the first caller's walk");
        let second = second.expect("the waiting caller");

        assert_eq!(api.calls(), 1, "one users.conversations walk, not one per caller");
        assert_eq!(first.pages + second.pages, 1, "one caller walks and the other reads the cache");
    }

    /// **A walk that dies on a page keeps the pages it walked and charges
    /// them.** A slice that dies on its second page used to drop the first
    /// page uncached and record a single call, so the next pass re-walked it
    /// for free. The error now carries the completed pages and the failed
    /// page's cursor: the cache holds what was read, the next pass resumes
    /// there, and the record charges the page plus the failed attempt.
    #[tokio::test]
    async fn a_walk_that_errors_keeps_its_pages_and_charges_them() {
        let h = harness();
        h.slack.add_slack_subscription(sub_for_conversation("forge", None, "C1"), true);
        h.slack.slack_user_ids.lock().insert("acme".to_owned(), "U1".to_owned());
        let api = Arc::new(CountingApi::default());
        api.walk_failures.lock().expect("lock").push_back(Box::new(WalkFailure {
            error: SlackError::RateLimited {
                method: "users.conversations".to_owned(),
                retry_after: Duration::from_secs(10),
            },
            conversations: vec![listing("C1")],
            pages: 1,
            resume: Some("p2".to_owned()),
            attempted: true,
        }));
        let host = SlackSubsystemHost::new(&h.slack);

        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        let outcome = sweep_scope(
            &host,
            api.as_ref(),
            "acme",
            SweepScope::Conversations,
            DEFAULT_POLL_SECONDS,
        )
        .await;
        let log = String::from_utf8_lossy(&capture.0.lock()).into_owned();

        assert_eq!(
            outcome.expect("the pass answers the throttle").rate_limited,
            Some(Duration::from_secs(10)),
            "the 429 still stops the pass",
        );
        assert!(
            log.contains("users_conversations=2"),
            "the walked page and the failed attempt are both charged: {log}",
        );
        let cached = h
            .slack
            .slack_conversations
            .lock()
            .get("acme")
            .map(|(_, conversations)| conversations.clone())
            .unwrap_or_default();
        assert!(
            cached.iter().any(|conversation| conversation.id == "C1"),
            "the page walked before the error is kept: {cached:?}",
        );
        assert_eq!(
            h.slack.slack_conversation_resumes.lock().get("acme"),
            Some(&"p2".to_owned()),
            "and the next pass resumes at the failed page",
        );
        assert_eq!(api.starts(), vec![None], "the head walk was the one that ran");
    }

    /// **A live event never waits behind the directory walk.** The walk can
    /// run its whole budget under the workspace's single-flight lock; an
    /// event that awaits it sits in the socket's bounded queue, and a delete
    /// or a reaction dropped from that queue is lost for good. The event
    /// resolves from the cached listing instead and never walks.
    #[tokio::test(start_paused = true)]
    async fn a_live_event_does_not_wait_behind_the_directory_walk() {
        use crate::slack::socket::{SocketEvent, handle_event};

        let h = harness();
        let mut dm_sub = sub_for("forge", None);
        dm_sub.workspace = "acme".to_owned();
        h.slack.add_slack_subscription(dm_sub, true);
        h.slack.slack_user_ids.lock().insert("acme".to_owned(), "U-me".to_owned());
        h.slack
            .slack_user_names
            .lock()
            .insert(("acme".to_owned(), "U-me".to_owned()), "Me".to_owned());
        h.slack
            .slack_user_names
            .lock()
            .insert(("acme".to_owned(), "U9".to_owned()), "Nine".to_owned());
        let mut dm = listing("D1");
        dm.name = None;
        dm.is_channel = false;
        dm.is_im = true;
        dm.user = Some("U9".to_owned());
        h.slack
            .slack_conversations
            .lock()
            .insert("acme".to_owned(), (std::time::Instant::now(), vec![dm]));
        // A walk holds the workspace's single-flight lock for its whole
        // budget, as a large directory's walk does.
        let walk = {
            let mut walks = h.slack.slack_conversation_walks.lock().await;
            Arc::clone(
                walks
                    .entry("acme".to_owned())
                    .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
            )
        };
        let held = walk.lock().await;

        let host = SlackSubsystemHost::new(&h.slack);
        let api = Arc::new(CountingApi::default());
        let event = SocketEvent::Message(crate::slack::socket::SocketMessage {
            channel: "D1".to_owned(),
            channel_type: Some("im".to_owned()),
            ts: "100.1".to_owned(),
            thread_ts: None,
            user: Some("U9".to_owned()),
            text: "hello".to_owned(),
            files: Vec::new(),
            edited: None,
            bot_name: None,
        });
        let delivered = tokio::time::timeout(
            Duration::from_secs(1),
            handle_event(&host, api.as_ref(), "acme", event),
        )
        .await
        .expect("the event does not wait behind the held walk")
        .expect("the event is handled");

        assert_eq!(delivered, 1, "the DM subscriber takes it from the cached listing");
        let delivered_blocks = h.emit.delivered.lock().len();
        assert_eq!(delivered_blocks, 1, "the delivery went out without the walk");
        drop(held);
    }

    /// **A live listing with no cache answers nothing, and a tool call falls
    /// back to the request's own address instead of walking.** The next
    /// sweep fills the cache.
    #[test]
    fn a_live_listing_without_a_cache_spends_nothing() {
        let h = harness();
        assert!(h.slack.list_conversations_live("acme").is_none(), "no cache, nothing live");
        let (id, label) = crate::slack::facade::ProdSlackFacade::resolve_conversation(
            &h.slack, "acme", "#general",
        );
        assert_eq!(id, "general", "the request's own address stands in");
        assert_eq!(label, "#general", "and the label is what the caller sent");
        assert!(
            h.slack.slack_conversations.lock().get("acme").is_none(),
            "and no walk was spent to fill the cache",
        );
    }

    /// **A throttled resumed slice keeps its progress, not its start.** A
    /// 429 says nothing about the cursor's validity, so the cursor is not
    /// abandoned; but the page it walked is done, and the failure's resume
    /// names the next one. Keeping the old start re-read every walked page
    /// on the next pass, exactly when the tail is starving under throttling.
    #[tokio::test]
    async fn a_throttled_resumed_slice_advances_its_cursor() {
        let h = harness();
        let api = Arc::new(CountingApi::default());
        h.slack.slack_conversation_resumes.lock().insert("acme".to_owned(), "p2".to_owned());
        api.walk_failures.lock().expect("lock").push_back(Box::new(WalkFailure {
            error: SlackError::RateLimited {
                method: "users.conversations".to_owned(),
                retry_after: Duration::from_secs(10),
            },
            conversations: vec![listing("C9")],
            pages: 1,
            resume: Some("p3".to_owned()),
            attempted: true,
        }));

        let failed = h.slack.list_conversations_cached(api.as_ref(), "acme").await;
        assert!(failed.is_err(), "the slice fails the pass");
        assert_eq!(
            h.slack.slack_conversation_resumes.lock().get("acme"),
            Some(&"p3".to_owned()),
            "the cursor advances past the walked page: a throttle is not a rejected cursor",
        );
        let cached = h
            .slack
            .slack_conversations
            .lock()
            .get("acme")
            .map(|(_, conversations)| conversations.clone())
            .unwrap_or_default();
        assert!(
            cached.iter().any(|conversation| conversation.id == "C9"),
            "the page walked before the throttle is kept: {cached:?}",
        );
    }

    /// **A walk that completed no page keeps the previous listing.** It used
    /// to cache an empty one for the TTL, so the next pass neither retried
    /// nor used the resume, and a gone verdict stayed unjudged.
    #[tokio::test]
    async fn a_first_page_failure_keeps_the_previous_listing() {
        let h = harness();
        let api = Arc::new(CountingApi::default());
        h.slack
            .slack_conversations
            .lock()
            .insert("acme".to_owned(), (std::time::Instant::now(), vec![listing("C-old")]));
        h.slack.slack_conversations.lock().get_mut("acme").expect("the entry").0 =
            std::time::Instant::now()
                .checked_sub(CONVERSATION_TTL + Duration::from_secs(1))
                .expect("the clock outlives the TTL");
        api.walk_failures.lock().expect("lock").push_back(Box::new(WalkFailure {
            error: SlackError::Transport {
                method: "users.conversations".to_owned(),
                detail: "connection reset".to_owned(),
            },
            conversations: Vec::new(),
            pages: 0,
            resume: None,
            attempted: true,
        }));

        let failed = h.slack.list_conversations_cached(api.as_ref(), "acme").await;
        assert!(failed.is_err(), "the pass fails");
        let cached = h
            .slack
            .slack_conversations
            .lock()
            .get("acme")
            .map(|(_, conversations)| conversations.clone())
            .unwrap_or_default();
        assert!(
            cached.iter().any(|conversation| conversation.id == "C-old"),
            "the previous listing is kept, not replaced by an empty one: {cached:?}",
        );
    }

    /// **A lock wait that spent no Slack call is charged nothing.** The
    /// budget counts calls Slack saw; a waiter that timed out before the
    /// walk started made none.
    #[tokio::test(start_paused = true)]
    async fn a_lock_wait_that_spends_nothing_charges_nothing() {
        let h = harness();
        h.slack.add_slack_subscription(sub_for_conversation("forge", None, "C1"), true);
        h.slack.slack_user_ids.lock().insert("acme".to_owned(), "U1".to_owned());
        let walk = {
            let mut walks = h.slack.slack_conversation_walks.lock().await;
            Arc::clone(
                walks
                    .entry("acme".to_owned())
                    .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
            )
        };
        let held = walk.lock().await;
        let api = Arc::new(CountingApi::default());
        let host = SlackSubsystemHost::new(&h.slack);
        let waiter = {
            let api = Arc::clone(&api);
            tokio::spawn(async move {
                sweep_scope(
                    &host,
                    api.as_ref(),
                    "acme",
                    SweepScope::Conversations,
                    DEFAULT_POLL_SECONDS,
                )
                .await
            })
        };
        tokio::task::yield_now().await;

        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        tokio::time::advance(
            CONVERSATION_WALK_TIMEOUT
                + REQUEST_TIMEOUT
                + WALK_TIMEOUT_MARGIN
                + Duration::from_secs(5),
        )
        .await;
        let outcome = waiter.await.expect("the pass ends");
        let log = String::from_utf8_lossy(&capture.0.lock()).into_owned();

        assert!(outcome.is_err(), "the pass fails on the lock wait");
        assert!(
            log.contains("users_conversations=0"),
            "no Slack call was spent, so none is charged: {log}",
        );
        drop(held);
    }

    /// **A failing resume cursor is abandoned.** A rejected or aged cursor
    /// used to be resumed every pass, erroring again and keeping the
    /// workspace down until a restart. The failure names the abandoned
    /// cursor, drops it, and the next walk starts from the head.
    #[tokio::test]
    async fn a_failing_resume_cursor_is_abandoned() {
        let h = harness();
        let api = Arc::new(CountingApi::default());
        h.slack.slack_conversation_resumes.lock().insert("acme".to_owned(), "aged".to_owned());
        api.walk_failures.lock().expect("lock").push_back(Box::new(WalkFailure {
            error: SlackError::Api {
                method: "users.conversations".to_owned(),
                error: "invalid_cursor".to_owned(),
                needed: None,
            },
            conversations: vec![listing("C1")],
            pages: 1,
            resume: Some("p2".to_owned()),
            attempted: true,
        }));

        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        let failed = h.slack.list_conversations_cached(api.as_ref(), "acme").await;
        let log = String::from_utf8_lossy(&capture.0.lock()).into_owned();

        assert!(failed.is_err(), "the rejected cursor fails the walk");
        assert!(
            h.slack.slack_conversation_resumes.lock().get("acme").is_none(),
            "the cursor that failed is not kept",
        );
        assert!(log.contains("slack_conversation_resume_abandoned"), "the drop is named: {log}");
        assert!(log.contains("cursor=aged"), "with the abandoned cursor: {log}");
        assert!(log.contains("workspace=\"acme\""), "and the workspace: {log}");

        // The next pass after the TTL walks from the head, not from the
        // abandoned cursor.
        h.slack.slack_conversations.lock().get_mut("acme").expect("the acme entry").0 =
            std::time::Instant::now()
                .checked_sub(CONVERSATION_TTL + Duration::from_secs(1))
                .expect("the clock outlives the TTL");
        h.slack.list_conversations_cached(api.as_ref(), "acme").await.expect("the next pass walks");
        assert_eq!(
            api.starts(),
            vec![Some("aged".to_owned()), None],
            "the abandoned cursor is not resumed",
        );
    }

    /// **A head walk that stops at its budget does not serve the previous
    /// generation.** Merging the new pages into the stale cache kept rows the
    /// directory no longer names and cleared a gone verdict for one that had
    /// left; a walk from the head replaces the listing, partial or not, and
    /// only the resumed slices of the same generation merge.
    #[tokio::test(start_paused = true)]
    async fn a_partial_head_walk_replaces_the_stale_listing() {
        let h = harness();
        let api = Arc::new(CountingApi::default());
        h.slack
            .slack_conversations
            .lock()
            .insert("acme".to_owned(), (std::time::Instant::now(), vec![listing("C-old")]));
        h.slack.slack_conversations.lock().get_mut("acme").expect("the stale entry").0 =
            std::time::Instant::now()
                .checked_sub(CONVERSATION_TTL + Duration::from_secs(1))
                .expect("the clock outlives the TTL");
        h.slack.slack_gone_conversations.lock().insert(("acme".to_owned(), "C-old".to_owned()));
        {
            let mut walks = api.walks.lock().expect("lock");
            walks.push_back(ConversationWalk {
                conversations: vec![listing("C1")],
                pages: 1,
                resume: Some("p2".to_owned()),
                stop: WalkStop::Budget,
            });
            walks.push_back(ConversationWalk {
                conversations: vec![listing("C2")],
                pages: 1,
                resume: None,
                stop: WalkStop::Complete,
            });
        }

        let first =
            h.slack.list_conversations_cached(api.as_ref(), "acme").await.expect("the head slice");
        let ids: Vec<&str> = first.conversations.iter().map(|held| held.id.as_str()).collect();
        assert_eq!(ids, vec!["C1"], "the new generation replaces the stale listing");
        assert!(
            h.slack
                .slack_gone_conversations
                .lock()
                .contains(&("acme".to_owned(), "C-old".to_owned())),
            "a conversation the new generation does not name keeps its gone verdict",
        );

        h.slack.slack_conversations.lock().get_mut("acme").expect("the entry").0 =
            std::time::Instant::now()
                .checked_sub(CONVERSATION_TTL + Duration::from_secs(1))
                .expect("the clock outlives the TTL");
        let second = h
            .slack
            .list_conversations_cached(api.as_ref(), "acme")
            .await
            .expect("the resumed slice");
        let ids: Vec<&str> = second.conversations.iter().map(|held| held.id.as_str()).collect();
        assert_eq!(ids, vec!["C1", "C2"], "the resumed slice completes the same generation");
    }

    /// **A stuck cursor is named with its workspace.** The walk has no label
    /// of its own; the host reports the stop, so an operator reads which
    /// workspace repeated a cursor.
    #[tokio::test]
    async fn a_stuck_cursor_names_the_workspace() {
        let h = harness();
        let api = Arc::new(CountingApi::default());
        api.walks.lock().expect("lock").push_back(ConversationWalk {
            conversations: vec![listing("C1")],
            pages: 2,
            resume: None,
            stop: WalkStop::Stuck,
        });

        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        h.slack
            .list_conversations_cached(api.as_ref(), "acme")
            .await
            .expect("the walk answers its pages");
        let log = String::from_utf8_lossy(&capture.0.lock()).into_owned();

        assert!(log.contains("slack_conversations_cursor_stuck"), "the stop is named: {log}");
        assert!(log.contains("workspace=\"acme\""), "with the workspace: {log}");
        assert!(log.contains("pages=2"), "and what it walked: {log}");
        assert!(
            h.slack.slack_conversation_resumes.lock().get("acme").is_none(),
            "a stuck cursor leaves nothing to resume",
        );
    }

    /// **The page cap keeps its cursor and names the workspace.** A
    /// directory wider than one walk's cap resumes next pass; the operator
    /// reads the cap against the workspace it belongs to.
    #[tokio::test]
    async fn a_page_cap_keeps_the_cursor_and_names_the_workspace() {
        let h = harness();
        let api = Arc::new(CountingApi::default());
        api.walks.lock().expect("lock").push_back(ConversationWalk {
            conversations: vec![listing("C1")],
            pages: MAX_CONVERSATION_PAGES,
            resume: Some("c201".to_owned()),
            stop: WalkStop::PageCap,
        });

        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        let walk = h
            .slack
            .list_conversations_cached(api.as_ref(), "acme")
            .await
            .expect("the capped slice answers");
        let log = String::from_utf8_lossy(&capture.0.lock()).into_owned();

        assert!(walk.conversations.iter().any(|held| held.id == "C1"), "the pages are kept");
        assert_eq!(
            h.slack.slack_conversation_resumes.lock().get("acme"),
            Some(&"c201".to_owned()),
            "the cap's cursor is kept for the next pass",
        );
        assert!(log.contains("slack_conversations_page_cap"), "the cap is named: {log}");
        assert!(log.contains("workspace=\"acme\""), "with the workspace: {log}");
    }

    /// **A legitimately slow directory walk completes.** The walk's bound is
    /// derived from the page cap rather than one request's timeout (#3209):
    /// a listing that spends longer than 30 s but stays inside the walk
    /// budget finishes, where the old whole-walk timeout failed it and swept
    /// nothing at all.
    #[tokio::test(start_paused = true)]
    async fn a_legitimately_slow_listing_walk_completes() {
        let h = harness();
        let api = Arc::new(CountingApi::default());
        *api.delay.lock().expect("lock") = Some(REQUEST_TIMEOUT + Duration::from_secs(10));

        let walk = h
            .slack
            .list_conversations_cached(api.as_ref(), "acme")
            .await
            .expect("the walk finishes inside its own budget");
        assert_eq!(walk.pages, 1, "and its page is charged");
    }

    /// **A directory walk that runs out of budget resumes next pass, keeping
    /// the pages it already walked (#3209).** The first slice answers part
    /// of the listing with a cursor; the cached listing keeps those pages,
    /// the next slice starts at the cursor and completes the set, and the
    /// cursor is cleared once the walk completes.
    #[tokio::test(start_paused = true)]
    async fn a_listing_walk_past_its_budget_resumes_next_pass() {
        let h = harness();
        let api = Arc::new(CountingApi::default());
        let listed = |id: &str| SlackConversation {
            id: id.to_owned(),
            name: Some(id.to_lowercase()),
            is_channel: true,
            is_private: false,
            is_im: false,
            is_mpim: false,
            is_archived: false,
            user: None,
            purpose: None,
            topic: None,
        };
        {
            let mut walks = api.walks.lock().expect("lock");
            walks.push_back(ConversationWalk {
                conversations: vec![listed("C1")],
                pages: 1,
                resume: Some("p2".to_owned()),
                stop: WalkStop::Budget,
            });
            walks.push_back(ConversationWalk {
                conversations: vec![listed("C2")],
                pages: 1,
                resume: None,
                stop: WalkStop::Complete,
            });
        }

        let first =
            h.slack.list_conversations_cached(api.as_ref(), "acme").await.expect("the first slice");
        assert_eq!(
            first.conversations.iter().map(|held| held.id.as_str()).collect::<Vec<_>>(),
            vec!["C1"],
            "the partial listing is served for this pass",
        );
        assert_eq!(api.starts(), vec![None], "the first slice starts at the head");

        // The TTL holds the partial listing; the next pass after it resumes.
        h.slack.slack_conversations.lock().get_mut("acme").expect("the acme entry").0 =
            std::time::Instant::now()
                .checked_sub(CONVERSATION_TTL + Duration::from_secs(1))
                .expect("the clock outlives the TTL");
        let second = h
            .slack
            .list_conversations_cached(api.as_ref(), "acme")
            .await
            .expect("the resumed slice");
        assert_eq!(
            second.conversations.iter().map(|held| held.id.as_str()).collect::<Vec<_>>(),
            vec!["C1", "C2"],
            "the pages already walked and the tail are one listing",
        );
        assert_eq!(
            api.starts(),
            vec![None, Some("p2".to_owned())],
            "the walk resumed at the slice's cursor",
        );
        assert_eq!(second.resume, None, "the completed walk leaves no cursor");
        assert!(
            h.slack.slack_conversation_resumes.lock().get("acme").is_none(),
            "and the stored cursor is cleared",
        );

        // A later walk starts at the head again.
        h.slack.slack_conversations.lock().get_mut("acme").expect("the acme entry").0 =
            std::time::Instant::now()
                .checked_sub(CONVERSATION_TTL + Duration::from_secs(1))
                .expect("the clock outlives the TTL");
        h.slack.list_conversations_cached(api.as_ref(), "acme").await.expect("the next fresh walk");
        assert_eq!(
            api.starts(),
            vec![None, Some("p2".to_owned()), None],
            "a cleared cursor walks from the head",
        );
    }

    /// **A stalled listing walk cannot hold the pumps.** The facade enters
    /// this method with the shared client that has no timeout, so the
    /// method bounds the walk itself: the lock is released at the walk
    /// bound (the page-derived budget plus one request's timeout) and the
    /// next caller proceeds.
    #[tokio::test(start_paused = true)]
    async fn a_stalled_listing_walk_releases_the_lock_at_the_timeout() {
        let h = harness();
        let api = Arc::new(CountingApi::default());
        *api.delay.lock().expect("lock") =
            Some(CONVERSATION_WALK_TIMEOUT + REQUEST_TIMEOUT + Duration::from_secs(60));

        let stalled = h.slack.list_conversations_cached(api.as_ref(), "acme").await;
        assert!(
            stalled.is_err(),
            "the walk is bounded by the walk budget, one request timeout and the margin",
        );

        *api.delay.lock().expect("lock") = None;
        let walk = h
            .slack
            .list_conversations_cached(api.as_ref(), "acme")
            .await
            .expect("the lock was released and the next walk succeeds");
        assert_eq!(walk.pages, 1, "the next walk is a real walk");
    }

    /// A thread's draft must not surface in the orchestrator's dock prompt: the
    /// approval is answered by whoever will read the reply, and the agent
    /// waiting on the oneshot is the one that asked.
    #[test]
    fn a_draft_is_addressed_to_the_session_that_asked() {
        let h = harness();
        let asked = SessionSlot::thread("TestOrg", "forge", "thread");
        let _held = h.slack.register_slack_draft(&asked, draft("acme", "C1"));

        let mut announced = Vec::new();
        for update in h.emit.take_updates() {
            if let SlackUpdate::PostPending { key, .. } = update {
                announced.push(key);
            }
        }
        assert_eq!(
            announced,
            vec![asked.clone()],
            "the draft is addressed to the thread that asked, never the orchestrator",
        );
        assert_eq!(
            h.sink.noted.lock().as_slice(),
            [(asked, PendingInteractionKind::SlackDraft)],
            "the host is told one ask arrived",
        );
    }

    #[test]
    fn answering_a_draft_that_is_not_pending_is_refused() {
        let h = harness();
        assert!(!h.slack.resolve_slack_draft(Uuid::new_v4(), &caller(), answered(true)));
    }

    /// **A draft with no UI to answer it waits for one.** The registry
    /// keeps it, the raise still crosses for whoever attaches next, and the
    /// answer a later client gives releases the parked caller - no
    /// raise-time check drops the draft.
    #[tokio::test]
    async fn a_draft_with_no_ui_to_answer_it_waits_for_one() {
        let h = harness();
        h.emit.answerable.store(false, Ordering::SeqCst);
        let (id, decision) = h.slack.register_slack_draft(&caller(), draft("acme", "C1"));

        assert_eq!(h.slack.held_drafts().len(), 1, "the draft stays parked with no UI");
        assert!(
            matches!(h.emit.take_updates().as_slice(), [SlackUpdate::PostPending { .. }]),
            "and the raise crossed for whoever attaches next",
        );

        h.emit.answerable.store(true, Ordering::SeqCst);
        assert!(
            h.slack.resolve_slack_draft(id, &caller(), answered(true)),
            "the later answer lands",
        );
        assert_eq!(decision.await.expect("the parked caller answers"), SlackDraftAnswer::Approve);
    }

    #[test]
    fn answering_a_draft_removes_it() {
        let h = harness();
        let (id, _decision) = h.slack.register_slack_draft(&caller(), draft("acme", "C1"));

        assert!(
            h.slack.resolve_slack_draft(id, &caller(), answered(true)),
            "the draft was waiting",
        );
        assert!(
            !h.slack.resolve_slack_draft(id, &caller(), answered(true)),
            "and is gone once answered",
        );
    }

    /// The draft leaving the registry is the one moment every view has to
    /// hear about: each view keeps its own copy of the draft, and no
    /// other update clears it. The ending rides it, because a view that
    /// did not answer has nothing else to say what happened.
    #[test]
    fn a_resolved_draft_stands_the_views_down() {
        let h = harness();
        let (id, _decision) = h.slack.register_slack_draft(&caller(), draft("acme", "C1"));
        let _ = h.emit.take_updates();

        assert!(
            h.slack.resolve_slack_draft(id, &caller(), answered(true)),
            "the draft was waiting",
        );

        match h.emit.take_updates().as_slice() {
            [SlackUpdate::DraftResolved { key, id: got, ending }] => {
                assert_eq!(key, &caller());
                assert_eq!(*got, id);
                assert!(
                    matches!(ending, SlackDraftEnding::Answered { approved: true }),
                    "the stand-down names the draft's own id and how it ended",
                );
            }
            other => panic!("expected one stand-down, got {other:?}", other = other.len()),
        }
        assert_eq!(
            h.sink.resolved.lock().as_slice(),
            [(caller(), id)],
            "an approval settles the ask through the host's seam",
        );
    }

    /// A send-back is an answer the waiting call has to read: the note is
    /// what it revises from, so the registry hands it through whole and
    /// tells every view the draft went back rather than out.
    #[tokio::test]
    async fn a_sent_back_draft_hands_its_note_to_the_waiting_call() {
        let h = harness();
        let (id, decision) = h.slack.register_slack_draft(&caller(), draft("acme", "C1"));
        let _ = h.emit.take_updates();

        assert!(
            h.slack.resolve_slack_draft(id, &caller(), sent_back("shorten the second line")),
            "the draft was waiting",
        );

        assert_eq!(
            decision.await.expect("the held draft answers"),
            SlackDraftAnswer::SendBack { note: "shorten the second line".to_owned() },
            "the reader's words reach the blocked call whole",
        );
        match h.emit.take_updates().as_slice() {
            [SlackUpdate::DraftResolved { ending, .. }] => {
                assert!(
                    matches!(ending, SlackDraftEnding::SentBack),
                    "and a view that did not answer hears the draft was sent back",
                );
            }
            other => panic!("expected one stand-down, got {}", other.len()),
        }
        assert_eq!(
            h.sink.resolved.lock().as_slice(),
            [(caller(), id)],
            "a send-back settles the ask through the host's seam too",
        );
    }

    /// An answer is only applied by the session the draft was addressed
    /// to; another session naming the id is refused, and the draft stays
    /// waiting for its owner.
    #[test]
    fn another_session_cannot_answer_a_draft_it_was_not_addressed() {
        let h = harness();
        let asker = SessionSlot::thread("TestOrg", "forge", "thread");
        let other = SessionSlot::orchestrator("TestOrg", "forge");
        let (id, _decision) = h.slack.register_slack_draft(&asker, draft("acme", "C1"));

        assert!(
            !h.slack.resolve_slack_draft(id, &other, answered(true)),
            "an answer from another session must be refused",
        );
        assert!(
            h.sink.resolved.lock().is_empty(),
            "a refused answer settles nothing, so the ask stays on the ledger",
        );
        assert!(
            h.slack.resolve_slack_draft(id, &asker, answered(true)),
            "and the draft is still waiting for the session that asked",
        );
    }

    /// The registry at the record read a client takes on reconnect: the
    /// held draft is drawn and counted for the seat that asked, and for no
    /// other.
    #[test]
    fn the_ask_source_reports_the_held_draft() {
        let h = harness();
        let seat = SessionSlot::thread("TestOrg", "forge", "thread");
        let draft = draft("acme", "C1");
        let id = draft.id;
        let (_held, _receiver) = h.slack.register_slack_draft(&seat, draft);

        let asks = AskSource::asks(h.slack.as_ref(), &seat);
        assert!(
            asks.iter().any(|ask| {
                ask.id == id
                    && matches!(&ask.payload, PendingAsk::SlackDraft(draft) if draft.id == id)
            }),
            "the record read carries the held draft",
        );
        assert_eq!(
            AskSource::held(h.slack.as_ref(), &seat),
            vec![(PendingInteractionKind::SlackDraft, 1)],
        );
        assert!(AskSource::asks(h.slack.as_ref(), &caller()).is_empty());
        assert_eq!(AskSource::kinds(h.slack.as_ref()), &[PendingInteractionKind::SlackDraft],);
    }

    /// The auto-subscription lands on whoever asked to be told about
    /// mentions - not the orchestrator, and not whichever session happens to be
    /// active.
    #[test]
    fn the_auto_subscription_lands_on_the_mention_subscriptions_owner() {
        let h = harness();
        h.slack.add_slack_subscription(sub_mentions_for("forge", Some("tester")), true);

        h.slack.auto_subscribe_slack_conversation("acme", "C1", "200.1", Some("general"));

        let added = h.slack.slack_subscriptions_for_project("forge");
        assert!(
            added.iter().any(|sub| sub.team_role.as_deref() == Some("tester")
                && sub.target
                    == SlackSubscriptionTarget::Conversation {
                        id: "C1".to_owned(),
                        name: Some("general".to_owned()),
                        mode: SlackWatchMode::All,
                    }),
            "the conversation lands on the mention subscription's owner: {added:?}",
        );
    }

    /// The mention sweep's label falls back to the conversation id when
    /// Slack omits the name; storing it would render `#C1` and read as
    /// a channel that does not exist.
    #[test]
    fn an_auto_subscription_stores_no_name_when_the_label_is_not_one() {
        let h = harness();
        h.slack.add_slack_subscription(sub_mentions_for("forge", Some("tester")), true);

        assert!(h.slack.auto_subscribe_slack_conversation("acme", "C1", "200.1", Some("C1")));
        assert!(h.slack.auto_subscribe_slack_conversation("acme", "C2", "200.1", Some("")));
        assert!(h.slack.auto_subscribe_slack_conversation("acme", "C3", "200.1", None));

        let named = h
            .slack
            .slack_subscriptions_for_project("forge")
            .into_iter()
            .filter_map(|sub| match sub.target {
                SlackSubscriptionTarget::Conversation { name, .. } => Some(name),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(named.len(), 3, "every record contributed a name slot: {named:?}");
        assert!(
            named.iter().all(Option::is_none),
            "no record invents a name from the id or an empty label: {named:?}",
        );
    }

    /// The delivered message's label is the only name source for a
    /// conversation a mention pulled us into but the user never joined:
    /// `users.conversations` is membership-scoped, so the sweep can never
    /// name that one. Drives the trait seam rather than the helper, so a
    /// `None` handed to it cannot pass unnoticed.
    #[test]
    fn the_auto_subscribe_seam_names_the_pulled_in_conversation() {
        let h = harness();
        h.slack.add_slack_subscription(sub_mentions_for("forge", Some("tester")), true);
        let host = SlackSubsystemHost::new(&h.slack);

        let message = SlackMessage {
            workspace: "acme".to_owned(),
            conversation: "C9".to_owned(),
            conversation_label: "granite-staging-alerts".to_owned(),
            ts: "200.1".to_owned(),
            thread_ts: None,
            user: Some("U9".to_owned()),
            author: None,
            text: "ping".to_owned(),
            parent_user_id: None,
            latest_reply: None,
            edited: None,
            files: Vec::new(),
            deleted: false,
            reaction: None,
        };
        assert!(host.auto_subscribe("acme", &message), "the mention subscribes the conversation");

        let named =
            h.slack.slack_subscriptions_for_project("forge").into_iter().find_map(|sub| match sub
                .target
            {
                SlackSubscriptionTarget::Conversation { id, name, .. } if id == "C9" => Some(name),
                _ => None,
            });
        assert_eq!(
            named,
            Some(Some("granite-staging-alerts".to_owned())),
            "the search hit's label names the conversation at creation",
        );
    }

    /// The guard the doc comment promises: a conversation renamed since it
    /// was subscribed keeps the stored name rather than picking up the
    /// directory's current one.
    #[test]
    fn naming_a_conversation_leaves_an_already_named_record_alone() {
        let h = harness();
        let mut sub = sub_for_conversation("forge", None, "C1");
        sub.target = SlackSubscriptionTarget::Conversation {
            id: "C1".to_owned(),
            name: Some("stale-name".to_owned()),
            mode: SlackWatchMode::All,
        };
        h.slack.add_slack_subscription(sub, true);

        h.slack.name_slack_conversation("acme", "C1", "renamed");

        let name = h.store.subscriptions().into_iter().find_map(|sub| match &sub.target {
            SlackSubscriptionTarget::Conversation { id, name, .. } if id == "C1" => name.clone(),
            _ => None,
        });
        assert_eq!(
            name,
            Some("stale-name".to_owned()),
            "a record that already has a name is never rewritten",
        );
    }

    /// The same conversation id can be watched in two workspaces, so the
    /// heal is scoped to the workspace it was called for.
    #[test]
    fn naming_a_conversation_leaves_another_workspace_alone() {
        let h = harness();
        h.slack.add_slack_subscription(sub_for_conversation("forge", None, "C1"), true);
        let mut other = sub_for_conversation("forge", None, "C1");
        other.id = Uuid::new_v4();
        other.workspace = "beta".to_owned();
        h.slack.add_slack_subscription(other, true);

        h.slack.name_slack_conversation("acme", "C1", "alex-test");

        let named: BTreeMap<String, Option<String>> = h
            .store
            .subscriptions()
            .iter()
            .filter_map(|sub| match &sub.target {
                SlackSubscriptionTarget::Conversation { id, name, .. } if id == "C1" => {
                    Some((sub.workspace.clone(), name.clone()))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            named.get("acme"),
            Some(&Some("alex-test".to_owned())),
            "the named workspace's record is healed",
        );
        assert_eq!(named.get("beta"), Some(&None), "the other workspace's record is untouched");
    }

    /// An ephemeral ad-hoc-thread subscription is in memory only by design,
    /// so healing its name must not write it to the store and resurrect it
    /// on the next boot under a thread label that is gone.
    #[test]
    fn naming_an_ephemeral_conversation_does_not_persist_it() {
        let h = harness();
        h.slack.add_slack_subscription(sub_for_conversation("forge", Some("tester"), "C1"), false);

        h.slack.name_slack_conversation("acme", "C1", "alex-test");

        assert!(
            h.store.subscriptions().is_empty(),
            "an ephemeral record never reaches the store: {:?}",
            h.store.subscriptions(),
        );
        let named =
            h.slack.slack_subscriptions_for_project("forge").into_iter().find_map(|sub| match sub
                .target
            {
                SlackSubscriptionTarget::Conversation { id, name, .. } if id == "C1" => Some(name),
                _ => None,
            });
        assert_eq!(
            named,
            Some(Some("alex-test".to_owned())),
            "the in-memory record still gets its name",
        );
    }

    /// The auto-subscribe seeds only when no cursor exists: the cursor is
    /// shared by every owner watching the conversation, and another
    /// owner's pending window must survive the mention that pulled us in.
    #[test]
    fn an_auto_subscribe_never_resets_another_owners_cursor() {
        let h = harness();
        h.slack.add_slack_subscription(sub_mentions_for("forge", Some("tester")), true);
        h.slack.set_slack_watermark("acme", "C1", "100.0");

        assert!(
            h.slack.auto_subscribe_slack_conversation("acme", "C1", "200.1", None),
            "the conversation is watched by nobody yet, so a record is added",
        );
        assert_eq!(
            h.store.watermark("acme", "C1"),
            Some("100.0".to_owned()),
            "the auto-subscribe never moves another owner's cursor",
        );
    }

    /// A write moves the set a client draws, so the host hears the project
    /// it moved - and only the project a write actually touched.
    #[test]
    fn a_subscription_write_announces_its_project() {
        let h = harness();
        h.slack.add_slack_subscription(sub_for("forge", None), true);
        assert_eq!(h.emit.take_announced(), vec!["forge".to_owned()]);
    }

    #[test]
    fn a_subscription_is_scoped_to_its_project_and_owner() {
        let h = harness();
        h.slack.add_slack_subscription(sub_for("forge", None), true);
        h.slack.add_slack_subscription(sub_for("forge", Some("tester")), true);
        h.slack.add_slack_subscription(sub_for("other", None), true);

        let visible = h.slack.slack_subscriptions_for_project("forge");
        assert_eq!(visible.len(), 2, "another project's subscription must not leak in");
        assert!(visible.iter().any(|s| s.team_role.is_none()));
        assert!(visible.iter().any(|s| s.team_role.as_deref() == Some("tester")));
    }

    #[test]
    fn a_worker_cannot_remove_another_owners_subscription() {
        let h = harness();
        let orchestrator = sub_for("forge", None);
        h.slack.add_slack_subscription(orchestrator.clone(), true);

        assert!(
            h.slack
                .remove_slack_subscription_owned_by("forge", orchestrator.id, Some("tester"))
                .is_none(),
            "a thread must not remove the orchestrator's subscription",
        );
        assert_eq!(
            h.slack.slack_subscriptions_for_project("forge").len(),
            1,
            "a refused removal removes nothing",
        );
        assert!(
            h.slack.remove_slack_subscription_owned_by("forge", orchestrator.id, None).is_some()
        );
        assert!(h.slack.slack_subscriptions_for_project("forge").is_empty());
    }

    #[test]
    fn duplicate_workspace_labels_are_refused() {
        let configs = vec![cfg("acme", "xoxp-test"), cfg("acme", "xoxp-other")];
        let err = SlackWorkspaces::from_config(&configs, &reqwest::Client::new())
            .expect_err("two workspaces sharing a label cannot be addressed apart");
        assert!(err.contains("acme"), "the error has to name the shared label, got: {err}");
    }

    #[test]
    fn an_empty_token_is_refused() {
        let configs = vec![cfg("acme", "")];
        let err = SlackWorkspaces::from_config(&configs, &reqwest::Client::new())
            .expect_err("a blank token would fail on every call");
        assert!(
            err.contains("acme") && err.contains("empty token"),
            "the error has to name the workspace and the missing credential, got: {err}",
        );
    }

    #[test]
    fn an_empty_app_token_is_refused_and_absent_means_polling_only() {
        let empty =
            vec![SlackConfig { app_token: Some(String::new()), ..cfg("acme", "xoxp-test") }];
        let err =
            validate_configs(&empty).expect_err("an empty app token would fail every connection");
        assert!(
            err.contains("acme") && err.contains("empty app_token"),
            "the error names the workspace and the key: {err}",
        );
        validate_configs(&[cfg("acme", "xoxp-test")])
            .expect("no app token is a polling-only workspace, not a mistake");
    }

    /// A notice about a message carries that message's `ts`, so its key has
    /// to differ from the message's own: a reaction or a delete arriving
    /// after the message was delivered must not read as the message itself
    /// and be dropped as already seen.
    #[test]
    fn a_notice_keys_differently_from_its_message() {
        let message = message("D1", "100.1");
        let reaction = SlackMessage {
            reaction: Some(forge_primitives::slack::SlackReaction {
                name: "eyes".to_owned(),
                added: true,
            }),
            ..message.clone()
        };
        let removed = SlackMessage {
            reaction: Some(forge_primitives::slack::SlackReaction {
                name: "eyes".to_owned(),
                added: false,
            }),
            ..message.clone()
        };
        let deleted = SlackMessage { deleted: true, ..message.clone() };
        let key = |message: &SlackMessage| Slack::slack_delivery_key("acme", None, message);
        assert_eq!(key(&message), key(&message.clone()), "the same message keys the same");
        assert_ne!(key(&message), key(&reaction), "a reaction is not the message");
        assert_ne!(key(&reaction), key(&removed), "an added and a removed reaction differ");
        assert_ne!(key(&message), key(&deleted), "a delete is not the message");
    }

    #[test]
    fn an_empty_workspace_label_is_refused() {
        let configs = vec![cfg("", "xoxp-test")];
        let err = SlackWorkspaces::from_config(&configs, &reqwest::Client::new())
            .expect_err("a workspace with no label cannot be addressed at all");
        assert!(
            err.contains("empty workspace label"),
            "the error has to name the label, got: {err}",
        );
    }

    /// **A zero clock is refused at load, and a below-floor clock is
    /// raised.** Zero would spin the pump without sleeping, and anything
    /// under five seconds spends the whole conversation share every pass -
    /// 60 history and 60 reply calls a minute, past Tier 3.
    #[test]
    fn a_zero_poll_interval_is_refused_and_a_short_one_is_clamped() {
        let zero = vec![SlackConfig { poll_seconds: 0, ..cfg("acme", "xoxp-test") }];
        let err = validate_configs(&zero).expect_err("a zero sweep interval is not a preference");
        assert!(
            err.contains("acme") && err.contains("poll_seconds = 0"),
            "the error names the workspace and the key: {err}",
        );

        let zero_dm = vec![SlackConfig { dm_poll_seconds: 0, ..cfg("acme", "xoxp-test") }];
        let err = validate_configs(&zero_dm).expect_err("a zero DM interval is refused too");
        assert!(err.contains("dm_poll_seconds = 0"), "the error names the key: {err}");

        let short = SlackConfig { poll_seconds: 1, dm_poll_seconds: 1, ..cfg("acme", "xoxp-test") };
        assert_eq!(
            pump_intervals(Some(&short)),
            (MIN_POLL_SECONDS, MIN_DM_POLL_SECONDS),
            "a below-floor clock is raised to its floor",
        );
        let slow =
            SlackConfig { poll_seconds: 30, dm_poll_seconds: 150, ..cfg("acme", "xoxp-test") };
        assert_eq!(
            pump_intervals(Some(&slow)),
            (30, 150),
            "a configured clock above the floor is kept"
        );
        assert_eq!(
            pump_intervals(None),
            (DEFAULT_POLL_SECONDS, DEFAULT_DM_POLL_SECONDS),
            "no entry keeps the defaults",
        );
    }

    /// The idle window is the workspace's own. Both sides of it are
    /// exercised at a distance the 14-day default would get wrong in
    /// opposite directions.
    #[test]
    fn a_workspace_configured_idle_window_is_what_the_prune_uses() {
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .expect("past the epoch")
            .as_secs();
        let days_ago = |days: u64| format!("{}.{:06}", now - days * 24 * 60 * 60, 0);

        for (window, kept) in [(30_u64, 1_usize), (7, 0)] {
            let h = harness_with(vec![SlackConfig {
                thread_idle_days: window,
                ..cfg("acme", "xoxp-test")
            }]);
            h.slack.add_slack_subscription(sub_for_conversation("forge", None, "C1"), true);
            let host = SlackSubsystemHost::new(&h.slack);
            host.follow_thread("acme", "C1", &days_ago(20), owner("forge", None), &days_ago(20));

            assert_eq!(
                host.followed_threads("acme", "C1").len(),
                kept,
                "a thread quiet for 20 days under a {window}-day window",
            );
        }
    }

    /// The stale threshold is the workspace's own, and a workspace with no
    /// entry keeps the default.
    #[test]
    fn a_workspace_configures_its_own_stale_age() {
        let h =
            harness_with(vec![SlackConfig { stale_after_hours: 6, ..cfg("acme", "xoxp-test") }]);

        assert_eq!(h.slack.slack_stale_after("acme"), Duration::from_secs(6 * 3_600));
        assert_eq!(
            h.slack.slack_stale_after("gone"),
            Duration::from_secs(DEFAULT_STALE_AFTER_HOURS * 3_600),
            "a workspace with no entry keeps the default",
        );
    }

    /// A thread a delivered message anchors is tracked from the caller's
    /// `since`, owned once per session even when both followed it.
    #[test]
    fn a_followed_thread_starts_at_the_callers_since_and_gains_its_owner_once() {
        let (host, slack, _store) = host_with_c1_subscriber("forge", Some("tester"));
        let parent = recent_ts();

        host.follow_thread("acme", "C1", &parent, owner("forge", Some("tester")), &parent);
        host.follow_thread("acme", "C1", &parent, owner("forge", Some("tester")), &parent);

        let threads = host.followed_threads("acme", "C1");
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0].parent_ts, parent);
        assert_eq!(threads[0].owners, vec![owner("forge", Some("tester"))]);
        assert_eq!(
            host.thread_watermark("acme", "C1", &parent).expect("read"),
            Some(parent.clone()),
            "a new thread starts at the caller's since",
        );

        // A second session following the same thread joins the record
        // rather than resetting it.
        slack.add_slack_subscription(sub_for_conversation("other", None, "C1"), true);
        host.follow_thread("acme", "C1", &parent, owner("other", None), &recent_ts());
        let threads = host.followed_threads("acme", "C1");
        assert_eq!(threads[0].owners.len(), 2, "the second owner is added");
        assert_eq!(
            host.thread_watermark("acme", "C1", &parent).expect("read"),
            Some(parent),
            "joining a thread does not move its cursor",
        );
    }

    /// **A follower's read and write are one critical section.** Thirty-two
    /// sessions follow the same thread at once and every owner must survive.
    /// The store's `thread` read is widened, so the two-call pair the port
    /// replaced (read, then write) loses owners to the interleaving while one
    /// guarded update cannot.
    ///
    /// Mutant: restore `thread` + `set_thread` in `follow_slack_thread` and
    /// this reddens.
    #[test]
    fn concurrent_followers_keep_every_owner() {
        let h = harness();
        h.store.slow_read.store(true, Ordering::SeqCst);
        let parent = recent_ts();
        let since = recent_ts();
        std::thread::scope(|scope| {
            for index in 0..32 {
                let slack = Arc::clone(&h.slack);
                let parent = parent.clone();
                let since = since.clone();
                scope.spawn(move || {
                    slack.follow_slack_thread(
                        "acme",
                        "C1",
                        &parent,
                        &anchor("forge", Some(&format!("w{index}"))),
                        &since,
                    );
                });
            }
        });
        h.store.slow_read.store(false, Ordering::SeqCst);

        let row = h.store.thread("acme", "C1", &parent).expect("the row was written");
        assert_eq!(row.owners.len(), 32, "every follower's owner survives the read-modify-write");
    }

    /// **A prune's per-row work re-reads the row.** The listing is only the
    /// set of keys: a follow landing between the listing and the per-row
    /// update must keep its owner. The fake adds an owner to the store right
    /// after a workspace-wide listing is cloned, which is exactly that
    /// window; the two-call shape (list, filter the copy, write the copy
    /// back) loses it.
    ///
    /// Mutant: write the listing's copy back in `prune_slack_threads` and
    /// this reddens.
    #[test]
    fn a_prune_racing_a_follow_keeps_the_owner_it_added() {
        let h = harness();
        h.slack.add_slack_subscription(sub_for_conversation("forge", Some("a"), "C1"), true);
        h.slack.add_slack_subscription(sub_for_conversation("forge", Some("b"), "C1"), true);
        let parent = recent_ts();
        h.slack.follow_slack_thread("acme", "C1", &parent, &anchor("forge", Some("a")), &parent);
        // c is followed but subscribes to nothing, so the prune has a reason
        // to write the row; b's follow lands after the listing is taken.
        h.slack.follow_slack_thread("acme", "C1", &parent, &anchor("forge", Some("c")), &parent);
        *h.store.follow_during_list.lock() =
            Some((("acme".to_owned(), "C1".to_owned(), parent.clone()), owner("forge", Some("b"))));

        h.slack.prune_slack_threads("acme");

        let row = h.store.thread("acme", "C1", &parent).expect("the row survives");
        assert!(
            row.owners.contains(&owner("forge", Some("b"))),
            "the prune must not write back a listing taken before the follow: {:?}",
            row.owners,
        );
        assert!(
            !row.owners.contains(&owner("forge", Some("c"))),
            "and it still prunes the owner with no subscription",
        );
    }

    /// **A name heal re-reads the row it writes.** The fake removes the
    /// stored row the next time a per-call listing is taken, standing in for
    /// an unsubscribe landing between the old heal's read of the durable set
    /// and its write. The guarded update never takes that read, so it cannot
    /// resurrect the row; the two-call heal could, and a thread-owned row
    /// resurrected at the next boot is a delivery that falls through to the
    /// orchestrator.
    ///
    /// The listing count pins the shape: the guarded heal takes the durable
    /// read zero times. The resurrection branch below is the two-call
    /// mutant's outcome and says nothing about a heal that wrote no name;
    /// the successful-heal tests pin that write.
    ///
    /// Mutant: restore `list_subscriptions` + `insert_subscription` in
    /// `name_slack_conversation` and this reddens.
    #[test]
    fn a_name_heal_racing_an_unsubscribe_does_not_resurrect_the_row() {
        let h = harness();
        h.slack.add_slack_subscription(sub_for_conversation("forge", None, "C1"), true);
        h.store.remove_on_next_list.store(true, Ordering::SeqCst);

        h.slack.name_slack_conversation("acme", "C1", "general");

        assert_eq!(
            h.store.list_calls.load(Ordering::SeqCst),
            0,
            "the guarded heal writes the row through update_subscription, never a listing",
        );
        if h.store.removed_on_list.load(Ordering::SeqCst) {
            assert!(
                h.store.subscriptions().is_empty(),
                "the heal must not re-insert a row the unsubscribe took",
            );
        } else {
            let stored = h.store.subscriptions();
            assert_eq!(stored.len(), 1, "the guarded heal updated the row in place");
            let name = stored.iter().find_map(|sub| match &sub.target {
                SlackSubscriptionTarget::Conversation { id, name, .. } if id == "C1" => {
                    name.clone()
                }
                _ => None,
            });
            assert_eq!(name.as_deref(), Some("general"), "and it is the name the heal wrote");
        }
    }

    /// **A legacy row's edit-stamp seed is a read-modify-write too.** The
    /// seed only writes when the row has no stamp, which is the one thread
    /// write still done as a read followed by a whole-record write. The fake
    /// lands an owner from a guarded follow on the seed's own row read -
    /// before a guarded update's clone, so its closure keeps the owner, or
    /// after a plain read's clone, so the whole-record write that follows
    /// erases it.
    ///
    /// The stamped-row fast path reads the row first, so the follow is armed
    /// on the second read: the one the seed itself makes.
    ///
    /// Mutant: restore `thread` + `set_thread` in
    /// `slack_thread_edit_watermark` and this reddens.
    #[test]
    fn a_legacy_thread_seeding_its_edit_stamp_keeps_a_concurrent_owner() {
        let h = harness();
        let parent = recent_ts();
        h.store.inner.lock().threads.insert(
            ("acme".to_owned(), "C1".to_owned(), parent.clone()),
            SlackThreadRecord {
                cursor: parent.clone(),
                generation: 0,
                dm_class: None,
                edit_watermark: None,
                anchors: Vec::new(),
                owners: vec![owner("forge", Some("a"))],
                participants: Vec::new(),
                participating: false,
            },
        );
        *h.store.follow_during_thread.lock() =
            Some((("acme".to_owned(), "C1".to_owned(), parent.clone()), owner("forge", Some("b"))));
        h.store.follow_at_read.store(2, Ordering::SeqCst);

        assert_eq!(
            h.slack.slack_thread_edit_watermark("acme", "C1", &parent).as_deref(),
            Some(parent.as_str()),
            "a legacy row reads its cursor as its stamp",
        );

        let row = h.store.thread("acme", "C1", &parent).expect("the row survives");
        assert!(
            row.owners.contains(&owner("forge", Some("b"))),
            "the follow that landed inside the seed must survive: {:?}",
            row.owners,
        );
        assert_eq!(
            row.edit_watermark.as_deref(),
            Some(parent.as_str()),
            "and the seed is written on the same row",
        );
    }

    /// A stamped row answers from the read without a write. The seed exists
    /// only for a row that predates the field.
    ///
    /// Mutant: drop the stamped-row early return in
    /// `slack_thread_edit_watermark` and the write counter moves.
    #[test]
    fn a_stamped_thread_reads_its_stamp_without_writing_the_row() {
        let h = harness();
        let parent = recent_ts();
        h.store.inner.lock().threads.insert(
            ("acme".to_owned(), "C1".to_owned(), parent.clone()),
            SlackThreadRecord {
                cursor: parent.clone(),
                generation: 0,
                dm_class: None,
                edit_watermark: Some("900.0".to_owned()),
                anchors: Vec::new(),
                owners: vec![owner("forge", Some("a"))],
                participants: Vec::new(),
                participating: false,
            },
        );

        assert_eq!(
            h.slack.slack_thread_edit_watermark("acme", "C1", &parent).as_deref(),
            Some("900.0"),
            "the row's own stamp is the answer",
        );
        assert_eq!(
            h.store.thread_writes.load(Ordering::SeqCst),
            0,
            "a stamp the row already carries must not be written back",
        );
    }

    /// **An update that changes nothing is not written.** The probe
    /// **A delivery read that cannot answer reads as "not delivered".** The
    /// host used to swallow the store's error with `.ok()`; the miss is a
    /// possible duplicate, which the delivery memory absorbs, and the
    /// failure is worth one line per episode - this drives that arm.
    #[test]
    fn a_failed_thread_delivery_read_answers_none() {
        let (host, slack, store) = host_with_c1_subscriber("forge", None);
        store.fail_thread_delivery_reads.store(true, Ordering::SeqCst);

        assert_eq!(
            host.thread_delivery("acme", "C1", "100.0", &owner("forge", None)),
            None,
            "a store that cannot answer reads as not delivered",
        );
        // The reporting guard is part of the fix: the failure is worth one
        // line per process, recorded in the mark-failure set.
        assert!(
            slack.slack_sweep_mark_failures.lock().contains(&(
                "acme".to_owned(),
                "thread-delivery".to_owned(),
                "read".to_owned(),
            )),
            "the first failed read reports itself once",
        );
        assert_eq!(
            host.thread_delivery("acme", "C1", "100.0", &owner("forge", None)),
            None,
            "and the repeated read answers the same, behind the once-per-process line",
        );
    }

    /// **A warn line that claims a problem names what it is about.** One of
    /// the lines this pass gave identity fields is pinned: a reader acting
    /// on it needs the workspace and the thread, not only the error.
    #[test]
    fn a_thread_warn_line_carries_its_identity_fields() {
        let (_host, slack, store) = host_with_c1_subscriber("forge", None);
        store.fail_thread_writes.store(true, Ordering::SeqCst);

        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_max_level(tracing::Level::WARN)
            .with_ansi(false)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        // The seed must be recent, or the idle window refuses the row before
        // any write is attempted.
        let since = recent_ts();
        slack.follow_slack_thread("acme", "C1", "100.0", &anchor("forge", None), &since);

        let log = String::from_utf8_lossy(&capture.0.lock()).into_owned();
        assert!(log.contains("slack_follow_thread_write_failed"), "the line fires: {log}");
        assert!(log.contains("workspace=\"acme\""), "the line names the workspace: {log}");
        assert!(log.contains("conversation=\"C1\""), "the line names the conversation: {log}");
        assert!(log.contains("parent=100.0"), "the line names the thread: {log}");
    }

    /// **A dead mention-set read reports once, then at debug.** The mention
    /// sweep runs every fifteen seconds; a store that cannot answer would
    /// otherwise produce about 240 warn lines an hour.
    #[test]
    fn a_failing_mention_set_read_warns_once_and_repeats_at_debug() {
        let h = harness();
        h.store.fail_mention_reads.store(true, Ordering::SeqCst);

        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        assert!(h.slack.slack_mention_delivered("acme").is_empty());
        assert!(h.slack.slack_mention_delivered("acme").is_empty());

        let log = String::from_utf8_lossy(&capture.0.lock()).into_owned();
        let level_lines = |level: &str| {
            log.lines()
                .filter(|line| {
                    line.contains(level) && line.contains("slack_mention_delivered_read_failed")
                })
                .count()
        };
        assert_eq!(level_lines("WARN"), 1, "one warn line across two failing reads: {log}");
        assert_eq!(level_lines("DEBUG"), 1, "the repeat is reported at debug: {log}");
        let repeat = log
            .lines()
            .find(|line| {
                line.contains("DEBUG") && line.contains("slack_mention_delivered_read_failed")
            })
            .unwrap_or_else(|| panic!("the repeat line: {log}"));
        assert!(
            repeat.contains("forge_tools::slack::budget"),
            "the repeat is on the target the defaults keep at debug: {repeat}",
        );
    }

    /// **A failed workspace-wide thread read names its cause.** The prune
    /// path's line used to say only that the read failed.
    #[test]
    fn a_failed_thread_listing_logs_its_cause() {
        let h = harness();
        h.store.fail_thread_listing.store(true, Ordering::SeqCst);

        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_max_level(tracing::Level::WARN)
            .with_ansi(false)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        h.slack.prune_slack_threads("acme");

        let log = String::from_utf8_lossy(&capture.0.lock()).into_owned();
        assert!(log.contains("slack_threads_for_prune_unreadable"), "the line fires: {log}");
        assert!(log.contains("error="), "the line carries the cause: {log}");
    }

    /// **The lock wait is the whole walk bound, not a request timeout.** The
    /// walk behind the lock can legitimately page for its budget plus one
    /// request; a 31 s wait would time out a concurrent caller behind a
    /// healthy walk. The waiter still ends at the bound.
    #[tokio::test(start_paused = true)]
    async fn a_listing_wait_holds_for_the_walk_bound() {
        let h = harness();
        let api = Arc::new(CountingApi::default());
        let walk = {
            let mut walks = h.slack.slack_conversation_walks.lock().await;
            Arc::clone(
                walks
                    .entry("acme".to_owned())
                    .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
            )
        };
        let held = walk.lock().await;
        let walk_bound = CONVERSATION_WALK_TIMEOUT + REQUEST_TIMEOUT + WALK_TIMEOUT_MARGIN;
        let waiter = {
            let slack = Arc::clone(&h.slack);
            let api = Arc::clone(&api);
            tokio::spawn(async move { slack.list_conversations_cached(api.as_ref(), "acme").await })
        };
        tokio::task::yield_now().await;

        tokio::time::advance(walk_bound).await;
        assert!(
            !waiter.is_finished(),
            "a waiter survives the whole walk bound, where a 31 s wait would have failed it",
        );
        tokio::time::advance(Duration::from_secs(2)).await;
        let outcome = waiter.await.expect("the task ends");
        assert!(outcome.is_err(), "and it is released at the bound");
        drop(held);
    }

    /// **A waiter on a held listing lock times out instead of wedging.** The
    /// production path normally sees the walk's own timeout drop the guard
    /// first; this drives the wait arm directly by holding the lock.
    #[tokio::test(start_paused = true)]
    async fn a_listing_walk_waiting_on_a_held_lock_times_out() {
        let h = harness();
        let api = Arc::new(CountingApi::default());
        let walk = {
            let mut walks = h.slack.slack_conversation_walks.lock().await;
            Arc::clone(
                walks
                    .entry("acme".to_owned())
                    .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
            )
        };
        let held = walk.lock().await;

        let stalled = h.slack.list_conversations_cached(api.as_ref(), "acme").await;
        assert!(stalled.is_err(), "the waiter times out on the held lock");

        drop(held);
        let after = h
            .slack
            .list_conversations_cached(api.as_ref(), "acme")
            .await
            .expect("the lock was released and the next walk succeeds");
        assert_eq!(after.pages, 1, "the next walk is a real walk");
    }

    /// **A thread cursor write never creates a row and never lands on a
    /// re-created one.** The walk writes only the row it listed, and a
    /// freshly followed row carries a clock-seeded generation.
    #[test]
    fn a_thread_cursor_write_is_bound_to_the_row_the_walk_listed() {
        let h = harness();
        h.slack.set_slack_thread_watermark("acme", "C1", "100.0", "5.0", 1, &[]);
        assert!(h.store.thread("acme", "C1", "100.0").is_none(), "no row is created");

        let since = recent_ts();
        h.slack.follow_slack_thread("acme", "C1", "100.0", &anchor("forge", None), &since);
        let row = h.store.thread("acme", "C1", "100.0").expect("the row");
        let generation = row.generation;
        assert!(generation > 0, "a freshly followed row's generation is nonzero");
        let destinations = row.owners.clone();

        h.slack.set_slack_thread_watermark(
            "acme",
            "C1",
            "100.0",
            "6.0",
            generation + 1,
            &destinations,
        );
        assert_eq!(
            h.store.thread("acme", "C1", "100.0").expect("the row").cursor,
            since,
            "a stale generation is refused",
        );
        h.slack.set_slack_thread_watermark("acme", "C1", "100.0", "7.0", generation, &destinations);
        assert_eq!(
            h.store.thread("acme", "C1", "100.0").expect("the row").cursor,
            "7.0",
            "the row's own generation writes",
        );
    }

    /// **The class write reports once per process, then at debug.**
    #[test]
    fn a_failing_class_write_warns_once_and_repeats_at_debug() {
        let h = harness();
        let since = recent_ts();
        h.slack.follow_slack_thread("acme", "C1", "100.0", &anchor("forge", None), &since);
        h.store.fail_thread_writes.store(true, Ordering::SeqCst);

        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        h.slack.mark_slack_thread_dm_class("acme", "C1", "100.0", true);
        h.slack.mark_slack_thread_dm_class("acme", "C1", "100.0", true);

        let log = String::from_utf8_lossy(&capture.0.lock()).into_owned();
        let level_lines = |level: &str| {
            log.lines()
                .filter(|line| {
                    line.contains(level) && line.contains("slack_thread_class_write_failed")
                })
                .count()
        };
        assert_eq!(level_lines("WARN"), 1, "one warn line across two failing writes: {log}");
        assert_eq!(level_lines("DEBUG"), 1, "the repeat is reported at debug: {log}");
        // The identity is asserted on the level's own line: a whole-log
        // match would be satisfied by the other level's line.
        let warn_line = log
            .lines()
            .find(|line| line.contains("WARN") && line.contains("slack_thread_class_write_failed"))
            .unwrap_or_else(|| panic!("the warn line: {log}"));
        assert!(
            warn_line.contains("workspace=\"acme\""),
            "the warn names the workspace: {warn_line}",
        );
        assert!(warn_line.contains("conversation=\"C1\""), "the conversation: {warn_line}");
        assert!(warn_line.contains("parent=100.0"), "and the thread: {warn_line}");
        let repeat_line = log
            .lines()
            .find(|line| line.contains("DEBUG") && line.contains("slack_thread_class_write_failed"))
            .unwrap_or_else(|| panic!("the repeat line: {log}"));
        assert!(
            repeat_line.contains("conversation=\"C1\""),
            "the repeat names the conversation too: {repeat_line}",
        );
        assert!(repeat_line.contains("parent=100.0"), "and the thread: {repeat_line}");
    }

    /// **A thread's unnamed-class clock is cleared when the row is forgotten
    /// or classified.** A stale first sight would read as an expired hold
    /// for a re-created row and let its first partial read persist a page
    /// cursor ahead of undelivered replies.
    #[test]
    fn forgetting_or_classifying_a_thread_clears_its_unclassified_clock() {
        let h = harness();
        assert!(h.slack.unclassified_thread_age("acme", "C1", "100.0").is_none(), "first sight");
        assert!(
            h.slack.unclassified_thread_age("acme", "C1", "100.0").is_some(),
            "the clock is running",
        );
        h.slack.forget_thread_clocks("acme", "C1", "100.0", 0);
        assert!(
            h.slack.unclassified_thread_age("acme", "C1", "100.0").is_none(),
            "forgetting the thread clears its first sight",
        );

        assert!(h.slack.unclassified_thread_age("acme", "C1", "200.0").is_none(), "first sight");
        let since = recent_ts();
        h.slack.follow_slack_thread("acme", "C1", "200.0", &anchor("forge", None), &since);
        h.slack.mark_slack_thread_dm_class("acme", "C1", "200.0", true);
        assert!(
            h.slack.unclassified_thread_age("acme", "C1", "200.0").is_none(),
            "a classified thread's first sight is cleared",
        );
    }

    /// **A created row's first-sight hold starts fresh.** A stale first
    /// sight left under the key would read as an expired hold for the new
    /// row and let its first partial read persist a page cursor ahead of
    /// replies nobody has delivered.
    #[tokio::test]
    async fn a_created_row_clears_the_stale_first_sight() {
        let h = harness();
        assert!(h.slack.unclassified_thread_age("acme", "C1", "100.0").is_none(), "first sight");
        let since = recent_ts();
        h.slack.follow_slack_thread("acme", "C1", "100.0", &anchor("forge", None), &since);
        assert!(
            h.slack.unclassified_thread_age("acme", "C1", "100.0").is_none(),
            "the follow's created row starts its hold fresh",
        );

        assert!(h.slack.unclassified_thread_age("acme", "C1", "200.0").is_none(), "first sight");
        h.slack.join_slack_thread("acme", "C1", "200.0", &owner("forge", Some("tester")), "250.0");
        assert!(
            h.slack.unclassified_thread_age("acme", "C1", "200.0").is_none(),
            "the join's created row starts its hold fresh",
        );
    }

    /// **The cursor-write warn names its cause and repeats at debug.**
    #[test]
    fn a_failing_cursor_write_warns_once_and_repeats_at_debug() {
        let h = harness();
        let since = recent_ts();
        h.slack.follow_slack_thread("acme", "C1", "100.0", &anchor("forge", None), &since);
        let row = h.store.thread("acme", "C1", "100.0").expect("the row the follow created");
        let generation = row.generation;
        let destinations = row.owners.clone();
        h.store.fail_thread_writes.store(true, Ordering::SeqCst);

        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        h.slack.set_slack_thread_watermark("acme", "C1", "100.0", "6.0", generation, &destinations);
        h.slack.set_slack_thread_watermark("acme", "C1", "100.0", "7.0", generation, &destinations);

        let log = String::from_utf8_lossy(&capture.0.lock()).into_owned();
        let level_lines = |level: &str| {
            log.lines()
                .filter(|line| {
                    line.contains(level) && line.contains("slack_thread_cursor_write_failed")
                })
                .count()
        };
        assert_eq!(level_lines("WARN"), 1, "one warn line across two failing writes: {log}");
        assert_eq!(level_lines("DEBUG"), 1, "the repeat is reported at debug: {log}");
        assert!(log.contains("workspace=\"acme\""), "the line names the workspace: {log}");
        assert!(log.contains("conversation=\"C1\""), "the line names the conversation: {log}");
        assert!(log.contains("parent=100.0"), "and the thread: {log}");
    }

    /// **A failed clock row read is named once, then at debug.** Both
    /// read-side clocks answer no clock on a store error; silencing that
    /// would hide the whole-read backoff being defeated and a first walk
    /// being judged a tail read.
    #[test]
    fn a_failing_clock_row_read_warns_once_and_repeats_at_debug() {
        let (host, slack, store) = host_with_c1_subscriber("forge", Some("tester"));
        let parent = recent_ts();
        slack.follow_slack_thread("acme", "C1", &parent, &anchor("forge", Some("tester")), &parent);
        let generation = store.thread("acme", "C1", &parent).expect("the row").generation;
        // Both clocks must hold an entry before the failing reads, or their
        // lookups answer without ever reaching the store.
        host.mark_thread_full_read("acme", "C1", &parent, Instant::now(), generation);
        store.fail_thread_reads.store(true, Ordering::SeqCst);

        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        assert!(
            !host.thread_first_walk("acme", "C1", &parent),
            "a store error is not a first walk",
        );
        assert!(
            host.thread_full_read_at("acme", "C1", &parent).is_none(),
            "nor a whole-read stamp",
        );
        assert!(
            !host.thread_first_walk("acme", "C1", &parent),
            "the second failing read of the process",
        );
        // The write-side stamp and the clear read the row through the same
        // arm; both report through it rather than writing blind.
        host.mark_thread_full_read("acme", "C1", &parent, Instant::now(), generation);
        host.clear_thread_first_walk("acme", "C1", &parent, generation);

        let log = String::from_utf8_lossy(&capture.0.lock()).into_owned();
        let level_lines = |level: &str| {
            log.lines()
                .filter(|line| {
                    line.contains(level) && line.contains("slack_thread_clock_row_read_failed")
                })
                .count()
        };
        assert_eq!(level_lines("WARN"), 1, "one warn across the failing reads: {log}");
        assert_eq!(level_lines("DEBUG"), 4, "every repeat is reported at debug: {log}");
        let warn_line = log
            .lines()
            .find(|line| {
                line.contains("WARN") && line.contains("slack_thread_clock_row_read_failed")
            })
            .unwrap_or_else(|| panic!("the warn line: {log}"));
        assert!(
            warn_line.contains("workspace=\"acme\""),
            "the warn names the workspace: {warn_line}",
        );
        assert!(warn_line.contains("conversation=\"C1\""), "the conversation: {warn_line}");
        assert!(warn_line.contains(&format!("parent={parent}")), "and the thread: {warn_line}");
        let repeat_line = log
            .lines()
            .find(|line| {
                line.contains("DEBUG") && line.contains("slack_thread_clock_row_read_failed")
            })
            .unwrap_or_else(|| panic!("the repeat line: {log}"));
        assert!(
            repeat_line.contains(&format!("parent={parent}")),
            "the repeat names the thread too: {repeat_line}",
        );
        assert!(
            repeat_line.contains("forge_tools::slack::budget"),
            "the repeat is on the target the defaults keep at debug: {repeat_line}",
        );
    }
    /// **An idle participating row survives, and no drop line fires.** The
    /// row is kept on the thread clock's budget (#3192.3); the drop line is
    /// for the two shapes that still remove one - empty, or teardown
    /// stripping its last participant - and an aged row is not one.
    #[test]
    fn an_idle_participating_row_survives_without_a_drop_line() {
        let h = harness();
        let stale_cursor = format!("{}.000000", now_secs().saturating_sub(60 * 86_400));
        h.store.inner.lock().threads.insert(
            ("acme".to_owned(), "C1".to_owned(), "100.0".to_owned()),
            SlackThreadRecord {
                cursor: stale_cursor.clone(),
                generation: 0,
                dm_class: Some(true),
                edit_watermark: None,
                anchors: Vec::new(),
                owners: Vec::new(),
                participants: vec![owner("forge", Some("tester"))],
                participating: true,
            },
        );

        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_max_level(tracing::Level::INFO)
            .with_ansi(false)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        let threads = h.slack.slack_followed_threads("acme", "C1");

        assert!(
            threads.iter().any(|thread| thread.parent_ts == "100.0"),
            "the aged participating row is kept: {threads:?}",
        );
        let log = String::from_utf8_lossy(&capture.0.lock()).into_owned();
        assert!(
            !log.contains("slack_participating_thread_dropped"),
            "nothing was dropped, so nothing is named: {log}",
        );
    }

    /// **Every site that removes a participating row names the drop.** The
    /// listing's idle branch was the first to carry the line; teardown
    /// stripping a row's last participant, and the listing pruning an empty
    /// one, are the same permanent loss for the user and stayed silent.
    #[tokio::test]
    async fn every_site_that_drops_a_participating_row_names_it() {
        let h = harness();
        let parent = recent_ts();
        let seat = owner("forge", Some("a"));
        // The join creates a participating row whose only member is the
        // joining seat: no owner, one participant.
        h.slack.join_slack_thread("acme", "C1", &parent, &seat, "150.0");

        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_max_level(tracing::Level::INFO)
            .with_ansi(false)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        // Teardown strips the row's only participant and deletes it.
        h.slack.remove_slack_subscriptions_for_worker("forge", "a");

        // A participating row already empty is the listing's own empty
        // branch, the other site that removes one.
        let empty = recent_ts();
        h.store.inner.lock().threads.insert(
            ("acme".to_owned(), "C1".to_owned(), empty.clone()),
            SlackThreadRecord {
                cursor: empty.clone(),
                generation: 0,
                dm_class: None,
                edit_watermark: None,
                anchors: Vec::new(),
                owners: Vec::new(),
                participants: Vec::new(),
                participating: true,
            },
        );
        let _ = h.slack.slack_followed_threads("acme", "C1");

        let log = String::from_utf8_lossy(&capture.0.lock()).into_owned();
        let lines: Vec<&str> = log
            .lines()
            .filter(|line| line.contains("slack_participating_thread_dropped"))
            .collect();
        assert_eq!(lines.len(), 2, "both drops are named: {log}");
        let teardown = lines
            .iter()
            .find(|line| line.contains(&format!("parent={parent}")))
            .unwrap_or_else(|| panic!("the teardown drop is named: {log}"));
        assert!(teardown.contains("INFO"), "at info: {teardown}");
        assert!(teardown.contains("workspace=\"acme\""), "the workspace: {teardown}");
        assert!(teardown.contains("conversation=\"C1\""), "the conversation: {teardown}");
        assert!(
            teardown.contains("no owners or participants"),
            "with the empty wording: {teardown}",
        );
        let listing = lines
            .iter()
            .find(|line| line.contains(&format!("parent={empty}")))
            .unwrap_or_else(|| panic!("the listing's empty drop is named: {log}"));
        assert!(
            listing.contains("no owners or participants"),
            "with the empty wording too: {listing}",
        );
        assert!(listing.contains(&format!("cursor={empty}")), "its cursor: {listing}");
    }

    /// **The prune names the empty participating drop, and only that.** A
    /// row that lost its last owner and participant is a permanent loss for
    /// the user and names itself; a row that merely aged out is kept on the
    /// thread clock's budget (#3192.3), so no idle shape remains to name.
    #[test]
    fn the_prune_names_the_empty_participating_drop() {
        let h = harness();
        let stale_cursor = format!("{}.000000", now_secs().saturating_sub(60 * 86_400));
        h.store.inner.lock().threads.insert(
            ("acme".to_owned(), "C1".to_owned(), "100.0".to_owned()),
            SlackThreadRecord {
                cursor: stale_cursor.clone(),
                generation: 0,
                dm_class: None,
                edit_watermark: None,
                anchors: Vec::new(),
                owners: Vec::new(),
                participants: vec![owner("forge", Some("tester"))],
                participating: true,
            },
        );
        let empty_cursor = recent_ts();
        h.store.inner.lock().threads.insert(
            ("acme".to_owned(), "C1".to_owned(), "200.0".to_owned()),
            SlackThreadRecord {
                cursor: empty_cursor.clone(),
                generation: 0,
                dm_class: None,
                edit_watermark: None,
                anchors: Vec::new(),
                owners: Vec::new(),
                participants: Vec::new(),
                participating: true,
            },
        );

        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_max_level(tracing::Level::INFO)
            .with_ansi(false)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        h.slack.prune_slack_threads("acme");

        let log = String::from_utf8_lossy(&capture.0.lock()).into_owned();
        let lines: Vec<&str> = log
            .lines()
            .filter(|line| line.contains("slack_participating_thread_dropped"))
            .collect();
        assert_eq!(lines.len(), 1, "only the empty drop is named: {log}");
        let empty = lines
            .iter()
            .find(|line| line.contains("parent=200.0"))
            .unwrap_or_else(|| panic!("the empty drop is named: {log}"));
        assert!(empty.contains("no owners or participants"), "with the empty wording: {empty}");
        assert!(!log.contains("parent=100.0"), "the aged row survives, so it is not named: {log}");
    }

    /// **The thread clocks refuse a replaced row.** A stale walk's backoff
    /// must not suppress the new row's first whole read, and its clear must
    /// not drop the first-walk mark the follow just set.
    #[test]
    fn the_thread_clocks_refuse_a_replaced_row() {
        let (host, slack, store) = host_with_c1_subscriber("forge", Some("tester"));
        let parent = recent_ts();
        slack.follow_slack_thread("acme", "C1", &parent, &anchor("forge", Some("tester")), &parent);
        let generation = store.thread("acme", "C1", &parent).expect("the row").generation;
        let key = ("acme".to_owned(), "C1".to_owned(), parent.clone());

        // Seed the maps directly: the guarded writes refuse a stale
        // generation themselves, so only entries planted behind them
        // exercise the READ-side comparisons this test is about.
        slack.slack_thread_full_reads.lock().insert(key.clone(), (generation + 1, Instant::now()));
        slack.slack_thread_first_walks.lock().insert(key.clone(), generation + 1);
        assert!(
            host.thread_full_read_at("acme", "C1", &parent).is_none(),
            "a stamp bound to another generation is refused",
        );
        assert!(
            !host.thread_first_walk("acme", "C1", &parent),
            "as is a first-walk mark bound to another generation",
        );
        host.clear_thread_first_walk("acme", "C1", &parent, generation);
        assert_eq!(
            slack.slack_thread_first_walks.lock().get(&key).copied(),
            Some(generation + 1),
            "and a stale walk cannot clear the other generation's mark",
        );

        // The stale entry stays (a later generation owns it), so the row's
        // own write is exercised from a clean map.
        slack.slack_thread_full_reads.lock().remove(&key);
        host.mark_thread_full_read("acme", "C1", &parent, Instant::now(), generation);
        slack.slack_thread_first_walks.lock().insert(key.clone(), generation);
        assert!(
            host.thread_full_read_at("acme", "C1", &parent).is_some(),
            "the row's own stamp is honoured",
        );
        assert!(host.thread_first_walk("acme", "C1", &parent), "and its own mark");
        host.clear_thread_first_walk("acme", "C1", &parent, generation);
        assert!(!host.thread_first_walk("acme", "C1", &parent), "clear removes the row's own mark");
    }

    /// **Every clock insert keeps a later generation's entry.** A follow
    /// that re-created the row between a read and an insert owns the key; a
    /// stale write must not replace its mark or stamp, and a stale forget
    /// must not wipe its first-walk mark.
    #[test]
    fn the_clock_inserts_and_forgets_keep_a_later_generations_entry() {
        let (host, slack, store) = host_with_c1_subscriber("forge", Some("tester"));
        let parent = recent_ts();
        slack.follow_slack_thread("acme", "C1", &parent, &anchor("forge", Some("tester")), &parent);
        let key = ("acme".to_owned(), "C1".to_owned(), parent.clone());
        let generation = store.thread("acme", "C1", &parent).expect("the row").generation;
        let later = generation + 1000;

        // The full-read stamp refuses to replace a later generation's.
        slack.slack_thread_full_reads.lock().insert(key.clone(), (later, Instant::now()));
        host.mark_thread_full_read("acme", "C1", &parent, Instant::now(), generation);
        assert_eq!(
            slack.slack_thread_full_reads.lock().get(&key).map(|(held, _)| *held),
            Some(later),
            "the later generation's full-read stamp survives the stale insert",
        );

        // The edit cache refuses the same way.
        slack.slack_thread_edit_watermarks.lock().insert(key.clone(), (later, "999.0".to_owned()));
        slack.cache_slack_thread_edit_watermark(&key, generation, "990.0");
        assert_eq!(
            slack.slack_thread_edit_watermarks.lock().get(&key),
            Some(&(later, "999.0".to_owned())),
            "the later generation's edit stamp survives",
        );

        // A follow's own insert refuses too: the key already carries a
        // later row's mark.
        let followed = ("acme".to_owned(), "C1".to_owned(), "200.0".to_owned());
        slack.slack_thread_first_walks.lock().insert(followed.clone(), u64::MAX);
        slack.follow_slack_thread("acme", "C1", "200.0", &anchor("forge", None), &recent_ts());
        assert_eq!(
            slack.slack_thread_first_walks.lock().get(&followed).copied(),
            Some(u64::MAX),
            "the follow keeps the later generation's first-walk mark",
        );

        // And a stale forget keeps it; the row's own generation clears.
        slack.forget_thread_clocks("acme", "C1", "200.0", u64::MAX - 1);
        assert_eq!(
            slack.slack_thread_first_walks.lock().get(&followed).copied(),
            Some(u64::MAX),
            "a stale forget keeps the later generation's mark",
        );
        slack.forget_thread_clocks("acme", "C1", "200.0", u64::MAX);
        assert!(
            !slack.slack_thread_first_walks.lock().contains_key(&followed),
            "the row's own generation is cleared",
        );
    }

    /// **A stale clear compares the mark it is removing.** The row read can
    /// pass and a follow can then re-create the row with its own first-walk
    /// mark; removing the key without comparing would delete the new row's
    /// mark and judge its first walk a tail read.
    #[test]
    fn a_stale_clear_keeps_the_follows_first_walk_mark() {
        let (host, slack, store) = host_with_c1_subscriber("forge", Some("tester"));
        let parent = recent_ts();
        slack.follow_slack_thread("acme", "C1", &parent, &anchor("forge", Some("tester")), &parent);
        let generation = store.thread("acme", "C1", &parent).expect("the row").generation;
        // The row the clear will read is still at `generation`, but the map
        // already holds a later generation: the follow re-created the row
        // and stamped its own mark between the read and the removal.
        slack
            .slack_thread_first_walks
            .lock()
            .insert(("acme".to_owned(), "C1".to_owned(), parent.clone()), generation + 1);

        host.clear_thread_first_walk("acme", "C1", &parent, generation);

        assert_eq!(
            slack
                .slack_thread_first_walks
                .lock()
                .get(&("acme".to_owned(), "C1".to_owned(), parent))
                .copied(),
            Some(generation + 1),
            "the later generation's mark survives the stale clear",
        );
    }

    /// **The edit-stamp and participation writes refuse a replaced row.**
    /// Both are bound to the generation the walk listed, like the cursor.
    #[test]
    fn the_edit_and_participation_writes_refuse_a_replaced_row() {
        let h = harness();
        let since = recent_ts();
        h.slack.follow_slack_thread("acme", "C1", "100.0", &anchor("forge", None), &since);
        let generation =
            h.store.thread("acme", "C1", "100.0").expect("the row the follow created").generation;

        h.slack.set_slack_thread_edit_watermark("acme", "C1", "100.0", "999.0", generation + 1);
        h.slack.mark_slack_thread_participating("acme", "C1", "100.0", generation + 1);
        let row = h.store.thread("acme", "C1", "100.0").expect("the row");
        assert_eq!(
            row.edit_watermark.as_deref(),
            Some(since.as_str()),
            "a stale generation takes no edit stamp",
        );
        assert!(!row.participating, "and no participation mark");
        assert_eq!(
            h.slack
                .slack_thread_edit_watermarks
                .lock()
                .get(&("acme".to_owned(), "C1".to_owned(), "100.0".to_owned()))
                .cloned(),
            Some((generation, since.clone())),
            "and the stale walk's stamp never reaches the cache",
        );

        h.slack.set_slack_thread_edit_watermark("acme", "C1", "100.0", "999.0", generation);
        h.slack.mark_slack_thread_participating("acme", "C1", "100.0", generation);
        let row = h.store.thread("acme", "C1", "100.0").expect("the row");
        assert_eq!(row.edit_watermark.as_deref(), Some("999.0"), "the row's own generation writes");
        assert!(row.participating, "and its participation mark");
    }

    /// **An update that changes nothing is not written.** The probe
    /// re-follows its newest page every minute; each of those is a redb
    /// commit and an fsync on the async executor unless an unchanged row is
    /// skipped.
    #[test]
    fn a_thread_update_that_changes_nothing_writes_nothing() {
        let h = harness();
        let parent = recent_ts();
        h.store.inner.lock().threads.insert(
            ("acme".to_owned(), "C1".to_owned(), parent.clone()),
            SlackThreadRecord {
                cursor: parent.clone(),
                generation: 0,
                dm_class: None,
                edit_watermark: Some(parent.clone()),
                anchors: Vec::new(),
                owners: vec![owner("forge", Some("a"))],
                participants: Vec::new(),
                participating: false,
            },
        );

        let (record, changed) = h
            .store
            .update_thread("acme", "C1", &parent, &mut |_record: &mut Option<SlackThreadRecord>| {})
            .expect("the update succeeds");

        assert!(record.is_some(), "the existing row is handed back");
        assert!(!changed, "an unchanged row reports no write");
        assert_eq!(h.store.thread_writes.load(Ordering::SeqCst), 0, "and pays no commit for it");
    }

    /// A seed whose write fails answers the stamp its closure read, the
    /// row's cursor. Answering nothing would re-offer the thread's whole
    /// edit history on the next read.
    ///
    /// Mutant: `return None` on the failed write, and this reddens.
    #[test]
    fn a_failed_seed_write_answers_the_stamp_the_closure_read() {
        let h = harness();
        let parent = recent_ts();
        h.store.inner.lock().threads.insert(
            ("acme".to_owned(), "C1".to_owned(), parent.clone()),
            SlackThreadRecord {
                cursor: parent.clone(),
                generation: 0,
                dm_class: None,
                edit_watermark: None,
                anchors: Vec::new(),
                owners: vec![owner("forge", Some("a"))],
                participants: Vec::new(),
                participating: false,
            },
        );
        h.store.fail_thread_writes.store(true, Ordering::SeqCst);

        assert_eq!(
            h.slack.slack_thread_edit_watermark("acme", "C1", &parent).as_deref(),
            Some(parent.as_str()),
            "the cursor the closure read is known even when the write is not",
        );
        assert_eq!(
            h.store.thread("acme", "C1", &parent).expect("the row survives").edit_watermark,
            None,
            "premise: the write really failed, so nothing was stored",
        );
    }

    /// A concurrent advance that lands while the seed is being stored is not
    /// rolled back by the seed's own cache write.
    ///
    /// Mutant: replace the seed's forward-only cache write with a plain
    /// insert, and the older stamp overwrites the newer one.
    #[test]
    fn a_seed_does_not_roll_back_a_concurrent_edit_stamp_advance() {
        let h = harness();
        let parent = recent_ts();
        h.store.inner.lock().threads.insert(
            ("acme".to_owned(), "C1".to_owned(), parent.clone()),
            SlackThreadRecord {
                cursor: "400.0".to_owned(),
                generation: 0,
                dm_class: None,
                edit_watermark: None,
                anchors: Vec::new(),
                owners: vec![owner("forge", Some("a"))],
                participants: Vec::new(),
                participating: false,
            },
        );
        let advance_key = ("acme".to_owned(), "C1".to_owned(), parent.clone());
        let slack = Arc::clone(&h.slack);
        *h.store.before_thread_update.lock() = Some(Box::new(move || {
            // Only the advance's CACHE write matters here: it is the one a
            // seed's late insert could roll back. Its own durable write would
            // re-enter the store's lock.
            slack.cache_slack_thread_edit_watermark(&advance_key, 0, "900.0");
        }));

        assert_eq!(
            h.slack.slack_thread_edit_watermark("acme", "C1", &parent).as_deref(),
            Some("400.0"),
            "the seed still answers the stamp its closure read",
        );
        assert_eq!(
            h.slack.slack_thread_edit_watermark("acme", "C1", &parent).as_deref(),
            Some("900.0"),
            "the newer stamp a concurrent advance cached must survive the seed",
        );
    }

    /// The pinned split: two owners on one thread, one subscription
    /// removed - the remaining owner still receives and the removed one
    /// stops, and the row goes when the last owner does.
    #[test]
    fn a_removed_subscription_prunes_its_owner_and_the_last_one_deletes_the_row() {
        let (host, slack, _store) = host_with_c1_subscriber("forge", Some("a"));
        slack.add_slack_subscription(sub_for_conversation("forge", Some("b"), "C1"), true);
        let parent = recent_ts();
        host.follow_thread("acme", "C1", &parent, owner("forge", Some("a")), &parent);
        host.follow_thread("acme", "C1", &parent, owner("forge", Some("b")), &parent);
        // A stamp above the row's cursor seed, so the assertion below cannot
        // pass on a cursor-derived value.
        let mark = {
            let secs: u64 =
                parent.split('.').next().expect("a seconds prefix").parse().expect("numeric");
            format!("{}.000000", secs + 60)
        };
        let generation = slack
            .store
            .thread("acme", "C1", &parent)
            .expect("read")
            .expect("the row the follow created")
            .generation;
        host.set_thread_edit_watermark("acme", "C1", &parent, &mark, generation);

        let b_id = slack
            .slack_subscriptions_for_project("forge")
            .into_iter()
            .find(|sub| sub.team_role.as_deref() == Some("b"))
            .expect("b's subscription")
            .id;
        assert!(slack.remove_slack_subscription_owned_by("forge", b_id, Some("b")).is_some());

        let threads = host.followed_threads("acme", "C1");
        assert_eq!(threads.len(), 1, "the thread keeps being swept");
        assert_eq!(
            threads[0].owners,
            vec![owner("forge", Some("a"))],
            "the removed owner is pruned, the remaining one keeps the thread",
        );
        // The prune rewrites the row; the edit stamp rides it, and the
        // cache is dropped so only the store can answer.
        let generation =
            slack.store.thread("acme", "C1", &parent).expect("read").expect("the row").generation;
        slack.forget_thread_clocks("acme", "C1", &parent, generation);
        assert_eq!(
            host.thread_edit_watermark("acme", "C1", &parent).as_deref(),
            Some(mark.as_str()),
            "the pruned row keeps its edit stamp, or the next restart re-offers it",
        );

        let a_id = slack
            .slack_subscriptions_for_project("forge")
            .into_iter()
            .find(|sub| sub.team_role.as_deref() == Some("a"))
            .expect("a's subscription")
            .id;
        assert!(slack.remove_slack_subscription_owned_by("forge", a_id, Some("a")).is_some());
        assert!(
            host.followed_threads("acme", "C1").is_empty(),
            "a thread whose last owner goes stops being tracked",
        );
        assert_eq!(
            host.thread_watermark("acme", "C1", &parent).expect("read"),
            None,
            "the row is deleted, not just filtered from the listing",
        );
    }

    /// A thread with no reply newer than its cursor for the drop age is
    /// deleted; one inside the window survives.
    #[test]
    fn a_thread_idle_past_fourteen_days_is_dropped() {
        let (host, _slack, _store) = host_with_c1_subscriber("forge", None);
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .expect("past the epoch")
            .as_secs();
        let days_ago = |days: u64| format!("{}.{:06}", now - days * 24 * 60 * 60, 0);

        host.follow_thread("acme", "C1", &days_ago(15), owner("forge", None), &days_ago(15));
        host.follow_thread("acme", "C1", &days_ago(14), owner("forge", None), &days_ago(14));
        host.follow_thread("acme", "C1", &days_ago(13), owner("forge", None), &days_ago(13));

        let threads = host.followed_threads("acme", "C1");
        assert_eq!(
            threads.len(),
            1,
            "the 15- and 14-day idle threads are dropped, the 13-day one kept",
        );
        assert_eq!(threads[0].parent_ts, days_ago(13), "and the survivor is the young one");
    }

    /// **A participating thread is never idle-pruned.** The row is what
    /// keeps it swept - its parent is outside the newest 200, so nothing
    /// re-anchors it - and dropping it makes a later reply invisible. The
    /// thread clock bounds the cost instead: a row is read once per cycle,
    /// not once per pass, so the follow survives however quiet it goes. A
    /// thread they are not in is still pruned on the workspace's own clock.
    #[test]
    fn a_participating_thread_is_never_idle_pruned() {
        let (host, _slack, store) = host_with_c1_subscriber("forge", None);
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .expect("past the epoch")
            .as_secs();
        let days_ago = |days: u64| format!("{}.{:06}", now - days * 24 * 60 * 60, 0);
        let theirs = days_ago(15);
        let ancient = days_ago(570);
        let quiet = days_ago(16);
        // Written straight into the store: `follow_thread` refuses a seed
        // past the window, so a row for the prune to judge can only arrive
        // this way - the shape a durable row from before a config change
        // takes.
        let row = |cursor: &str, participating: bool| SlackThreadRecord {
            cursor: cursor.to_owned(),
            generation: 1,
            dm_class: None,
            edit_watermark: Some(cursor.to_owned()),
            anchors: Vec::new(),
            owners: vec![owner("forge", None)],
            participants: Vec::new(),
            participating,
        };
        store
            .set_thread("acme", "C1", &theirs, &row(&theirs, true))
            .expect("a participating row idle past the window");
        store
            .set_thread("acme", "C1", &ancient, &row(&ancient, true))
            .expect("a participating row idle far past the window");
        store
            .set_thread("acme", "C1", &quiet, &row(&quiet, false))
            .expect("a thread they are not in");

        let threads = host.followed_threads("acme", "C1");

        assert!(
            threads.iter().any(|thread| thread.parent_ts == theirs),
            "a participating row idle past the workspace window survives: {threads:?}",
        );
        assert!(
            threads.iter().any(|thread| thread.parent_ts == ancient),
            "and no amount of idleness drops it: the follow is kept: {threads:?}",
        );
        assert!(
            !threads.iter().any(|thread| thread.parent_ts == quiet),
            "a thread they are not in is still pruned on the idle clock: {threads:?}",
        );
    }

    /// Posting into a thread joins the session: a new row is created at the
    /// seat's own post, with the participant recorded, the user marked in the
    /// thread, and no first-walk mark - the cursor already starts the walk
    /// where the seat entered.
    #[tokio::test]
    async fn joining_a_thread_creates_a_participant_row_at_its_own_post() {
        let h = harness();
        let parent = recent_ts();
        let seat = owner("forge", Some("tester"));
        h.slack.join_slack_thread("acme", "C1", &parent, &seat, "150.0");

        let row = h.store.thread("acme", "C1", &parent).expect("the row exists");
        assert_eq!(row.cursor, "150.0", "the cursor is the seat's own post");
        assert!(row.edit_watermark.is_none(), "a joined row has judged no edit yet");
        assert_eq!(row.participants, vec![seat.clone()], "the seat that posted is a participant");
        assert!(row.owners.is_empty(), "posting alone anchors no owner");
        assert!(
            row.participating,
            "forge posts as the user, so the post puts the user in the thread",
        );
        assert!(
            !h.slack.slack_thread_first_walks.lock().contains_key(&(
                "acme".to_owned(),
                "C1".to_owned(),
                parent.clone()
            )),
            "no first-walk mark: the join's whole read is stamped by the full-read clock",
        );

        // The join is the one way a thread row appears with no sweep
        // already running, so it has to start the pump itself: a workspace
        // with no subscription has no other trigger until a restart.
        assert_eq!(
            h.slack.pump_labels(),
            vec!["acme".to_owned()],
            "joining a thread starts the workspace's pump",
        );

        // Joining again adds no second participant and does not move the
        // cursor back over what the walk already read.
        h.slack.join_slack_thread("acme", "C1", &parent, &seat, "120.0");
        let row = h.store.thread("acme", "C1", &parent).expect("still there");
        assert_eq!(row.participants, vec![seat], "one participant, not two");
        assert_eq!(row.cursor, "150.0", "a lower post never moves the cursor");
    }

    /// The live shape of #2877: the thread row already exists, because a
    /// delivered message anchored it. A seat that then posts into it joins
    /// WITHOUT moving the shared cursor: the cursor is every destination's
    /// delivery position, so moving it would skip replies between the old
    /// position and the post for every seat, and would make that post itself
    /// never news for the thread's other participants.
    #[tokio::test]
    async fn joining_an_existing_thread_adds_the_participant_and_leaves_the_cursor() {
        let h = harness();
        let parent = recent_ts();
        let anchored = owner("forge", Some("other"));
        h.store.inner.lock().threads.insert(
            ("acme".to_owned(), "C1".to_owned(), parent.clone()),
            SlackThreadRecord {
                cursor: "140.0".to_owned(),
                generation: 0,
                dm_class: None,
                edit_watermark: Some("140.0".to_owned()),
                anchors: Vec::new(),
                owners: vec![anchored.clone()],
                participants: Vec::new(),
                participating: false,
            },
        );

        let seat = owner("forge", Some("tester"));
        h.slack.join_slack_thread("acme", "C1", &parent, &seat, "150.0");

        let row = h.store.thread("acme", "C1", &parent).expect("still there");
        assert_eq!(row.participants, vec![seat], "the posting seat joined the existing row");
        assert_eq!(row.owners, vec![anchored], "the anchored owner is untouched");
        assert_eq!(
            row.cursor, "140.0",
            "the shared cursor stays where delivery left it; the post at 150.0 is still news",
        );
        assert!(row.participating, "posting puts the user in the thread");
    }

    /// A Mentions subscription's own mentions.
    fn mentions_subscription(project: &str, team_role: Option<&str>) -> SlackSubscription {
        let mut sub = sub_for(project, team_role);
        sub.target = SlackSubscriptionTarget::Mentions;
        sub
    }

    /// **A Mentions-seeded row survives a watch call.** A Probe anchor put
    /// there by a Mention-class subscription is not a conversation watch's
    /// to move: a watch call on the conversation leaves it and its owner.
    #[test]
    fn a_mentions_anchored_row_survives_a_watch_call() {
        let h = harness();
        let mentions = mentions_subscription("forge", Some("m"));
        h.slack.add_slack_subscription(mentions.clone(), true);
        let probe = ThreadOwnerAnchor::subscribed(
            owner("forge", Some("m")),
            mentions.id,
            ThreadAnchorClass::Probe,
        );
        h.slack.follow_slack_thread("acme", "C1", "100.0", &probe, &recent_ts());

        h.slack.watch_slack_conversation(
            "acme",
            "forge",
            Some("a"),
            "C1",
            SlackWatchMode::All,
            true,
        );

        let row = h.store.thread("acme", "C1", "100.0").expect("the mentions row survives");
        assert_eq!(row.anchors, vec![probe], "the probe anchor is untouched");
        assert_eq!(row.owners, vec![owner("forge", Some("m"))], "and its owner stays");
    }

    /// **Narrowing a watch drops the owner it no longer owns.** An
    /// all-replies watch anchors thread rows; leaving those rows behind
    /// would keep delivering replies to a project that asked only for
    /// mentions. The watch change drops the subscription's AllWatch
    /// anchors, the owner leaves the row, and a row left with no owners
    /// and no participants is removed. A participant keeps its row, and a
    /// widening still converts the subscription's Mention anchors back to
    /// AllWatch.
    #[test]
    fn narrowing_a_watch_drops_the_owner_it_no_longer_owns() {
        let h = harness();
        let watch = h.slack.watch_slack_conversation(
            "acme",
            "forge",
            Some("a"),
            "C1",
            SlackWatchMode::All,
            true,
        );
        let all = ThreadOwnerAnchor::subscribed(
            owner("forge", Some("a")),
            watch.id,
            ThreadAnchorClass::AllWatch,
        );
        h.slack.follow_slack_thread("acme", "C1", "100.0", &all, &recent_ts());
        assert!(h.store.thread("acme", "C1", "100.0").is_some(), "the all watch anchored a row");

        h.slack.watch_slack_conversation(
            "acme",
            "forge",
            Some("a"),
            "C1",
            SlackWatchMode::MentionsOnly,
            true,
        );
        assert!(
            h.store.thread("acme", "C1", "100.0").is_none(),
            "the owner the narrowed watch no longer covers is dropped with its row",
        );

        // A participant is exempt: it joined by posting and outlives its
        // subscriptions, so the row stays for the user's thread.
        h.slack.watch_slack_conversation(
            "acme",
            "forge",
            Some("b"),
            "C1",
            SlackWatchMode::All,
            true,
        );
        h.slack.join_slack_thread("acme", "C1", "200.0", &owner("forge", Some("b")), &recent_ts());
        h.slack.watch_slack_conversation(
            "acme",
            "forge",
            Some("b"),
            "C1",
            SlackWatchMode::MentionsOnly,
            true,
        );
        let row = h.store.thread("acme", "C1", "200.0").expect("the participant keeps the row");
        assert!(row.owners.is_empty(), "the narrowed owner is gone");
        assert_eq!(row.participants, vec![owner("forge", Some("b"))], "the participant stays");

        // Widening is the conversion the narrowing is not: the surviving
        // subscription's Mention anchor becomes AllWatch again.
        let watch_c = h.slack.watch_slack_conversation(
            "acme",
            "forge",
            Some("c"),
            "C2",
            SlackWatchMode::MentionsOnly,
            true,
        );
        let mention = ThreadOwnerAnchor::subscribed(
            owner("forge", Some("c")),
            watch_c.id,
            ThreadAnchorClass::Mention,
        );
        h.slack.follow_slack_thread("acme", "C2", "300.0", &mention, &recent_ts());
        h.slack.watch_slack_conversation(
            "acme",
            "forge",
            Some("c"),
            "C2",
            SlackWatchMode::All,
            true,
        );
        let row = h.store.thread("acme", "C2", "300.0").expect("the row survives the widening");
        assert_eq!(
            row.anchors,
            vec![ThreadOwnerAnchor::subscribed(
                owner("forge", Some("c")),
                watch_c.id,
                ThreadAnchorClass::AllWatch,
            )],
            "widening turns the Mention anchor into an AllWatch one",
        );
    }

    /// **The narrowing is a delivery outcome, not only a row shape.** After
    /// the narrow, a non-mention reply in the thread reaches the narrowed
    /// owner nowhere: the row that carried it is gone and its
    /// mentions-only watch does not match the message.
    #[tokio::test]
    async fn a_narrowing_stops_delivering_non_mention_replies_to_the_owner() {
        use crate::slack::socket::{SocketEvent, SocketMessage, handle_event};

        let h = harness();
        h.slack.seed_user_id("acme", "U-me");
        let watch = h.slack.watch_slack_conversation(
            "acme",
            "forge",
            Some("a"),
            "C1",
            SlackWatchMode::All,
            true,
        );
        let all = ThreadOwnerAnchor::subscribed(
            owner("forge", Some("a")),
            watch.id,
            ThreadAnchorClass::AllWatch,
        );
        let parent = recent_ts();
        h.slack.follow_slack_thread("acme", "C1", &parent, &all, &parent);
        let host = SlackSubsystemHost::new(&h.slack);
        let api = CountingApi::default();
        let reply = |ts: &str| {
            SocketEvent::Message(SocketMessage {
                channel: "C1".to_owned(),
                channel_type: Some("channel".to_owned()),
                ts: ts.to_owned(),
                thread_ts: Some(parent.clone()),
                user: Some("U9".to_owned()),
                text: "a plain reply".to_owned(),
                files: Vec::new(),
                edited: None,
                bot_name: Some("someone".to_owned()),
            })
        };

        let delivered = handle_event(&host, &api, "acme", reply("100.1")).await.expect("handled");
        assert_eq!(delivered, 1, "before the narrowing the thread owner takes the reply");
        let handed = h.emit.delivered.lock().len();

        h.slack.watch_slack_conversation(
            "acme",
            "forge",
            Some("a"),
            "C1",
            SlackWatchMode::MentionsOnly,
            true,
        );

        let delivered = handle_event(&host, &api, "acme", reply("101.1")).await.expect("handled");
        assert_eq!(
            delivered, 0,
            "after the narrowing the reply reaches the narrowed owner nowhere"
        );
        assert_eq!(
            h.emit.delivered.lock().len(),
            handed,
            "and nothing new was handed to the narrowed owner",
        );
    }

    /// **A removal drops only that subscription's anchors.** Another
    /// subscription's anchor on the same row, and its owner, stay.
    #[test]
    fn a_removal_drops_only_that_subscriptions_anchors() {
        let h = harness();
        let watch = h.slack.watch_slack_conversation(
            "acme",
            "forge",
            Some("a"),
            "C1",
            SlackWatchMode::All,
            true,
        );
        let mentions = mentions_subscription("forge", Some("m"));
        h.slack.add_slack_subscription(mentions.clone(), true);
        let all = ThreadOwnerAnchor::subscribed(
            owner("forge", Some("a")),
            watch.id,
            ThreadAnchorClass::AllWatch,
        );
        let probe = ThreadOwnerAnchor::subscribed(
            owner("forge", Some("m")),
            mentions.id,
            ThreadAnchorClass::Probe,
        );
        h.slack.follow_slack_thread("acme", "C1", "100.0", &all, &recent_ts());
        h.slack.follow_slack_thread("acme", "C1", "100.0", &probe, &recent_ts());
        // **An anchor whose subscription is not live is reconciled away.**
        // The pre-anchor prune healed a dead owner; the anchored row gets the
        // same healing by id on every prune. Seeded through the store: the
        // follow path refuses a dead id outright, so following here would
        // leave the clause untested.
        let dead = ThreadOwnerAnchor::subscribed(
            owner("forge", Some("dead")),
            Uuid::new_v4(),
            ThreadAnchorClass::Probe,
        );
        {
            let mut inner = h.store.inner.lock();
            let record = inner
                .threads
                .get_mut(&("acme".to_owned(), "C1".to_owned(), "100.0".to_owned()))
                .expect("the row the follows created");
            record.add_anchor(dead.clone());
        }

        h.slack.remove_slack_subscription_owned_by("forge", watch.id, Some("a"));

        let row = h.store.thread("acme", "C1", "100.0").expect("the mentions anchor keeps the row");
        assert_eq!(
            row.anchors,
            vec![probe],
            "the removed subscription's anchor and the dead id's anchor are gone",
        );
        assert_eq!(row.owners, vec![owner("forge", Some("m"))], "and only their owners");
    }

    /// **A removal keeps a participant's row.** A participant joined by
    /// posting and outlives its subscriptions, so the row stays when the
    /// only subscription's anchor goes.
    #[test]
    fn a_removal_keeps_a_participant_row() {
        let h = harness();
        let watch = h.slack.watch_slack_conversation(
            "acme",
            "forge",
            Some("a"),
            "C1",
            SlackWatchMode::All,
            true,
        );
        let all = ThreadOwnerAnchor::subscribed(
            owner("forge", Some("a")),
            watch.id,
            ThreadAnchorClass::AllWatch,
        );
        h.slack.follow_slack_thread("acme", "C1", "100.0", &all, &recent_ts());
        h.slack.join_slack_thread("acme", "C1", "100.0", &owner("forge", Some("b")), &recent_ts());

        h.slack.remove_slack_subscription_owned_by("forge", watch.id, Some("a"));

        let row = h.store.thread("acme", "C1", "100.0").expect("the participant keeps the row");
        assert!(row.anchors.is_empty(), "the subscription's anchor is gone");
        assert!(row.owners.is_empty(), "and its owner");
        assert_eq!(row.participants, vec![owner("forge", Some("b"))], "the participant stays");
    }

    /// **A stale anchor writes nothing.** The subscription that supplied a
    /// follow can be gone by the time the write runs; writing its anchor
    /// would anchor an owner with no subscription left to prune it - the
    /// permanent delivery the anchor prune exists to prevent. The follow
    /// checks the anchor's subscription against the live set first, while a
    /// live subscription's anchor still writes.
    #[test]
    fn a_follow_with_a_stale_anchor_writes_nothing() {
        let h = harness();
        let stale = ThreadOwnerAnchor::subscribed(
            owner("forge", Some("a")),
            Uuid::new_v4(),
            ThreadAnchorClass::AllWatch,
        );
        h.slack.follow_slack_thread("acme", "C1", "100.0", &stale, &recent_ts());
        assert!(
            h.store.thread("acme", "C1", "100.0").is_none(),
            "an anchor whose subscription is not live writes no row",
        );

        let live = h.slack.watch_slack_conversation(
            "acme",
            "forge",
            Some("a"),
            "C1",
            SlackWatchMode::All,
            true,
        );
        let anchor = ThreadOwnerAnchor::subscribed(
            owner("forge", Some("a")),
            live.id,
            ThreadAnchorClass::AllWatch,
        );
        h.slack.follow_slack_thread("acme", "C1", "100.0", &anchor, &recent_ts());
        let row = h.store.thread("acme", "C1", "100.0").expect("the live anchor writes");
        assert_eq!(row.owners, vec![owner("forge", Some("a"))]);
    }

    /// **A live id does not keep a stale AllWatch anchor.** A sweep or event
    /// holding a pre-narrowing snapshot can write an AllWatch anchor for a
    /// subscription that has since narrowed to mentions-only; the id is
    /// live, so id reconciliation alone would keep the owner delivering
    /// every reply for ever. The prune drops the anchor whose live
    /// subscription no longer records thread high-water, while a mentions
    /// side's own probe anchor stands and an all-replies watch's anchor
    /// survives.
    #[test]
    fn a_stale_all_watch_anchor_on_a_narrowed_subscription_is_pruned() {
        let h = harness();
        let watch = h.slack.watch_slack_conversation(
            "acme",
            "forge",
            Some("a"),
            "C1",
            SlackWatchMode::All,
            true,
        );
        let mentions = mentions_subscription("forge", Some("m"));
        h.slack.add_slack_subscription(mentions.clone(), true);
        let stale = ThreadOwnerAnchor::subscribed(
            owner("forge", Some("a")),
            watch.id,
            ThreadAnchorClass::AllWatch,
        );
        let probe = ThreadOwnerAnchor::subscribed(
            owner("forge", Some("m")),
            mentions.id,
            ThreadAnchorClass::Probe,
        );
        // The watch narrows; the stale snapshot's anchor is seeded through
        // the store because the follow path now refuses a stale-class anchor
        // outright - the prune is the second line of defence this pins.
        h.slack.watch_slack_conversation(
            "acme",
            "forge",
            Some("a"),
            "C1",
            SlackWatchMode::MentionsOnly,
            true,
        );
        h.store
            .set_thread(
                "acme",
                "C1",
                "100.0",
                &SlackThreadRecord {
                    cursor: recent_ts(),
                    generation: 0,
                    dm_class: None,
                    edit_watermark: None,
                    anchors: vec![stale.clone(), probe.clone()],
                    owners: vec![owner("forge", Some("a")), owner("forge", Some("m"))],
                    participants: Vec::new(),
                    participating: false,
                },
            )
            .expect("seed the stale row");
        let row = h.store.thread("acme", "C1", "100.0").expect("the seeded row");
        assert_eq!(
            row.anchors,
            vec![stale.clone(), probe.clone()],
            "precondition: both anchors are on the row",
        );

        h.slack.prune_slack_threads("acme");

        let row = h.store.thread("acme", "C1", "100.0").expect("the probe anchor keeps the row");
        assert_eq!(
            row.anchors,
            vec![probe.clone()],
            "the stale all-watch anchor is dropped and the probe anchor stands",
        );
        assert_eq!(row.owners, vec![owner("forge", Some("m"))], "its owner leaves with it");

        // The control: an all-replies watch's own AllWatch anchor survives.
        let kept_watch = h.slack.watch_slack_conversation(
            "acme",
            "forge",
            Some("k"),
            "C2",
            SlackWatchMode::All,
            true,
        );
        let kept = ThreadOwnerAnchor::subscribed(
            owner("forge", Some("k")),
            kept_watch.id,
            ThreadAnchorClass::AllWatch,
        );
        h.slack.follow_slack_thread("acme", "C2", "200.0", &kept, &recent_ts());
        h.slack.prune_slack_threads("acme");
        let row = h.store.thread("acme", "C2", "200.0").expect("an all watch's anchor is live");
        assert_eq!(
            row.anchors,
            vec![kept.clone()],
            "the recording watch keeps its AllWatch anchor"
        );
        assert_eq!(row.owners, vec![owner("forge", Some("k"))]);
    }

    /// **A rewrite that fails part-way still settles its removals.** Each
    /// row is deleted as its update lands, so a mid-pass store error hands
    /// back what was already removed; the caller settles those - the row's
    /// clocks among them - before it logs the failure, or a deleted row
    /// leaves state behind for ever.
    #[test]
    fn a_rewrite_failure_still_settles_the_rows_it_removed() {
        let h = harness();
        let watch = h.slack.watch_slack_conversation(
            "acme",
            "forge",
            Some("a"),
            "C1",
            SlackWatchMode::All,
            true,
        );
        let all = ThreadOwnerAnchor::subscribed(
            owner("forge", Some("a")),
            watch.id,
            ThreadAnchorClass::AllWatch,
        );
        h.slack.follow_slack_thread("acme", "C1", "100.0", &all, &recent_ts());
        h.slack.follow_slack_thread("acme", "C1", "200.0", &all, &recent_ts());
        // A clock the drop contract must forget, on the row the pass removes
        // before it fails.
        h.slack.slack_thread_edit_watermarks.lock().insert(
            ("acme".to_owned(), "C1".to_owned(), "100.0".to_owned()),
            (0, "1700000000.000100".to_owned()),
        );
        h.store.fail_rewrite_after_removals.store(1, Ordering::SeqCst);
        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .finish();
        {
            let _guard = tracing::subscriber::set_default(subscriber);
            h.slack.watch_slack_conversation(
                "acme",
                "forge",
                Some("a"),
                "C1",
                SlackWatchMode::MentionsOnly,
                true,
            );
        }
        let log = String::from_utf8_lossy(&capture.0.lock()).into_owned();
        assert!(
            log.contains("slack_thread_anchor_rewrite_failed"),
            "premise: the mid-pass failure really fired: {log}",
        );

        assert!(
            h.store.thread("acme", "C1", "100.0").is_none(),
            "the first row was removed before the failure",
        );
        // The trailing watch prune settles the row the failed pass never
        // reached; only the rewrite's own settle can clear the first row's
        // clock, because that row is already gone from every listing. A
        // caller that logs the error without settling its partial removals
        // leaves this watermark behind.
        assert!(
            !h.slack.slack_thread_edit_watermarks.lock().contains_key(&(
                "acme".to_owned(),
                "C1".to_owned(),
                "100.0".to_owned()
            )),
            "the removed row's clocks are settled before the failure is logged",
        );
    }

    /// **The teardown settles a failed rewrite's removals too.** A row the
    /// failed pass deleted is gone from every listing, so only the settle
    /// reaches its clocks; the trailing prune clears the row the pass never
    /// reached. Watermarks on both rows make the settle's absence visible
    /// whichever row the pass removed.
    #[test]
    fn a_teardown_rewrite_failure_still_settles_the_rows_it_removed() {
        let (_host, slack, store) = host_with_c1_subscriber("forge", Some("a"));
        let a_sub = slack
            .slack_subscriptions_for_project("forge")
            .into_iter()
            .find(|sub| sub.team_role.as_deref() == Some("a"))
            .expect("a's subscription");
        let anchor = ThreadOwnerAnchor::subscribed(
            owner("forge", Some("a")),
            a_sub.id,
            ThreadAnchorClass::AllWatch,
        );
        for parent in ["100.0", "200.0"] {
            slack.follow_slack_thread("acme", "C1", parent, &anchor, &recent_ts());
            slack.slack_thread_edit_watermarks.lock().insert(
                ("acme".to_owned(), "C1".to_owned(), parent.to_owned()),
                (0, "1700000000.000100".to_owned()),
            );
        }
        store.fail_rewrite_after_removals.store(1, Ordering::SeqCst);
        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .finish();
        {
            let _guard = tracing::subscriber::set_default(subscriber);
            slack.remove_slack_subscriptions_for_worker("forge", "a");
        }
        let log = String::from_utf8_lossy(&capture.0.lock()).into_owned();
        assert!(
            log.contains("slack_thread_anchor_prune_failed"),
            "premise: the failed pass is named: {log}",
        );

        for parent in ["100.0", "200.0"] {
            assert!(
                store.thread("acme", "C1", parent).is_none(),
                "the row is gone after the call: {parent}",
            );
            assert!(
                !slack.slack_thread_edit_watermarks.lock().contains_key(&(
                    "acme".to_owned(),
                    "C1".to_owned(),
                    parent.to_owned()
                )),
                "the settled row's clock is gone: {parent}",
            );
        }
    }

    /// **The unsubscribe settles a failed rewrite's removals too.** Same
    /// shape as the teardown: a watermark on each row, a mid-pass failure,
    /// and both clocks gone.
    #[test]
    fn an_unsubscribe_rewrite_failure_still_settles_the_rows_it_removed() {
        let h = harness();
        let sub = sub_for_conversation("forge", Some("a"), "C1");
        h.slack.add_slack_subscription(sub.clone(), true);
        let anchor = ThreadOwnerAnchor::subscribed(
            owner("forge", Some("a")),
            sub.id,
            ThreadAnchorClass::AllWatch,
        );
        for parent in ["100.0", "200.0"] {
            h.slack.follow_slack_thread("acme", "C1", parent, &anchor, &recent_ts());
            h.slack.slack_thread_edit_watermarks.lock().insert(
                ("acme".to_owned(), "C1".to_owned(), parent.to_owned()),
                (0, "1700000000.000100".to_owned()),
            );
        }
        h.store.fail_rewrite_after_removals.store(1, Ordering::SeqCst);
        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .finish();
        {
            let _guard = tracing::subscriber::set_default(subscriber);
            h.slack.remove_slack_subscription_owned_by("forge", sub.id, Some("a"));
        }
        let log = String::from_utf8_lossy(&capture.0.lock()).into_owned();
        assert!(
            log.contains("slack_thread_anchor_prune_failed"),
            "premise: the failed pass is named: {log}",
        );

        for parent in ["100.0", "200.0"] {
            assert!(
                h.store.thread("acme", "C1", parent).is_none(),
                "the row is gone after the call: {parent}",
            );
            assert!(
                !h.slack.slack_thread_edit_watermarks.lock().contains_key(&(
                    "acme".to_owned(),
                    "C1".to_owned(),
                    parent.to_owned()
                )),
                "the settled row's clock is gone: {parent}",
            );
        }
    }

    /// **A failed durable load keeps the upgrade path.** On an install
    /// upgraded from the pre-anchor row shape every thread row is legacy:
    /// owners and no anchors. A boot whose durable subscription read failed
    /// starts with an empty in-memory set, and no prune may read that as
    /// "no subscription owns anything": the legacy owners and their rows
    /// survive at all three prune sites, while a successfully loaded empty
    /// set still prunes them.
    #[test]
    fn a_failed_load_keeps_legacy_rows_and_their_owners() {
        let a = owner("forge", Some("a"));
        let legacy = || SlackThreadRecord {
            cursor: recent_ts(),
            generation: 0,
            dm_class: None,
            edit_watermark: None,
            anchors: Vec::new(),
            owners: vec![a.clone()],
            participants: Vec::new(),
            participating: false,
        };

        // The subscription prune.
        let h = harness_with_load_failure();
        let parent = recent_ts();
        h.store.set_thread("acme", "C1", &parent, &legacy()).expect("seed the legacy row");
        h.slack.prune_slack_threads("acme");
        let row = h.store.thread("acme", "C1", &parent).expect("the row survives the prune");
        assert_eq!(row.owners, vec![a.clone()], "and its owner is not pruned");

        // The sweep listing's prune.
        let h = harness_with_load_failure();
        let parent = recent_ts();
        h.store.set_thread("acme", "C1", &parent, &legacy()).expect("seed the legacy row");
        let listed = h.slack.slack_followed_threads("acme", "C1");
        assert_eq!(listed.len(), 1, "the listing keeps the row: {listed:?}");
        assert_eq!(listed[0].owners, vec![a.clone()], "with its owner");

        // The watch change's prune.
        let h = harness_with_load_failure();
        let parent = recent_ts();
        h.store.set_thread("acme", "C1", &parent, &legacy()).expect("seed the legacy row");
        h.slack.watch_slack_conversation(
            "acme",
            "forge",
            Some("b"),
            "C1",
            SlackWatchMode::All,
            true,
        );
        let row = h.store.thread("acme", "C1", &parent).expect("the row survives the watch");
        assert_eq!(row.owners, vec![a.clone()], "and its owner is not pruned");

        // The control: a loaded (empty) set still means no subscription
        // owns the row, and the prune drops it.
        let h = harness();
        let parent = recent_ts();
        h.store.set_thread("acme", "C1", &parent, &legacy()).expect("seed the legacy row");
        h.slack.prune_slack_threads("acme");
        assert!(
            h.store.thread("acme", "C1", &parent).is_none(),
            "a successful empty load still prunes a legacy row",
        );
    }

    /// **A live id with a stale class writes nothing.** The watch can narrow
    /// between the pass's snapshot and the follow's write, leaving the id
    /// live but no longer owning every reply; an AllWatch anchor computed
    /// under the old mode must not land. The narrowed watch's own Mention
    /// anchor still writes, and a subscription live in another workspace
    /// does not validate a follow here.
    #[test]
    fn a_follow_with_a_live_but_narrowed_subscription_writes_nothing() {
        let h = harness();
        let watch = h.slack.watch_slack_conversation(
            "acme",
            "forge",
            Some("a"),
            "C1",
            SlackWatchMode::All,
            true,
        );
        h.slack.watch_slack_conversation(
            "acme",
            "forge",
            Some("a"),
            "C1",
            SlackWatchMode::MentionsOnly,
            true,
        );
        let stale = ThreadOwnerAnchor::subscribed(
            owner("forge", Some("a")),
            watch.id,
            ThreadAnchorClass::AllWatch,
        );
        h.slack.follow_slack_thread("acme", "C1", "100.0", &stale, &recent_ts());
        assert!(
            h.store.thread("acme", "C1", "100.0").is_none(),
            "the stale AllWatch anchor writes nothing",
        );

        let mention = ThreadOwnerAnchor::subscribed(
            owner("forge", Some("a")),
            watch.id,
            ThreadAnchorClass::Mention,
        );
        h.slack.follow_slack_thread("acme", "C1", "200.0", &mention, &recent_ts());
        assert!(
            h.store.thread("acme", "C1", "200.0").is_some(),
            "the narrowed watch's own Mention anchor still writes",
        );

        let mut foreign = sub_for_conversation("forge", Some("f"), "C1");
        foreign.workspace = "other".to_owned();
        h.slack.add_slack_subscription(foreign.clone(), true);
        let foreign_anchor = ThreadOwnerAnchor::subscribed(
            owner("forge", Some("f")),
            foreign.id,
            ThreadAnchorClass::Probe,
        );
        h.slack.follow_slack_thread("acme", "C1", "300.0", &foreign_anchor, &recent_ts());
        assert!(
            h.store.thread("acme", "C1", "300.0").is_none(),
            "a subscription live in another workspace does not validate a follow here",
        );
    }

    /// **The event path hits the narrowing race across its author lookup.**
    /// A message matched under an all-replies watch anchors its thread only
    /// after `resolve_author` awaits; a narrowing that lands in that await
    /// leaves the id live but the watch mentioning-only, and the stale
    /// AllWatch anchor must not land.
    #[tokio::test]
    async fn an_event_follow_across_a_narrowing_writes_nothing() {
        use crate::slack::socket::{SocketEvent, SocketMessage, handle_event};

        let h = harness();
        h.slack.seed_user_id("acme", "U-me");
        h.slack.watch_slack_conversation(
            "acme",
            "forge",
            Some("a"),
            "C1",
            SlackWatchMode::All,
            true,
        );
        let api = Arc::new(CountingApi::default());
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *api.user_info_gate.lock().expect("lock") = Some(Arc::clone(&gate));
        let host = SlackSubsystemHost::new(&h.slack);
        let parent = recent_ts();
        // The message's own ts seeds the row, so it must be recent: an
        // epoch-era ts would let the idle window skip the write and the
        // assertion below would pass without the refusal.
        let ts = recent_ts();
        let event = SocketEvent::Message(SocketMessage {
            channel: "C1".to_owned(),
            channel_type: Some("channel".to_owned()),
            ts,
            thread_ts: Some(parent.clone()),
            user: Some("U9".to_owned()),
            text: "a plain reply".to_owned(),
            files: Vec::new(),
            edited: None,
            bot_name: None,
        });
        let api_side: Arc<dyn SlackApi> = api.clone();
        let task =
            tokio::spawn(
                async move { handle_event(&host, api_side.as_ref(), "acme", event).await },
            );

        tokio::time::timeout(Duration::from_secs(2), async {
            while !api.user_info_entered.load(Ordering::SeqCst) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the event reached its author lookup");
        // The watch narrows while the author lookup is in flight.
        h.slack.watch_slack_conversation(
            "acme",
            "forge",
            Some("a"),
            "C1",
            SlackWatchMode::MentionsOnly,
            true,
        );
        gate.add_permits(1);
        let delivered = task.await.expect("the handling task").expect("handled");
        assert_eq!(delivered, 1, "the snapshot's delivery still lands");
        assert!(
            h.store.thread("acme", "C1", &parent).is_none(),
            "the stale AllWatch anchor is refused: the narrowed watch owns no thread",
        );
    }

    /// **A refused follow is visible.** The write is dropped to close a
    /// permanent-delivery window; the line names the thread and the stale
    /// subscription, so the drop can be explained rather than guessed at.
    #[test]
    fn a_refused_follow_is_reported_at_debug() {
        let h = harness();
        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .finish();
        let stale_id = Uuid::new_v4();
        {
            let _guard = tracing::subscriber::set_default(subscriber);
            let stale = ThreadOwnerAnchor::subscribed(
                owner("forge", Some("a")),
                stale_id,
                ThreadAnchorClass::AllWatch,
            );
            h.slack.follow_slack_thread("acme", "C1", "100.0", &stale, &recent_ts());
        }

        let log = String::from_utf8_lossy(&capture.0.lock()).into_owned();
        assert!(log.contains("slack_thread_anchor_stale"), "the refusal is named: {log}");
        assert!(log.contains("workspace=\"acme\""), "the line names the workspace: {log}");
        assert!(log.contains("conversation=\"C1\""), "and the conversation: {log}");
        assert!(log.contains("parent=100.0"), "and the thread's parent: {log}");
        assert!(log.contains(&stale_id.to_string()), "and the subscription that went stale: {log}");
        assert!(
            log.lines()
                .any(|line| line.contains("DEBUG") && line.contains("slack_thread_anchor_stale")),
            "the line is debug, not a warning about forge's health: {log}",
        );
    }

    /// **A removed row's clocks go with it.** The narrowing's rewrite drops
    /// the row and the subsystem settles it; a settle that is a no-op leaves
    /// stale clocks behind to judge a re-followed row.
    #[test]
    fn a_narrowing_that_removes_a_row_forgets_its_clocks() {
        let h = harness();
        let watch = h.slack.watch_slack_conversation(
            "acme",
            "forge",
            Some("a"),
            "C1",
            SlackWatchMode::All,
            true,
        );
        let parent = recent_ts();
        let anchor = ThreadOwnerAnchor::subscribed(
            owner("forge", Some("a")),
            watch.id,
            ThreadAnchorClass::AllWatch,
        );
        h.slack.follow_slack_thread("acme", "C1", &parent, &anchor, &recent_ts());
        let key = ("acme".to_owned(), "C1".to_owned(), parent.clone());
        let generation = h.store.thread("acme", "C1", &parent).expect("the row").generation;
        h.slack.slack_thread_full_reads.lock().insert(key.clone(), (generation, Instant::now()));
        h.slack
            .slack_thread_edit_watermarks
            .lock()
            .insert(key.clone(), (generation, "150.0".to_owned()));
        assert!(
            h.slack.slack_thread_first_walks.lock().contains_key(&key),
            "premise: the follow set a first-walk mark",
        );

        h.slack.watch_slack_conversation(
            "acme",
            "forge",
            Some("a"),
            "C1",
            SlackWatchMode::MentionsOnly,
            true,
        );

        assert!(h.store.thread("acme", "C1", &parent).is_none(), "the row is removed");
        assert!(
            !h.slack.slack_thread_full_reads.lock().contains_key(&key),
            "its whole-read clock is gone with it",
        );
        assert!(
            !h.slack.slack_thread_edit_watermarks.lock().contains_key(&key),
            "its edit stamp is gone with it",
        );
        assert!(
            !h.slack.slack_thread_first_walks.lock().contains_key(&key),
            "its first-walk mark is gone with it",
        );
    }

    /// Seeds two rows only a not-yet-live subscription anchors. Returns the
    /// subscription id the rows carry.
    fn seed_rows_anchored_to_a_late_subscription(h: &Harness) -> Uuid {
        let fresh = Uuid::new_v4();
        let race = owner("forge", Some("race"));
        for key in ["100.0", "200.0"] {
            h.store.inner.lock().threads.insert(
                ("acme".to_owned(), "C1".to_owned(), key.to_owned()),
                SlackThreadRecord {
                    // The cursor, not the key: the row must not read as idle.
                    cursor: recent_ts(),
                    generation: 0,
                    dm_class: None,
                    edit_watermark: None,
                    anchors: vec![ThreadOwnerAnchor::subscribed(
                        race.clone(),
                        fresh,
                        ThreadAnchorClass::Probe,
                    )],
                    owners: vec![race.clone()],
                    participants: Vec::new(),
                    participating: false,
                },
            );
        }
        fresh
    }

    /// Arms the between-rows hook: the subscription lands before the second
    /// row's reconciliation, the window the held guard and the per-row read
    /// exist to close. Arm it immediately before the prune under test.
    fn arm_late_subscription(h: &Harness, fresh: Uuid) {
        let slack = Arc::clone(&h.slack);
        let mut sub = sub_for_conversation("forge", Some("race"), "C1");
        sub.id = fresh;
        let mut calls = 0;
        h.slack.set_prune_row_hook(Box::new(move || {
            calls += 1;
            // The second row's read is where the subscription has to be
            // visible; the first row reconciles before it exists.
            if calls == 2 {
                slack.add_slack_subscription(sub.clone(), true);
            }
        }));
    }

    /// **The workspace prune re-reads the live set per row.** A
    /// subscription added between the rows must keep the anchor its follow
    /// wrote: a snapshot hoisted above the loop reconciles that fresh id as
    /// dead and deletes the thread it just anchored.
    #[test]
    fn the_prune_keeps_an_anchor_written_after_its_listing() {
        let h = harness();
        let fresh = seed_rows_anchored_to_a_late_subscription(&h);
        arm_late_subscription(&h, fresh);

        h.slack.prune_slack_threads("acme");

        let threads = h.store.inner.lock().threads.clone();
        assert_eq!(threads.len(), 1, "the row reconciled after the addition survives: {threads:?}");
        let (_, row) = threads.iter().next().expect("the surviving row");
        assert_eq!(row.anchors.len(), 1, "its fresh anchor is kept: {row:?}");
        assert_eq!(row.owners, vec![owner("forge", Some("race"))], "and its owner with it");
        assert!(
            row.anchors[0].origin() == AnchorOrigin::Subscription(fresh),
            "and it names the subscription that landed between rows: {row:?}",
        );
    }

    /// **The followed-threads read re-reads the live set per row.** The
    /// same between-rows add must keep its row in the listing the walk
    /// reads, even though no rewrite ran.
    #[test]
    fn the_followed_threads_read_keeps_an_anchor_added_between_its_rows() {
        let h = harness();
        let fresh = seed_rows_anchored_to_a_late_subscription(&h);
        arm_late_subscription(&h, fresh);

        let threads = h.slack.slack_followed_threads("acme", "C1");

        assert_eq!(threads.len(), 1, "the row reconciled after the addition is listed");
        assert_eq!(threads[0].owners, vec![owner("forge", Some("race"))]);
    }

    /// **The watch prune re-reads the live set per row.** A subscription
    /// added between the rows of a narrow's prune keeps its anchor.
    #[test]
    fn the_watch_prune_keeps_an_anchor_added_between_its_rows() {
        let h = harness();
        // The setup watch call prunes too; seed after it so the rows exist
        // only for the narrowing's prune, and arm after it so the hook
        // counts only that prune's rows.
        h.slack.watch_slack_conversation(
            "acme",
            "forge",
            Some("w"),
            "C1",
            SlackWatchMode::All,
            true,
        );
        let fresh = seed_rows_anchored_to_a_late_subscription(&h);
        arm_late_subscription(&h, fresh);

        h.slack.watch_slack_conversation(
            "acme",
            "forge",
            Some("w"),
            "C1",
            SlackWatchMode::MentionsOnly,
            true,
        );

        let threads = h.store.inner.lock().threads.clone();
        assert_eq!(threads.len(), 1, "the row reconciled after the addition survives: {threads:?}");
        let (_, row) = threads.iter().next().expect("the surviving row");
        assert_eq!(row.owners, vec![owner("forge", Some("race"))]);
    }

    /// Arms the store's inside-the-write hook to assert the subscription
    /// guard is released: a store commit under that guard stalls every
    /// subscription read with no timeout (#3289). `try_lock` is non-blocking,
    /// and a free lock answers `Some`, so the assertion *is* the
    /// guard-released-across-the-write invariant. Returns the flag proving
    /// the hook ran.
    fn arm_guard_probe(h: &Harness) -> Arc<AtomicBool> {
        let fired = Arc::new(AtomicBool::new(false));
        let slack = Arc::clone(&h.slack);
        let seen = Arc::clone(&fired);
        *h.store.before_thread_update.lock() = Some(Box::new(move || {
            seen.store(true, Ordering::SeqCst);
            assert!(
                slack.slack_subs.try_lock().is_some(),
                "the store write runs with the subscription guard released",
            );
        }));
        fired
    }

    /// The control half of [`arm_guard_probe`]: outside the write the guard
    /// is free too, so the probe's answer is the lock's state and not a
    /// permanently-held guard.
    fn assert_guard_released(h: &Harness) {
        assert!(
            h.slack.slack_subs.try_lock().is_some(),
            "the subscription guard is released outside the store write",
        );
    }

    /// **The workspace prune releases the subscription guard across its
    /// store write.** Proven from inside the write: a `try_lock` there
    /// answers `Some` only while the prune does not hold the guard.
    #[test]
    fn the_workspace_prune_releases_the_subscription_guard_across_its_write() {
        let h = harness();
        let watch = h.slack.watch_slack_conversation(
            "acme",
            "forge",
            Some("a"),
            "C1",
            SlackWatchMode::All,
            true,
        );
        let anchor = ThreadOwnerAnchor::subscribed(
            owner("forge", Some("a")),
            watch.id,
            ThreadAnchorClass::AllWatch,
        );
        h.slack.follow_slack_thread("acme", "C1", "100.0", &anchor, &recent_ts());
        let fired = arm_guard_probe(&h);

        h.slack.prune_slack_threads("acme");

        assert!(fired.load(Ordering::SeqCst), "the prune wrote a row");
        assert_guard_released(&h);
    }

    /// **The followed-threads read releases the guard across its store
    /// write.**
    #[test]
    fn the_followed_threads_read_releases_the_subscription_guard_across_its_write() {
        let h = harness();
        let watch = h.slack.watch_slack_conversation(
            "acme",
            "forge",
            Some("a"),
            "C1",
            SlackWatchMode::All,
            true,
        );
        let anchor = ThreadOwnerAnchor::subscribed(
            owner("forge", Some("a")),
            watch.id,
            ThreadAnchorClass::AllWatch,
        );
        h.slack.follow_slack_thread("acme", "C1", "100.0", &anchor, &recent_ts());
        let fired = arm_guard_probe(&h);

        h.slack.slack_followed_threads("acme", "C1");

        assert!(fired.load(Ordering::SeqCst), "the read wrote a row");
        assert_guard_released(&h);
    }

    /// **The watch prune releases the guard across its store write.**
    #[test]
    fn the_watch_prune_releases_the_subscription_guard_across_its_write() {
        let h = harness();
        let watch = h.slack.watch_slack_conversation(
            "acme",
            "forge",
            Some("a"),
            "C1",
            SlackWatchMode::All,
            true,
        );
        let anchor = ThreadOwnerAnchor::subscribed(
            owner("forge", Some("a")),
            watch.id,
            ThreadAnchorClass::AllWatch,
        );
        h.slack.follow_slack_thread("acme", "C1", "100.0", &anchor, &recent_ts());
        // A participant keeps the row alive through the narrowing's rewrite,
        // so the trailing prune still writes it.
        h.slack.join_slack_thread(
            "acme",
            "C1",
            "100.0",
            &owner("forge", Some("seat")),
            &recent_ts(),
        );
        let fired = arm_guard_probe(&h);

        h.slack.watch_slack_conversation(
            "acme",
            "forge",
            Some("a"),
            "C1",
            SlackWatchMode::MentionsOnly,
            true,
        );

        assert!(fired.load(Ordering::SeqCst), "the prune wrote a row");
        assert_guard_released(&h);
    }

    /// **A watch-mode rewrite acts on the live mode, not its call-time
    /// intent.** Two watch changes racing on one subscription used to apply
    /// out of order: the widening's rewrite converted the row's Mention
    /// anchor to AllWatch, and the narrowing's rewrite - still carrying the
    /// mode it was called with - then deleted the AllWatch anchor the
    /// widening had just written. The live subscription ended all-replies
    /// with no anchor, and thread replies stopped until a sweep re-anchored
    /// the parent (#3290).
    #[test]
    fn a_racing_widening_keeps_the_all_watch_anchor_the_live_mode_holds() {
        let h = harness();
        let watch = h.slack.watch_slack_conversation(
            "acme",
            "forge",
            Some("a"),
            "C1",
            SlackWatchMode::All,
            true,
        );
        // A Mention anchor the subscription left on a thread during an
        // earlier mentions-only stretch.
        let anchor = ThreadOwnerAnchor::subscribed(
            owner("forge", Some("a")),
            watch.id,
            ThreadAnchorClass::Mention,
        );
        h.store.inner.lock().threads.insert(
            ("acme".to_owned(), "C1".to_owned(), "100.0".to_owned()),
            SlackThreadRecord {
                cursor: "100.0".to_owned(),
                generation: 0,
                dm_class: None,
                edit_watermark: None,
                anchors: vec![anchor],
                owners: vec![owner("forge", Some("a"))],
                participants: Vec::new(),
                participating: false,
            },
        );

        // The narrowing parks after its own subscription write, before its
        // rewrite; the widening runs to completion while it is parked.
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let first = Arc::new(AtomicBool::new(true));
        let seen_first = Arc::clone(&first);
        h.slack.set_watch_rewrite_hook(Box::new(move || {
            if seen_first.swap(false, Ordering::SeqCst) {
                let _ = entered_tx.send(());
                let _ = release_rx.recv();
            }
        }));
        let narrowing = {
            let slack = Arc::clone(&h.slack);
            std::thread::spawn(move || {
                slack.watch_slack_conversation(
                    "acme",
                    "forge",
                    Some("a"),
                    "C1",
                    SlackWatchMode::MentionsOnly,
                    true,
                );
            })
        };
        entered_rx.recv_timeout(Duration::from_secs(5)).expect("the narrowing reached its rewrite");

        // **The rewrite runs under the set's guard.** Proven from inside the
        // widening's anchor rewrite: `try_lock` there answers `None` while
        // the rewrite holds the guard.
        let probe = Arc::new(AtomicBool::new(false));
        let probe_slack = Arc::clone(&h.slack);
        let probe_seen = Arc::clone(&probe);
        *h.store.before_anchor_rewrite.lock() = Some(Box::new(move || {
            probe_seen.store(true, Ordering::SeqCst);
            assert!(
                probe_slack.slack_subs.try_lock().is_none(),
                "the watch rewrite runs under the subscription guard",
            );
        }));

        // The widening lands while the narrowing is parked; its rewrite
        // converts the Mention anchor to AllWatch.
        h.slack.watch_slack_conversation(
            "acme",
            "forge",
            Some("a"),
            "C1",
            SlackWatchMode::All,
            true,
        );
        assert!(probe.load(Ordering::SeqCst), "the widening's rewrite wrote a row");
        let _ = release_tx.send(());
        narrowing.join().expect("the narrowing finishes");

        let row = h
            .store
            .thread("acme", "C1", "100.0")
            .expect("the widening's AllWatch anchor keeps the row");
        assert!(
            row.anchors.iter().any(|anchor| anchor.class() == ThreadAnchorClass::AllWatch),
            "the live all-replies subscription keeps its anchor: {row:?}",
        );
    }

    /// **A follow releases the guard across its store write.** The class
    /// check judges a snapshot taken under it; the write does not hold it,
    /// and the generation re-check is what refuses a decision a completed
    /// change has overtaken.
    #[test]
    fn a_follow_releases_the_subscription_guard_across_its_write() {
        let h = harness();
        let watch = h.slack.watch_slack_conversation(
            "acme",
            "forge",
            Some("a"),
            "C1",
            SlackWatchMode::All,
            true,
        );
        let anchor = ThreadOwnerAnchor::subscribed(
            owner("forge", Some("a")),
            watch.id,
            ThreadAnchorClass::AllWatch,
        );
        let fired = arm_guard_probe(&h);

        h.slack.follow_slack_thread("acme", "C1", "100.0", &anchor, &recent_ts());

        assert!(fired.load(Ordering::SeqCst), "the follow wrote a row");
        assert_guard_released(&h);
    }

    /// **A subscription change between the follow's check and its write
    /// refuses the stale write.** The guard is released before the store's
    /// commit (#3289), so the class decision can be overtaken in the window;
    /// the generation re-check refuses a change that completed there. (A
    /// mutation racing inside the re-check's own critical section is the
    /// residue the generation field's doc names.) The hook lands a narrowing
    /// there, and the AllWatch anchor must not be written.
    #[test]
    fn a_subscription_change_between_the_check_and_the_write_refuses_the_stale_write() {
        let h = harness();
        let watch = h.slack.watch_slack_conversation(
            "acme",
            "forge",
            Some("a"),
            "C1",
            SlackWatchMode::All,
            true,
        );
        let anchor = ThreadOwnerAnchor::subscribed(
            owner("forge", Some("a")),
            watch.id,
            ThreadAnchorClass::AllWatch,
        );
        let fired = Arc::new(AtomicBool::new(false));
        let slack = Arc::clone(&h.slack);
        let seen = Arc::clone(&fired);
        h.slack.set_follow_check_hook(Box::new(move || {
            seen.store(true, Ordering::SeqCst);
            // The guard is released here, so the change can land - and it
            // does: the subscription narrows off the high-water class.
            slack.watch_slack_conversation(
                "acme",
                "forge",
                Some("a"),
                "C1",
                SlackWatchMode::MentionsOnly,
                true,
            );
        }));

        h.slack.follow_slack_thread("acme", "C1", "100.0", &anchor, &recent_ts());

        assert!(fired.load(Ordering::SeqCst), "the between-check probe fired");
        let row = h.store.thread("acme", "C1", "100.0");
        assert!(
            row.as_ref().is_none_or(|row| row.anchors.is_empty()),
            "a narrowing in the window refuses the stale AllWatch anchor: {row:?}",
        );
        assert_guard_released(&h);
    }

    /// **A stale write retries against the re-derived set and lands.** The
    /// first attempt is refused by a completed change between the check and
    /// the write; the retry takes a fresh snapshot and writes the anchor, so
    /// a busy set delays a follow rather than dropping it (#3289).
    #[test]
    fn a_stale_follow_write_retries_against_the_re_derived_set() {
        let h = harness();
        let watch = h.slack.watch_slack_conversation(
            "acme",
            "forge",
            Some("a"),
            "C1",
            SlackWatchMode::All,
            true,
        );
        let anchor = ThreadOwnerAnchor::subscribed(
            owner("forge", Some("a")),
            watch.id,
            ThreadAnchorClass::AllWatch,
        );
        let fired = Arc::new(AtomicBool::new(false));
        let first = Arc::new(AtomicBool::new(true));
        let slack = Arc::clone(&h.slack);
        let seen = Arc::clone(&fired);
        let seen_first = Arc::clone(&first);
        h.slack.set_follow_check_hook(Box::new(move || {
            if seen_first.swap(false, Ordering::SeqCst) {
                seen.store(true, Ordering::SeqCst);
                // An unrelated watch lands in the window: the set moves
                // without touching this anchor's subscription.
                slack.add_slack_subscription(
                    sub_for_conversation("forge", Some("other"), "C2"),
                    false,
                );
            }
        }));

        h.slack.follow_slack_thread("acme", "C1", "100.0", &anchor, &recent_ts());

        assert!(fired.load(Ordering::SeqCst), "the between-check probe fired");
        let row = h.store.thread("acme", "C1", "100.0").expect("the retry writes the anchor");
        assert!(
            row.anchors.iter().any(|held| {
                matches!(held.origin(), AnchorOrigin::Subscription(id) if id == watch.id)
            }),
            "the re-derived attempt lands the anchor: {row:?}",
        );
    }

    /// **A removal between the check and the write refuses the follow.** The
    /// two unsubscribes bump without a store write to order them against a
    /// follow's database lock, so the re-check is what stops the anchor: a
    /// subscription removed in the window must not keep an AllWatch anchor
    /// (#3289).
    #[test]
    fn a_removal_between_the_check_and_the_write_refuses_the_follow() {
        let h = harness();
        let watch = h.slack.watch_slack_conversation(
            "acme",
            "forge",
            Some("a"),
            "C1",
            SlackWatchMode::All,
            true,
        );
        let anchor = ThreadOwnerAnchor::subscribed(
            owner("forge", Some("a")),
            watch.id,
            ThreadAnchorClass::AllWatch,
        );
        let fired = Arc::new(AtomicBool::new(false));
        let first = Arc::new(AtomicBool::new(true));
        let slack = Arc::clone(&h.slack);
        let seen = Arc::clone(&fired);
        let seen_first = Arc::clone(&first);
        let id = watch.id;
        h.slack.set_follow_check_hook(Box::new(move || {
            if seen_first.swap(false, Ordering::SeqCst) {
                seen.store(true, Ordering::SeqCst);
                slack.remove_slack_subscription_owned_by("forge", id, Some("a"));
            }
        }));

        h.slack.follow_slack_thread("acme", "C1", "100.0", &anchor, &recent_ts());

        assert!(fired.load(Ordering::SeqCst), "the between-check probe fired");
        assert!(
            h.store.thread("acme", "C1", "100.0").is_none(),
            "the removal refuses the stale AllWatch anchor",
        );
    }

    /// **The cursor cleanup's coverage check and its drop are one critical
    /// section.** Proven from inside the store write: `try_lock` there
    /// answers `None` while the cleanup holds the subscription guard, so a
    /// watcher landing between the two cannot lose the cursor it just
    /// baselined from (#3289).
    #[test]
    fn the_cursor_cleanup_checks_and_drops_under_one_guard() {
        let h = harness();
        let sub = sub_for_conversation("forge", Some("a"), "C2");
        h.slack.set_slack_watermark("acme", "C2", "100.0");
        let fired = Arc::new(AtomicBool::new(false));
        let slack = Arc::clone(&h.slack);
        let seen = Arc::clone(&fired);
        *h.store.before_remove_watermark.lock() = Some(Box::new(move || {
            seen.store(true, Ordering::SeqCst);
            assert!(
                slack.slack_subs.try_lock().is_none(),
                "the cursor's check and drop share the subscription guard",
            );
        }));

        h.slack.clear_slack_cursors_after_removal(&sub);

        assert!(fired.load(Ordering::SeqCst), "the cleanup dropped the uncovered cursor");
        assert_eq!(h.store.watermark("acme", "C2"), None, "and the cursor is gone");
    }

    /// **A slow store write does not block a subscription read.** The
    /// subscription guard is not held across the store's commit: under disk
    /// pressure every subscription read - event matching, `slack__list`, the
    /// Inspector - waited with no timeout until the follow's fsync returned
    /// (#3289).
    #[test]
    fn a_slow_follow_write_does_not_block_a_subscription_read() {
        let h = harness();
        let watch = h.slack.watch_slack_conversation(
            "acme",
            "forge",
            Some("a"),
            "C1",
            SlackWatchMode::All,
            true,
        );
        let anchor = ThreadOwnerAnchor::subscribed(
            owner("forge", Some("a")),
            watch.id,
            ThreadAnchorClass::AllWatch,
        );
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        *h.store.block_thread_update.lock() =
            Some(BlockingThreadUpdate { entered: entered_tx, release: release_rx });
        let follow = {
            let slack = Arc::clone(&h.slack);
            std::thread::spawn(move || {
                slack.follow_slack_thread("acme", "C1", "100.0", &anchor, &recent_ts());
            })
        };
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the follow reached its store write");

        // The write is held open inside the store, as redb's commit is under
        // disk pressure; a subscription read must answer without waiting.
        let (read_tx, read_rx) = std::sync::mpsc::channel();
        let read = {
            let slack = Arc::clone(&h.slack);
            std::thread::spawn(move || {
                let _ = read_tx.send(slack.slack_subscriptions_for_project("forge").len());
            })
        };
        let visible = read_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("a subscription read answers while a follow's store write is in progress");
        assert_eq!(visible, 1, "the read sees the live subscription");

        let _ = release_tx.send(());
        follow.join().expect("the follow finishes");
        read.join().expect("the read finishes");
    }

    /// **The learned class is per workspace.** Two workspaces can hold a
    /// conversation with the same id and different classes; a class learned
    /// in one must not classify the other.
    #[test]
    fn the_class_cache_is_per_workspace() {
        let h = harness();
        let mut dm = listing("D1");
        dm.is_channel = false;
        dm.is_im = true;
        dm.user = Some("U9".to_owned());
        h.slack.remember_conversation_class("acme", dm.clone());

        let learned = h.slack.conversation_class("acme", "D1").expect("acme learned its class");
        assert!(learned.is_im, "the learned DM class is kept");
        assert_eq!(learned.user.as_deref(), Some("U9"));
        assert!(
            h.slack.conversation_class("other", "D1").is_none(),
            "another workspace learned nothing",
        );

        h.slack.remember_conversation_class("other", listing("D1"));
        let kept = h.slack.conversation_class("acme", "D1").expect("acme keeps its class");
        assert!(kept.is_im, "one workspace's class does not overwrite another's");
    }

    /// A participant is not an owner: the subscription prune leaves it on
    /// the row, so quieting the channel keeps the seat in the thread. The
    /// row ends on the idle window, participants included.
    #[test]
    fn a_participant_survives_the_prune_and_goes_with_the_idle_window() {
        let h = harness();
        let live = recent_ts();
        let seat = owner("forge", Some("tester"));
        h.store.inner.lock().threads.insert(
            ("acme".to_owned(), "C1".to_owned(), live.clone()),
            SlackThreadRecord {
                cursor: live.clone(),
                generation: 0,
                dm_class: None,
                edit_watermark: None,
                anchors: Vec::new(),
                owners: vec![owner("forge", None)],
                participants: vec![seat.clone()],
                participating: false,
            },
        );

        h.slack.prune_slack_threads("acme");
        let row = h.store.thread("acme", "C1", &live).expect("the participant keeps the row");
        assert!(row.owners.is_empty(), "the owner whose subscription is gone is pruned");
        assert_eq!(row.participants, vec![seat], "and the participant survives it");

        // The same clock that ends any followed thread ends this one.
        let old = "100.0".to_owned();
        h.store.inner.lock().threads.insert(
            ("acme".to_owned(), "C2".to_owned(), old.clone()),
            SlackThreadRecord {
                cursor: old.clone(),
                generation: 0,
                dm_class: None,
                edit_watermark: None,
                anchors: Vec::new(),
                owners: Vec::new(),
                participants: vec![owner("forge", Some("tester"))],
                participating: false,
            },
        );
        assert!(
            h.slack.slack_followed_threads("acme", "C2").is_empty(),
            "an idle row ends, participant included",
        );
        assert!(h.store.thread("acme", "C2", &old).is_none(), "the row is deleted, not filtered");
        assert_eq!(
            h.slack.slack_followed_conversations("acme"),
            vec!["C1".to_owned()],
            "and the sweep stops walking the idle conversation",
        );
    }

    /// The documented fail-closed arm: a cursor that does not parse reads
    /// as ancient, so the row drops rather than living forever.
    #[test]
    fn an_unparseable_thread_cursor_reads_as_ancient() {
        assert!(
            thread_idle_days("not-a-ts") >= DEFAULT_THREAD_IDLE_DAYS,
            "an unparseable cursor must drop the row, not keep it: {}",
            thread_idle_days("not-a-ts"),
        );
        assert_eq!(thread_idle_days(&recent_ts()), 0, "a fresh cursor is not idle");
    }

    /// A mention dug up a weeks-old thread: the row's idle clock runs
    /// from the follow (the mention's ts), never from the parent, or the
    /// thread would be dropped before its first reply walk.
    #[test]
    fn a_mention_in_an_old_thread_is_not_idle_dropped_by_its_parents_age() {
        let (host, _slack, _store) = host_with_c1_subscriber("forge", None);
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .expect("past the epoch")
            .as_secs();
        let twenty_days_ago = format!("{}.{:06}", now - 20 * 24 * 60 * 60, 0);

        host.follow_thread("acme", "C1", &twenty_days_ago, owner("forge", None), &recent_ts());

        let threads = host.followed_threads("acme", "C1");
        assert_eq!(
            threads.len(),
            1,
            "a thread followed now must survive a weeks-old parent: {threads:?}",
        );
    }

    /// Pruning runs at REMOVAL time, not only inside the sweep's listing:
    /// a thread whose only owner is removed is gone from the store
    /// before any sweep happens to list it.
    #[test]
    fn removing_the_last_owners_subscription_deletes_the_thread_row_at_once() {
        let (host, slack, _store) = host_with_c1_subscriber("forge", Some("tester"));
        let parent = recent_ts();
        host.follow_thread("acme", "C1", &parent, owner("forge", Some("tester")), &parent);

        let id = slack
            .slack_subscriptions_for_project("forge")
            .into_iter()
            .find(|sub| sub.team_role.as_deref() == Some("tester"))
            .expect("the tester's subscription")
            .id;
        assert!(slack.remove_slack_subscription_owned_by("forge", id, Some("tester")).is_some());

        assert_eq!(
            slack.slack_thread_watermark("acme", "C1", &parent).expect("read"),
            None,
            "the row is pruned at removal, never left for a sweep to find",
        );
    }

    /// Pruning keys on the SURVIVING subscription set, not on the removed
    /// owner identity: an owner whose C1 subscription is removed may
    /// still hold a Mentions subscription anchoring threads elsewhere.
    #[test]
    fn removing_one_subscription_keeps_the_owners_surviving_anchors() {
        let (host, slack, _store) = host_with_c1_subscriber("forge", Some("tester"));
        slack.add_slack_subscription(sub_mentions_for("forge", Some("tester")), true);
        let parent = recent_ts();
        host.follow_thread("acme", "C2", &parent, owner("forge", Some("tester")), &parent);

        let c1_id = slack
            .slack_subscriptions_for_project("forge")
            .into_iter()
            .find(|sub| {
                sub.target
                    == SlackSubscriptionTarget::Conversation {
                        id: "C1".to_owned(),
                        name: None,
                        mode: SlackWatchMode::All,
                    }
            })
            .expect("the C1 subscription")
            .id;
        assert!(slack.remove_slack_subscription_owned_by("forge", c1_id, Some("tester")).is_some());

        assert_eq!(
            host.followed_threads("acme", "C2").len(),
            1,
            "the owner's surviving Mentions subscription keeps its thread row",
        );
    }

    /// Thread teardown removes that thread's subscriptions - and only
    /// its own - from the active set, and prunes its thread rows in the
    /// same pass, so a delivery for it cannot fall through to the orchestrator.
    /// **This pins the end-to-end guarantee, not the rewrite alone**: the
    /// trailing prune would clear a broken rewrite's leftovers, so the
    /// rewrite's own removal is pinned by the store tests
    /// (`a_removal_drops_only_that_subscriptions_anchors`) and its partial
    /// failures by `a_rewrite_failure_still_settles_the_rows_it_removed`.
    /// The follows are real subscription anchors so the rewrite has a match
    /// to drop.
    #[test]
    fn worker_teardown_removes_its_subscriptions_and_threads_only() {
        let (host, slack, store) = host_with_c1_subscriber("forge", Some("a"));
        let b_sub = sub_for_conversation("forge", Some("b"), "C1");
        slack.add_slack_subscription(b_sub.clone(), true);
        let a_sub = slack
            .slack_subscriptions_for_project("forge")
            .into_iter()
            .find(|sub| sub.team_role.as_deref() == Some("a"))
            .expect("a's subscription");
        let shared = recent_ts();
        let solitary = recent_ts();
        let a_anchor = ThreadOwnerAnchor::subscribed(
            owner("forge", Some("a")),
            a_sub.id,
            ThreadAnchorClass::AllWatch,
        );
        let b_anchor = ThreadOwnerAnchor::subscribed(
            owner("forge", Some("b")),
            b_sub.id,
            ThreadAnchorClass::AllWatch,
        );
        // One row both subscriptions anchored, one a alone anchored.
        host.follow_thread_anchored("acme", "C1", &shared, a_anchor.clone(), &shared);
        host.follow_thread_anchored("acme", "C1", &shared, b_anchor, &shared);
        host.follow_thread_anchored("acme", "C1", &solitary, a_anchor, &solitary);

        slack.remove_slack_subscriptions_for_worker("forge", "a");

        let left = slack.slack_subscriptions_for_project("forge");
        assert_eq!(left.len(), 1, "a's subscription is gone, b's remains");
        assert_eq!(left[0].team_role.as_deref(), Some("b"));
        assert!(
            store.thread("acme", "C1", &solitary).is_none(),
            "the row a alone anchored is gone with its owner",
        );
        let threads = host.followed_threads("acme", "C1");
        assert_eq!(threads.len(), 1, "only the shared row survives: {threads:?}");
        assert_eq!(threads[0].parent_ts, shared, "the shared row is the survivor");
        assert_eq!(
            threads[0].owners,
            vec![owner("forge", Some("b"))],
            "a's ownership is pruned, b keeps the thread",
        );
    }

    /// A despawned thread's PARTICIPATION goes with it, even when it held no
    /// subscription at all. A participant outlives subscriptions, and
    /// delivery for a dead label falls through to the project orchestrator, which is
    /// the one thing teardown must never cause - so the label is stripped
    /// from participants on the path that used to return early.
    #[tokio::test]
    async fn worker_teardown_strips_participation_even_with_no_subscription() {
        let h = harness();
        let parent = recent_ts();
        let seat = owner("forge", Some("a"));
        // Joining writes the row and starts the pump; the thread never
        // subscribed to anything.
        h.slack.join_slack_thread("acme", "C1", &parent, &seat, &parent);

        h.slack.remove_slack_subscriptions_for_worker("forge", "a");

        assert!(
            h.slack.slack_followed_threads("acme", "C1").is_empty(),
            "the despawned thread's participation is gone, and the row with it",
        );
    }

    /// The listing is where a pump learns its last row aged out: after a
    /// join started the pump, listing an aged-out row must stop it, or a
    /// subscription-less workspace wakes for the process lifetime. The row
    /// is a non-participating one - a participating row is exempt from the
    /// idle clock, pinned by its own test.
    #[tokio::test]
    async fn an_idle_row_aging_out_stops_the_pump() {
        let h = harness();
        let parent = recent_ts();
        let seat = owner("forge", Some("tester"));
        h.slack.join_slack_thread("acme", "C1", &parent, &seat, &parent);
        assert_eq!(h.slack.pump_labels(), vec!["acme".to_owned()], "the join started it");

        // Age the row past the window and leave it a participant the user is
        // not in: the shape a row written before the flag existed takes.
        {
            let mut inner = h.store.inner.lock();
            let record = inner
                .threads
                .get_mut(&("acme".to_owned(), "C1".to_owned(), parent.clone()))
                .expect("the row exists");
            record.cursor = "100.0".to_owned();
            record.participating = false;
        }
        assert!(h.slack.slack_followed_threads("acme", "C1").is_empty(), "the idle row is dropped");
        assert!(h.slack.pump_labels().is_empty(), "and the pump it started goes with it");
    }

    #[test]
    fn advancing_a_thread_cursor_keeps_its_owners() {
        let (host, _slack, store) = host_with_c1_subscriber("forge", Some("tester"));
        let parent = recent_ts();
        host.follow_thread("acme", "C1", &parent, owner("forge", Some("tester")), &parent);
        let advanced = recent_ts();
        let row = store.thread("acme", "C1", &parent).expect("the row the follow created");
        let generation = row.generation;
        let destinations = row.owners.clone();
        host.set_thread_watermark("acme", "C1", &parent, &advanced, generation, &destinations);
        assert_eq!(
            host.thread_watermark("acme", "C1", &parent).expect("read"),
            Some(advanced),
            "the cursor advances to the newest delivered reply",
        );
        assert_eq!(
            host.followed_threads("acme", "C1")[0].owners,
            vec![owner("forge", Some("tester"))],
            "and the owners ride along untouched",
        );
    }

    /// **The thread cursor only moves forward.** The production comment on
    /// [`super::Slack::set_slack_thread_watermark`] carries the full rule:
    /// the gate race, the loss for unedited replies, and the re-read cost.
    #[test]
    fn a_thread_cursor_never_moves_backwards() {
        let (host, _slack, store) = host_with_c1_subscriber("forge", Some("tester"));
        let parent = recent_ts();
        host.follow_thread("acme", "C1", &parent, owner("forge", Some("tester")), &parent);
        let row = store.thread("acme", "C1", &parent).expect("the row the follow created");
        let generation = row.generation;
        let destinations = row.owners.clone();
        let secs: u64 =
            parent.split('.').next().expect("a seconds prefix").parse().expect("numeric");
        let advanced = format!("{}.000000", secs + 120);

        host.set_thread_watermark("acme", "C1", &parent, &advanced, generation, &destinations);
        host.set_thread_watermark("acme", "C1", &parent, &parent, generation, &destinations);

        assert_eq!(
            host.thread_watermark("acme", "C1", &parent).expect("read"),
            Some(advanced),
            "a stale write does not roll the cursor back",
        );
    }

    #[test]
    fn a_conversation_already_watched_is_not_auto_subscribed_again() {
        let h = harness();
        h.slack.add_slack_subscription(sub_mentions_for("forge", None), true);
        h.slack.add_slack_subscription(sub_for_conversation("forge", None, "C1"), true);

        assert!(
            !h.slack.auto_subscribe_slack_conversation("acme", "C1", "200.1", None),
            "a conversation that owner already watches adds nothing",
        );
        assert_eq!(
            h.slack.slack_subscriptions_for_project("forge").len(),
            2,
            "and no third record",
        );
    }

    /// **A held mark does not age out while a sweep still asks.** A
    /// replacement window can outlive the remember time; the sweep's ask
    /// refreshes the hold, so the message is not claimed again behind a
    /// successor that will run it (#3225, M1).
    #[test]
    fn a_held_mark_refreshes_on_every_ask() {
        let h = harness();
        let held_message = message("C1", "200.1");
        let batch = || vec![held_message.clone()];
        assert_eq!(h.slack.slack_delivery_claim("forge", None, batch()).0.len(), 1);

        h.slack.age_delivery_marks_for_test(DELIVERY_REMEMBER + Duration::from_secs(1));
        let (pending, held) = h.slack.slack_delivery_claim("forge", None, batch());
        assert!(pending.is_empty(), "the ask refreshes a live hold instead of re-claiming it");
        assert_eq!(held, vec!["200.1".to_owned()], "and the caller still learns the ts is held");

        // **An abandoned hold still ages out.** A different batch's ask does
        // not touch this mark, so the claim that follows takes the message
        // again rather than stranding it in flight forever.
        h.slack.age_delivery_marks_for_test(DELIVERY_REMEMBER + Duration::from_secs(1));
        assert_eq!(
            h.slack.slack_delivery_claim("forge", None, vec![message("C2", "300.1")]).0.len(),
            1,
            "an ask for another message prunes the untouched mark",
        );
        assert_eq!(
            h.slack.slack_delivery_claim("forge", None, batch()).0.len(),
            1,
            "so the lapsed message is claimable again",
        );
    }

    #[test]
    fn a_redelivered_message_is_claimed_once() {
        let h = harness();
        let message = message("C1", "200.1");
        let batch = || vec![message.clone()];

        let (pending, held) = h.slack.slack_delivery_claim("forge", None, batch());
        assert_eq!(pending.len(), 1, "the first delivery is claimed");
        assert!(held.is_empty(), "and nothing held it");
        // A claim in flight is not a delivery: the same ts is Held, not a
        // re-run, until the claim commits.
        let (pending, held) = h.slack.slack_delivery_claim("forge", None, batch());
        assert!(pending.is_empty(), "another in-flight hand-off holds it");
        assert_eq!(held, vec!["200.1".to_owned()], "and the caller learns which ts is held");
        h.slack.slack_delivery_commit("forge", None, &batch());
        let (pending, held) = h.slack.slack_delivery_claim("forge", None, batch());
        assert!(pending.is_empty(), "the same ts after a commit is a re-run");
        assert!(held.is_empty(), "which is delivered, not held");

        // A failed hand-off gives the claim back, so the sweep retries it.
        h.slack.slack_delivery_release("forge", None, &batch());
        assert_eq!(
            h.slack.slack_delivery_claim("forge", None, batch()).0.len(),
            1,
            "a released claim is retried, not lost",
        );
    }

    /// **A release gives back whatever mark the message carries.** A claim is
    /// never committed before its prompt starts, so a release cannot name its
    /// own mark: it removes the current one, including a mark a later
    /// hand-off recorded after a sweep refreshed the hold. That is the
    /// never-committed contract, and it is what makes a failed park re-offer
    /// (#3284, L6).
    #[test]
    fn a_release_gives_back_the_mark_the_message_carries() {
        let h = harness();
        let message = message("C1", "210.1");
        let batch = || vec![message.clone()];

        // A sweep re-asks a held message, refreshing its in-flight mark, and
        // a later hand-off commits it.
        assert_eq!(h.slack.slack_delivery_claim("forge", None, batch()).0.len(), 1);
        let (pending, held) = h.slack.slack_delivery_claim("forge", None, batch());
        assert!(pending.is_empty(), "the re-ask is held, not claimed");
        assert_eq!(held, vec!["210.1".to_owned()], "and the sweep waits on it");
        h.slack.slack_delivery_commit("forge", None, &batch());

        // The original claim is released late; the mark goes back.
        h.slack.slack_delivery_release("forge", None, &batch());
        assert_eq!(
            h.slack.slack_delivery_claim("forge", None, batch()).0.len(),
            1,
            "the release gives back the mark whichever hand-off recorded it",
        );
    }

    /// **The check and the record are one lock.** Two pumps holding the same
    /// message at once - the mention sweep and a conversation walk - must
    /// not both pass a check-then-commit pair and both dispatch it.
    #[test]
    fn concurrent_claims_of_one_message_have_one_winner() {
        let h = std::sync::Arc::new(harness());
        let message = message("C1", "200.2");

        let mut winners = 0usize;
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..2)
                .map(|_| {
                    let h = std::sync::Arc::clone(&h);
                    let batch = vec![message.clone()];
                    scope.spawn(move || h.slack.slack_delivery_claim("forge", None, batch).0.len())
                })
                .collect();
            for handle in handles {
                winners += handle.join().expect("the claim thread finishes");
            }
        });

        assert_eq!(winners, 1, "exactly one pump may claim the message");
    }

    /// **The delivery memory outlasts the mention overlap.** The overlap
    /// re-offers hits behind the cursor for `MENTION_OVERLAP`, so a memory
    /// that lapsed at the same span would hand the newest hit over again on
    /// the very pass the overlap still offers it.
    #[test]
    fn the_delivery_memory_outlasts_the_mention_overlap_by_a_pass() {
        let h = harness();
        let message = message("C1", "1700000000.000100");
        assert_eq!(h.slack.slack_delivery_claim("forge", None, vec![message.clone()]).0.len(), 1,);
        h.slack.slack_delivery_commit("forge", None, std::slice::from_ref(&message));

        // Age the memory to the overlap plus one mention pass: the overlap
        // still offers the hit there, so the memory has to hold it.
        let age = MENTION_OVERLAP + Duration::from_secs(MENTION_POLL_SECONDS);
        let at = std::time::Instant::now().checked_sub(age).expect("the clock is past the span");
        for mark in h.slack.slack_recently_delivered.lock().values_mut() {
            *mark = DeliveryMark::Delivered(at);
        }

        assert!(
            h.slack.slack_delivery_claim("forge", None, vec![message.clone()]).0.is_empty(),
            "a hit the overlap still offers is a repeat, not a fresh delivery",
        );
    }

    /// **The delivery memory outlasts the thread walk's own cycle.** A
    /// failed hand-off holds the thread cursor, and the slice revisits that
    /// thread on its next cycle - about thirty minutes at worst for the
    /// measured 725 rows at the conversation share. A memory shorter than
    /// the cycle re-delivers the held replies to every owner when the
    /// revisit lands.
    #[test]
    fn the_delivery_memory_outlasts_the_thread_slice_cycle() {
        let h = harness();
        let message = message("C1", "1700000000.000100");
        assert_eq!(h.slack.slack_delivery_claim("forge", None, vec![message.clone()]).0.len(), 1,);
        h.slack.slack_delivery_commit("forge", None, std::slice::from_ref(&message));

        // The worst measured 725-thread cycle is about 30 minutes; age the
        // memory past that plus a pass, and the held replies are still a
        // repeat, not news. A memory that only covered the common 20-minute
        // cycle would re-deliver at the tail of a busy set.
        let at = std::time::Instant::now()
            .checked_sub(Duration::from_secs(35 * 60))
            .expect("the clock is past the span");
        for mark in h.slack.slack_recently_delivered.lock().values_mut() {
            *mark = DeliveryMark::Delivered(at);
        }

        assert!(
            h.slack.slack_delivery_claim("forge", None, vec![message.clone()]).0.is_empty(),
            "a thread the slice revisits after the worst cycle is a re-run, not a redelivery",
        );
    }

    /// The delivery memory makes a sweep re-run idempotent, and an edit is
    /// not a re-run: a correction keeps the message's ts, so the edit ts
    /// is part of the identity or the correction is swallowed as already
    /// delivered.
    #[test]
    fn a_correction_is_a_new_delivery_while_a_re_run_is_not() {
        let h = harness();
        let message = message("C1", "200.1");
        assert_eq!(h.slack.slack_delivery_claim("forge", None, vec![message.clone()]).0.len(), 1,);
        h.slack.slack_delivery_commit("forge", None, std::slice::from_ref(&message));

        let corrected = SlackMessage {
            text: "deploy is RED".to_owned(),
            edited: Some("250.1".to_owned()),
            ..message
        };
        assert_eq!(
            h.slack.slack_delivery_claim("forge", None, vec![corrected.clone()]).0.len(),
            1,
            "an edit past the delivered version is a new delivery, not a duplicate",
        );
        h.slack.slack_delivery_commit("forge", None, std::slice::from_ref(&corrected));
        assert!(
            h.slack.slack_delivery_claim("forge", None, vec![corrected.clone()]).0.is_empty(),
            "and the same edit re-run is the duplicate the memory is for",
        );
    }

    /// An orchestrator and a thread in one project are two destinations: one
    /// delivery must never mark the other as already done.
    #[test]
    fn a_delivery_to_one_owner_never_dedupes_another_owners() {
        let h = harness();
        let message = message("C1", "200.1");

        assert_eq!(h.slack.slack_delivery_claim("forge", None, vec![message.clone()]).0.len(), 1,);
        assert_eq!(
            h.slack.slack_delivery_claim("forge", Some("tester"), vec![message.clone()]).0.len(),
            1,
            "the thread's delivery is its own, never the orchestrator's duplicate",
        );
    }

    /// The own-post ledger is read by the workspace and the conversation, so
    /// a harness that swapped either would leave every delivery test green.
    #[test]
    fn the_own_post_port_reads_the_ledger_by_workspace_and_conversation() {
        let (host, slack, _store) = host_with_c1_subscriber("forge", None);
        let forge = owner("forge", None);
        slack.record_slack_own_post("acme", "C1", "1700000000.000100", Some(&forge));

        assert!(
            host.own_post_by("acme", "C1", "1700000000.000100", &forge),
            "the recorded row is read back",
        );
        assert!(
            host.own_post_any("acme", "C1", "1700000000.000100"),
            "the any-owner read sees it, whoever recorded it",
        );
        assert!(
            !host.own_post_by("acme", "C2", "1700000000.000100", &forge),
            "another conversation's ledger does not answer for it",
        );
        assert!(
            !host.own_post_any("acme", "C2", "1700000000.000100"),
            "the any-owner read is scoped by conversation too",
        );
        assert!(
            !host.own_post_by("beta", "C1", "1700000000.000100", &forge),
            "another workspace's ledger does not answer for it",
        );
    }

    /// A post is addressed by whichever name the caller had: a DM by user
    /// id, a channel by name. The sweep holds the conversation and asks
    /// under each of its names.
    #[test]
    fn an_in_flight_mark_is_per_call_and_per_guard() {
        let h = harness();
        let host = SlackSubsystemHost::new(&h.slack);

        // Two calls into one conversation at once: the first to finish
        // does not clear the other's stamp.
        let first = h.slack.begin_slack_post("acme", "C789");
        let second = h.slack.begin_slack_post("acme", "C789");
        assert!(host.post_in_flight("acme", "C789").is_some(), "both calls are in flight");
        assert!(
            host.post_in_flight("beta", "C789").is_none(),
            "and only in the workspace that took the mark",
        );
        assert!(host.post_in_flight("acme", "C790").is_none(), "and only for that conversation");
        drop(first);
        assert!(
            host.post_in_flight("acme", "C789").is_some(),
            "one call finishing does not clear an overlapping one",
        );
        drop(second);
        assert!(host.post_in_flight("acme", "C789").is_none(), "the last one clears the mark");
    }

    /// **A gone conversation's verdict is per workspace and per
    /// conversation, and the directory naming it clears it.** The mark
    /// decides only whether the sweep attempts the read: it is not a record
    /// of the user's subscription, so another channel or another workspace
    /// is untouched.
    #[test]
    fn a_gone_conversation_verdict_is_per_conversation_and_clears() {
        let h = harness();
        let host = SlackSubsystemHost::new(&h.slack);

        assert!(!host.conversation_gone("acme", "C1"), "no verdict before a read fails");
        host.set_conversation_gone("acme", "C1", true);
        assert!(host.conversation_gone("acme", "C1"), "the failed conversation is marked");
        assert!(!host.conversation_gone("acme", "C2"), "another conversation is untouched");
        assert!(!host.conversation_gone("beta", "C1"), "and another workspace's C1");

        host.set_conversation_gone("acme", "C1", false);
        assert!(
            !host.conversation_gone("acme", "C1"),
            "the directory naming it clears the verdict",
        );
    }

    /// **A new watch retries a conversation an earlier watch found gone.**
    /// The verdict came from the earlier read, not the subscription being
    /// created now; keeping it would skip the new subscription forever for a
    /// conversation the directory never names.
    #[test]
    fn watching_a_gone_conversation_again_clears_the_verdict() {
        let h = harness();
        let host = SlackSubsystemHost::new(&h.slack);
        host.set_conversation_gone("acme", "C1", true);

        h.slack.watch_slack_conversation("acme", "forge", None, "C1", SlackWatchMode::All, false);

        assert!(!host.conversation_gone("acme", "C1"), "the new watch clears the old verdict");
    }

    /// **The mention-pull watch clears a gone verdict too.** A conversation
    /// pulled in by a mention is never named by the directory (the user is
    /// not in it), so only this clear can release a verdict from an earlier
    /// watch; both watch paths share it.
    #[test]
    fn an_auto_subscribed_gone_conversation_clears_the_verdict() {
        let h = harness();
        h.slack.add_slack_subscription(sub_mentions_for("forge", None), false);
        let host = SlackSubsystemHost::new(&h.slack);
        host.set_conversation_gone("acme", "C1", true);

        assert!(
            h.slack.auto_subscribe_slack_conversation("acme", "C1", "150.0", None),
            "the mention pulls the conversation in",
        );
        assert!(!host.conversation_gone("acme", "C1"), "the auto-subscribe clears the old verdict");
    }

    /// **The production host keeps only the watched workspace's gone
    /// verdicts.** A no-op retain would leave every unwatched verdict
    /// standing, and an inverted workspace predicate would drop the watched
    /// ones and keep the rest.
    #[test]
    fn the_production_host_retains_only_watched_gone_verdicts() {
        let h = harness();
        let host = SlackSubsystemHost::new(&h.slack);
        host.set_conversation_gone("acme", "C1", true);
        host.set_conversation_gone("acme", "C2", true);
        host.set_conversation_gone("beta", "C1", true);

        let watched: HashSet<String> = ["C1".to_owned()].into_iter().collect();
        host.retain_conversation_gone("acme", &watched);

        assert!(host.conversation_gone("acme", "C1"), "the watched verdict stays");
        assert!(!host.conversation_gone("acme", "C2"), "the unwatched verdict is dropped");
        assert!(host.conversation_gone("beta", "C1"), "another workspace is untouched");
    }

    /// A mark past the request timeout is expired, not obeyed: a stalled
    /// call must not silence the conversation, and the expired row is
    /// dropped rather than re-checked forever.
    #[test]
    fn an_expired_in_flight_mark_is_not_obeyed() {
        let h = harness();
        let host = SlackSubsystemHost::new(&h.slack);
        let stale = Instant::now()
            .checked_sub(REQUEST_TIMEOUT)
            .and_then(|instant| instant.checked_sub(Duration::from_secs(1)))
            .expect("the clock is past the timeout");
        h.slack.slack_inflight.lock().insert(
            ("acme".to_owned(), "C789".to_owned()),
            vec![SlackPostStamp { id: 1, since: stale, warned: false }],
        );

        assert!(
            host.post_in_flight("acme", "C789").is_none(),
            "an expired mark is expired, never obeyed",
        );
        assert!(
            h.slack.slack_inflight.lock().is_empty(),
            "and it is dropped, not left to be re-checked",
        );
    }

    /// An old guard that outlived its stamp must not clear a newer call's
    /// mark: `Drop` removes only the stamp it took.
    #[test]
    fn an_expired_guards_drop_leaves_a_newer_mark_alone() {
        let h = harness();
        let host = SlackSubsystemHost::new(&h.slack);

        let old = h.slack.begin_slack_post("acme", "C789");
        let stale = Instant::now()
            .checked_sub(REQUEST_TIMEOUT)
            .and_then(|instant| instant.checked_sub(Duration::from_secs(1)))
            .expect("the clock is past the timeout");
        h.slack
            .slack_inflight
            .lock()
            .get_mut(&("acme".to_owned(), "C789".to_owned()))
            .expect("the old guard's entry")
            .first_mut()
            .expect("its stamp")
            .since = stale;
        assert!(
            host.post_in_flight("acme", "C789").is_none(),
            "the old stamp is expired and pruned",
        );

        let fresh = h.slack.begin_slack_post("acme", "C789");
        drop(old);
        assert!(
            host.post_in_flight("acme", "C789").is_some(),
            "the old guard's drop must not clear the newer call's mark",
        );
        drop(fresh);
        assert!(host.post_in_flight("acme", "C789").is_none(), "and the newer one clears it");
    }

    /// **The real host is what seeds the clocks**, and nothing else drives
    /// it: a new row is a first walk, its edit watermark starts at the seed,
    /// and the mark is cleared only by the walk that read it.
    #[test]
    fn a_new_thread_seeds_its_clocks_and_the_first_walk_mark() {
        let (host, slack, _store) = host_with_c1_subscriber("forge", Some("tester"));
        // A seed inside the idle window, or the host refuses to write the row
        // at all.
        let since = format!(
            "{}.000000",
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .expect("the clock is past the epoch")
                .as_secs()
        );
        slack.follow_slack_thread("acme", "C1", "100.0", &anchor("forge", Some("tester")), &since);

        assert!(host.thread_first_walk("acme", "C1", "100.0"), "a new row is a first walk");
        assert!(host.thread_first_walk("acme", "C1", "100.0"), "a peek does not consume the mark");
        assert_eq!(
            host.thread_edit_watermark("acme", "C1", "100.0").as_deref(),
            Some(since.as_str()),
            "the edit watermark starts at the row's seed",
        );
        let generation = slack
            .store
            .thread("acme", "C1", "100.0")
            .expect("read")
            .expect("the row the follow created")
            .generation;
        host.clear_thread_first_walk("acme", "C1", "100.0", generation);
        assert!(!host.thread_first_walk("acme", "C1", "100.0"), "and is cleared once read");

        host.mark_thread_full_read("acme", "C1", "100.0", Instant::now(), generation);
        assert!(
            host.thread_full_read_at("acme", "C1", "100.0").is_some(),
            "a whole-read attempt is stamped",
        );

        slack.follow_slack_thread("acme", "C1", "100.0", &anchor("forge", None), &since);
        assert!(
            !host.thread_first_walk("acme", "C1", "100.0"),
            "following an existing row again does not re-arm the mark",
        );
    }

    /// **A pruned thread forgets its clocks**, so the maps do not leak a row
    /// that no longer exists and a re-follow starts clean.
    #[test]
    fn a_pruned_thread_forgets_its_clocks() {
        let h = harness();
        let slack = Arc::clone(&h.slack);
        let host = SlackSubsystemHost::new(&h.slack);
        let since = format!(
            "{}.000000",
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .expect("the clock is past the epoch")
                .as_secs()
        );
        slack.follow_slack_thread("acme", "C1", "100.0", &anchor("forge", Some("gone")), &since);
        assert!(host.thread_first_walk("acme", "C1", "100.0"));
        assert!(host.thread_edit_watermark("acme", "C1", "100.0").is_some());

        slack.prune_slack_threads("acme");

        assert!(!host.thread_first_walk("acme", "C1", "100.0"), "the first-walk mark is gone");
        assert_eq!(
            host.thread_edit_watermark("acme", "C1", "100.0"),
            None,
            "and the edit watermark with it",
        );
        assert_eq!(host.thread_full_read_at("acme", "C1", "100.0"), None, "as is the stamp");
    }

    /// **A correction already delivered must not come back after a restart.**
    /// The thread's edit stamp lives on its durable row; a process-lifetime
    /// map holding it empties on restart, and the next whole read then judges
    /// every edited reply against nothing and hands them all over again.
    #[test]
    fn a_restart_does_not_re_offer_a_thread_edit_already_delivered() {
        let (host, slack, _store) = host_with_c1_subscriber("forge", Some("tester"));
        let since = format!(
            "{}.000000",
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .expect("the clock is past the epoch")
                .as_secs()
        );
        slack.follow_slack_thread("acme", "C1", "100.0", &anchor("forge", Some("tester")), &since);
        // The pump hands over a reply's correction and records its stamp; a
        // newer reply then moves the reply cursor past it.
        let row = slack
            .store
            .thread("acme", "C1", "100.0")
            .expect("read")
            .expect("the row the follow created");
        let generation = row.generation;
        let destinations: Vec<SlackThreadOwner> =
            row.owners.iter().chain(row.participants.iter()).cloned().collect();
        host.set_thread_edit_watermark("acme", "C1", "100.0", "990.0", generation);
        host.set_thread_watermark("acme", "C1", "100.0", "995.0", generation, &destinations);

        // A restart keeps the store and drops every process-lifetime clock.
        slack.forget_thread_clocks("acme", "C1", "100.0", generation);

        assert_eq!(
            host.thread_edit_watermark("acme", "C1", "100.0").as_deref(),
            Some("990.0"),
            "the delivered correction's stamp has to survive the restart, or the next whole \
             read re-offers it",
        );
    }

    /// **The stamp only moves forward.** A caller that read a stale value -
    /// a store read that failed, say - must not roll a newer stamp back.
    #[test]
    fn an_older_edit_stamp_does_not_roll_the_stored_one_back() {
        let (host, slack, _store) = host_with_c1_subscriber("forge", Some("tester"));
        let since = recent_ts();
        let secs: u64 =
            since.split('.').next().expect("a seconds prefix").parse().expect("numeric");
        let newer = format!("{}.000000", secs + 120);
        let older = format!("{}.000000", secs + 60);
        slack.follow_slack_thread("acme", "C1", "100.0", &anchor("forge", Some("tester")), &since);
        let generation = slack
            .store
            .thread("acme", "C1", "100.0")
            .expect("read")
            .expect("the row the follow created")
            .generation;
        host.set_thread_edit_watermark("acme", "C1", "100.0", &newer, generation);
        host.set_thread_edit_watermark("acme", "C1", "100.0", &older, generation);

        assert_eq!(
            host.thread_edit_watermark("acme", "C1", "100.0").as_deref(),
            Some(newer.as_str()),
            "the cache keeps the newer stamp",
        );
        slack.forget_thread_clocks("acme", "C1", "100.0", generation);
        // With the cache empty the guard has only the row to compare
        // against: a stale caller arriving after a restart must not roll it
        // back.
        host.set_thread_edit_watermark("acme", "C1", "100.0", &older, generation);
        assert_eq!(
            host.thread_edit_watermark("acme", "C1", "100.0").as_deref(),
            Some(newer.as_str()),
            "and the row keeps it, so a restart cannot roll it back",
        );
    }

    /// A cursor survives while ANY subscription still covers its
    /// conversation: one owner leaving must not reset the other's window.
    #[test]
    fn a_surviving_second_subscription_keeps_the_conversation_cursor() {
        let h = harness();
        h.slack.add_slack_subscription(sub_for_conversation("forge", None, "C1"), true);
        h.slack.add_slack_subscription(sub_for_conversation("forge", Some("tester"), "C1"), true);
        h.slack.set_slack_watermark("acme", "C1", "100.0");

        let orchestrator_id = h
            .slack
            .slack_subscriptions_for_project("forge")
            .into_iter()
            .find(|sub| sub.team_role.is_none())
            .expect("the orchestrator's subscription")
            .id;
        assert!(
            h.slack.remove_slack_subscription_owned_by("forge", orchestrator_id, None).is_some()
        );

        assert_eq!(
            h.store.watermark("acme", "C1"),
            Some("100.0".to_owned()),
            "the thread still watches C1, so its pending window survives",
        );
    }

    /// The mention cursor follows the same rule: with the last Mentions
    /// subscription gone it is cleared, because the mention sweep has no
    /// baseline arm and a stale cursor would replay the whole stream.
    #[test]
    fn removing_the_last_mentions_subscription_clears_the_mention_cursor() {
        let h = harness();
        h.slack.add_slack_subscription(sub_mentions_for("forge", None), true);
        h.slack.set_slack_watermark("acme", MENTION_CURSOR, "100.0");

        let id = h.slack.slack_subscriptions_for_project("forge")[0].id;
        assert!(h.slack.remove_slack_subscription_owned_by("forge", id, None).is_some());

        assert_eq!(
            h.store.watermark("acme", MENTION_CURSOR),
            None,
            "a stale mention cursor would replay the entire stream",
        );
    }

    /// A run whose store could not open keeps its in-memory set and writes
    /// nothing durable: the no-store path the availability gate preserves.
    #[test]
    fn a_run_with_no_store_keeps_its_in_memory_set() {
        let clients = Arc::new(
            SlackWorkspaces::from_config(&[cfg("acme", "xoxp-test")], &reqwest::Client::new())
                .expect("clients"),
        );
        let store = Arc::new(TestStore::absent());
        let emit = Arc::new(TestEmit::answering());
        let sink = Arc::new(TestSink::default());
        let http: Arc<PumpHttp> = Arc::new(|_timeout| Ok(reqwest::Client::new()));
        let slack = Arc::new(Slack::new(
            clients,
            vec![cfg("acme", "xoxp-test")],
            Vec::new(),
            false,
            SlackSeams { store: Arc::clone(&store) as Arc<dyn SlackStore>, emit, sink, http },
        ));

        slack.add_slack_subscription(sub_for_conversation("forge", None, "C1"), true);

        assert!(
            store.subscriptions().is_empty(),
            "a run with no store refuses every durable write, not only reads",
        );
        assert_eq!(
            slack.slack_subscriptions_for_project("forge").len(),
            1,
            "the subscription is still in the set the pumps sweep",
        );
        assert!(!slack.slack_has_cursor("acme", "C1"), "no store means no cursor");
        assert!(slack.slack_followed_threads("acme", "C1").is_empty());
        assert!(!slack.slack_own_post_by("acme", "C1", "1.0", Some(&owner("forge", Some("a")))));
        assert_eq!(
            slack.slack_thread_edit_watermark("acme", "C1", "100.0"),
            None,
            "the no-store run judges every edit from the beginning",
        );

        // Every write, not only the subscription insert: the fake's store
        // refuses each one the way the port's no-store defaults do, so the
        // no-store paths cannot write durably while claiming not to.
        slack.follow_slack_thread("acme", "C1", "100.0", &anchor("forge", Some("a")), "100.0");
        slack.set_slack_thread_watermark("acme", "C1", "100.0", "101.0", 1, &[]);
        slack.set_slack_thread_edit_watermark("acme", "C1", "100.0", "101.0", 1);
        slack.mark_slack_thread_participating("acme", "C1", "100.0", 1);
        slack.name_slack_conversation("acme", "C1", "general");
        slack.record_slack_own_post("acme", "C1", "100.0", Some(&owner("forge", Some("a"))));

        assert!(store.thread("acme", "C1", "100.0").is_none(), "a thread write is refused");
        assert_eq!(store.watermark("acme", "C1"), None, "and a cursor write");
        assert!(
            !slack.slack_own_post_by("acme", "C1", "100.0", Some(&owner("forge", Some("a")))),
            "and the own-post ledger",
        );
    }

    /// The pump's delivery goes through the emit seam with the
    /// subscription's own owner, and its failure is reported rather than
    /// swallowed - the cursor must not advance over an undelivered batch.
    #[test]
    fn the_pump_delivers_through_the_emit_seam() {
        let h = harness();
        let sub = sub_for_conversation("forge", Some("tester"), "C1");
        let host = SlackSubsystemHost::new(&h.slack);
        let messages = vec![message("C1", "200.1")];

        assert!(
            matches!(
                host.deliver(
                    &sub.project,
                    sub.team_role.as_deref(),
                    &messages,
                    crate::slack::DeliveryClass::EveryReply,
                    &[],
                ),
                crate::slack::SlackDelivery::Committed { .. }
            ),
            "a successful delivery reports success",
        );
        assert_eq!(
            h.emit.delivered.lock().as_slice(),
            [("forge".to_owned(), Some("tester".to_owned()), messages.clone())],
            "the delivery names the subscription's project and owner",
        );

        h.emit.delivery_ok.store(false, Ordering::SeqCst);
        assert!(
            matches!(
                host.deliver(
                    &sub.project,
                    sub.team_role.as_deref(),
                    &messages,
                    crate::slack::DeliveryClass::EveryReply,
                    &[],
                ),
                crate::slack::SlackDelivery::Failed
            ),
            "a refused delivery reports failure",
        );
    }
}
