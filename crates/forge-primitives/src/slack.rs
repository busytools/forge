//! Slack connector shapes that cross a crate boundary: the `[[slack]]`
//! config entry an operator writes, the conversation shape
//! `users.conversations` reports, and the subscription record a session
//! creates.

use std::collections::HashMap;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// One `[[slack]]` entry. The token is a credential, so it lives in
/// `forge.toml` rather than in the state DB beside the subscriptions.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SlackConfig {
    /// Tells workspaces apart in the MCP tools and the Inspector.
    pub workspace: String,
    /// User token, `xoxp-...`.
    pub token: String,
    /// App-level token, `xapp-...`, that opens this workspace's Socket Mode
    /// connection. Optional: an entry without one is polling-only. The token
    /// acts for the app rather than the user, so it opens the socket but can
    /// read nothing; every read still goes through `token`.
    #[serde(default)]
    pub app_token: Option<String>,
    /// Sweep interval for this workspace, in seconds.
    #[serde(default = "default_poll_seconds")]
    pub poll_seconds: u64,
    /// Sweep interval for the DM class, in seconds. It covers every DM in the
    /// workspace rather than a list, so the clock bounds a pass rather than
    /// the inbox: a pass reads its share of the history allowance and
    /// resumes where it stopped, and the slower clock beside `poll_seconds`
    /// is what keeps the class inside the allowance it shares.
    #[serde(default = "default_dm_poll_seconds")]
    pub dm_poll_seconds: u64,
    /// A followed thread with nothing new for this many days is dropped:
    /// one that quiet is resolved in practice, whatever its parent's age.
    #[serde(default = "default_thread_idle_days")]
    pub thread_idle_days: u64,
    /// A block whose newest message is at or past this many hours old carries
    /// its age in its header. Zero turns the mark off; nothing is dropped.
    #[serde(default = "default_stale_after_hours")]
    pub stale_after_hours: u64,
}

/// Sweep interval a workspace gets when it names none. Slack's API
/// allowance is per workspace, and the DM class costs one history call per
/// DM conversation it covers, so a workspace with a large inbox wants its
/// own `poll_seconds`.
pub const DEFAULT_POLL_SECONDS: u64 = 5;

/// The fastest a workspace may set the conversation clock to. **The floor
/// is a conservative margin, not an exact boundary.** A pass's slice is the
/// share scaled to the interval, rounded down and then clamped to at least
/// one call, so the sustained rate is `max(1, share * interval / 60) * 60 /
/// interval`: a one-second clock spends sixty history and sixty reply calls
/// a minute, past Tier 3, while two to four seconds stay under the share -
/// and the per-pass clamp, not the clock, is what bounds a one-call burst.
/// Five seconds is where a pass is exactly the share (three calls, the same
/// thirty-six a minute a slower clock sustains), so the floor sits there
/// rather than on the lowest value that happens to fit. The value is
/// clamped up at pump start, and zero is refused at load because a zero
/// clock spins without sleeping.
pub const MIN_POLL_SECONDS: u64 = 5;

/// Idle window a workspace gets when it names none.
pub const DEFAULT_THREAD_IDLE_DAYS: u64 = 14;

/// Age a delivered block may reach before its header says so.
pub const DEFAULT_STALE_AFTER_HOURS: u64 = 24;

/// DM-class sweep interval a workspace gets when it names none.
///
/// **The DM pass is sliced, so this interval bounds a pass, not the inbox.**
/// A pass spends at most its share of the history allowance - twelve calls
/// at this clock - and resumes where it stopped, so the largest inbox
/// measured, 91 DMs, takes about eight passes to cycle, roughly twenty
/// minutes at one hundred and fifty seconds a pass. Between passes it waits
/// on its own clock, and its sustained rate is the twelve-call burst every
/// 150 seconds, 4.8 calls a minute, not a call per DM per pass.
///
/// The two clocks still spend one token's allowance for the same method, so
/// the floor is the same fact it always was: at a measured 77 calls a minute
/// the token was clean - 30 back-to-back `conversations.history` calls, no
/// 429 at all - and deliberately paced runs at 45 to 57 were comfortable, so
/// 77 is the highest rate observed rather than a projection.
pub const DEFAULT_DM_POLL_SECONDS: u64 = 150;

/// The fastest a workspace may set the DM clock to. **A conservative
/// margin, like [`MIN_POLL_SECONDS`]**: the sustained rate is `max(1, 12 *
/// interval / 60) * 60 / interval`, exactly the twelve-call class share at
/// ten seconds and under it down to five; only below five seconds does the
/// per-pass clamp (one call) push the class past the allowance it shares
/// with the conversation pass. The floor is set where the arithmetic is
/// exactly the share rather than at the last value that happens to fit.
pub const MIN_DM_POLL_SECONDS: u64 = 10;

fn default_poll_seconds() -> u64 {
    DEFAULT_POLL_SECONDS
}

fn default_dm_poll_seconds() -> u64 {
    DEFAULT_DM_POLL_SECONDS
}

fn default_thread_idle_days() -> u64 {
    DEFAULT_THREAD_IDLE_DAYS
}

fn default_stale_after_hours() -> u64 {
    DEFAULT_STALE_AFTER_HOURS
}

/// Hand-written because the token must never be printed, the same reason
/// `SlackClient` writes its own.
impl std::fmt::Debug for SlackConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SlackConfig")
            .field("workspace", &self.workspace)
            .field("token", &"[redacted]")
            .field("app_token", &self.app_token.as_ref().map(|_| "[redacted]"))
            .field("poll_seconds", &self.poll_seconds)
            .field("dm_poll_seconds", &self.dm_poll_seconds)
            .field("thread_idle_days", &self.thread_idle_days)
            .field("stale_after_hours", &self.stale_after_hours)
            .finish()
    }
}

/// Slack sends `purpose` and `topic` as objects carrying their text in
/// `value`, and omits both on a DM.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct SlackConversationText {
    #[serde(default)]
    pub value: String,
}

/// A conversation as `users.conversations` reports it. Fields Slack omits
/// per conversation type default rather than failing the whole decode.
#[derive(Debug, Clone, Deserialize)]
pub struct SlackConversation {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub is_channel: bool,
    #[serde(default)]
    pub is_private: bool,
    #[serde(default)]
    pub is_im: bool,
    #[serde(default)]
    pub is_mpim: bool,
    #[serde(default)]
    pub is_archived: bool,
    /// The other member's user id, present on a DM.
    #[serde(default)]
    pub user: Option<String>,
    #[serde(default)]
    pub purpose: Option<SlackConversationText>,
    #[serde(default)]
    pub topic: Option<SlackConversationText>,
}

/// What one subscription watches inside a workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SlackSubscriptionTarget {
    /// Every DM in the workspace, group DMs included - the DM class the
    /// design settled on, so a new DM needs no new subscription.
    DirectMessages,
    /// One conversation, with the mode that decides what reaches the session.
    /// `name` is the display name, which may arrive after the record is
    /// written: the sweep backfills it from its directory, and a record
    /// still without one renders the raw id.
    Conversation {
        id: String,
        #[serde(default)]
        name: Option<String>,
        mode: SlackWatchMode,
    },
    /// Every message in this workspace that mentions the user, including
    /// public channels they are not in. Not private channels they are not
    /// in, which they could not read anyway.
    ///
    /// Swept by one search per workspace rather than by conversation, so
    /// the per-conversation matching path never claims it - letting both
    /// claim a mention would deliver it twice.
    Mentions,
}

/// What a conversation subscription lets through.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SlackWatchMode {
    /// Every message.
    All,
    /// Only messages that mention the user.
    MentionsOnly,
}

/// One watched target, owned by one session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlackSubscription {
    pub id: Uuid,
    /// The `[[slack]]` label this watches.
    pub workspace: String,
    /// Owning project. Named `project` and `team_role` to match
    /// `GotifySubscription`; a rename would decode to `None` and silently
    /// reroute every thread's subscription to the orchestrator.
    pub project: String,
    pub team_role: Option<String>,
    pub target: SlackSubscriptionTarget,
    pub created_at: SystemTime,
}

/// A file as `files.info` reports it. `url_private` is a bearer fetch, not
/// a URL, and `name` is whatever the uploader chose to call it - untrusted
/// input as far as this code is concerned.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SlackFile {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub url_private: String,
    /// Where the file was shared. The upload call answers no message `ts`,
    /// so this is the only place a posted file's message is named.
    #[serde(default, deserialize_with = "shares_or_null")]
    pub shares: SlackFileShares,
}

/// Slack sends `shares: null` on a file it has not shared; that is not an
/// object, and it reads as no shares rather than failing the whole file.
fn shares_or_null<'de, D>(deserializer: D) -> Result<SlackFileShares, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<SlackFileShares>::deserialize(deserializer).map(Option::unwrap_or_default)
}

/// A file's shares, keyed by visibility and then by conversation id.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct SlackFileShares {
    #[serde(default)]
    pub public: HashMap<String, Vec<SlackFileShare>>,
    #[serde(default)]
    pub private: HashMap<String, Vec<SlackFileShare>>,
}

/// One message a file was shared as, in one conversation.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SlackFileShare {
    pub ts: String,
}

/// One hit from `search.messages`. `conversation_name` is absent on a DM,
/// which has no name rather than an empty one. `user` is the author's id,
/// which the delivered block carries - `username` is only a handle. A
/// file-share with no text is a real hit, so the files ride along for
/// delivery and `slack__attachment`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SlackSearchMatch {
    pub ts: String,
    #[serde(default)]
    pub text: String,
    pub conversation_id: String,
    #[serde(default)]
    pub conversation_name: Option<String>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub user: Option<String>,
    #[serde(default)]
    pub thread_ts: Option<String>,
    #[serde(default)]
    pub files: Vec<SlackFile>,
}

/// One user as `users.info` and `users.list` report them. Every optional
/// field is optional because Slack omits fields per user type rather than
/// sending nulls.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SlackUser {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub real_name: Option<String>,
    #[serde(default)]
    pub tz: Option<String>,
    /// A deactivated member keeps their row; they cannot be notified.
    #[serde(default)]
    pub deleted: bool,
    #[serde(default)]
    pub profile: Option<SlackUserProfile>,
}

/// The part of a user's profile a name lookup needs. `display_name` is what
/// people call themselves, which is often neither the handle nor the legal
/// name.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct SlackUserProfile {
    #[serde(default)]
    pub display_name: Option<String>,
}

/// One pinned message as `pins.list` reports it. Pins are messages, and
/// Slack omits the message object on any other row, which carries nothing
/// readable.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SlackPin {
    #[serde(default)]
    pub created: u64,
    #[serde(default)]
    pub created_by: Option<String>,
    #[serde(default)]
    pub message: Option<SlackPinMessage>,
}

/// The message body of a pinned row.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SlackPinMessage {
    pub ts: String,
    #[serde(default)]
    pub user: Option<String>,
    #[serde(default)]
    pub text: String,
}

/// One channel bookmark as `bookmarks.list` reports it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SlackBookmark {
    pub id: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub link: Option<String>,
}

/// One session's identity in Slack's records, named after the
/// `SlackSubscription` fields it is taken from. It names three roles: the
/// owner a delivered message anchored a thread to, the participant that
/// posted into it, and the session the outbound ledger records as a post's
/// poster.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlackThreadOwner {
    pub project: String,
    pub team_role: Option<String>,
}

/// What put an owner on a followed thread's row, and which rewrite may take
/// it off.
///
/// **The class is provenance, not a delivery filter.** Every anchor's owner
/// is in the row's [`SlackThreadRecord::owners`], and the thread walk and
/// the reply event deliver every reply to owners plus participants under
/// the every-reply class, whatever the anchor's class. The class records
/// which rewrite may touch the anchor: a watch change rewrites only its own
/// subscription's anchors, by class.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThreadAnchorClass {
    /// The subscription's watch is all-replies.
    AllWatch,
    /// The subscription's watch is mentions-only, and it anchored this
    /// thread directly.
    Mention,
    /// The mention search or the thread probe anchored it.
    Probe,
    /// The own-post event seed anchored it, or the row predates anchors and
    /// this anchor was synthesized from its owners.
    Seed,
}

/// Where an owner's anchor came from: a subscription, or a row written
/// before anchors existed.
///
/// A [`AnchorOrigin::Legacy`] anchor is always [`ThreadAnchorClass::Seed`]:
/// [`ThreadOwnerAnchor::legacy`] cannot name another class, and the
/// deserializer refuses a stored payload that does, so the fabricated pair
/// `{origin: Legacy, class: AllWatch}` neither compiles outside this crate
/// nor decodes. No subscription rewrite or live-id reconciliation matches a
/// legacy anchor - the pre-anchor alive-owner rule governs it instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AnchorOrigin {
    /// Synthesized from a row written before anchors existed.
    Legacy,
    /// The subscription whose follow wrote the anchor.
    Subscription(Uuid),
}

/// One reason an owner sits on a followed thread's row: where the anchor
/// came from and the class it carries.
///
/// **The pair is one invariant, not two fields.** A legacy anchor is always
/// Seed, and the two constructors are the only way another crate can build
/// one; the deserializer refuses the fabricated pairs the old public fields
/// allowed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ThreadOwnerAnchor {
    owner: SlackThreadOwner,
    origin: AnchorOrigin,
    class: ThreadAnchorClass,
}

impl ThreadOwnerAnchor {
    /// The synthesized anchor of a row written before anchors existed.
    /// **Test-only**: a production path that fabricates a legacy anchor
    /// outside this crate would bypass the follow gate, which skips legacy
    /// anchors. `add_anchor` builds its own inline.
    #[cfg(any(test, feature = "test-helpers"))]
    pub fn legacy(owner: SlackThreadOwner) -> Self {
        Self { owner, origin: AnchorOrigin::Legacy, class: ThreadAnchorClass::Seed }
    }

    /// An anchor the named subscription wrote, under the class its rule
    /// gave the thread.
    pub fn subscribed(
        owner: SlackThreadOwner,
        subscription: Uuid,
        class: ThreadAnchorClass,
    ) -> Self {
        Self { owner, origin: AnchorOrigin::Subscription(subscription), class }
    }

    pub fn owner(&self) -> &SlackThreadOwner {
        &self.owner
    }

    pub fn origin(&self) -> AnchorOrigin {
        self.origin
    }

    pub fn class(&self) -> ThreadAnchorClass {
        self.class
    }

    /// The subscription whose rule wrote the anchor; `None` for a legacy
    /// anchor.
    pub fn subscription(&self) -> Option<Uuid> {
        match self.origin {
            AnchorOrigin::Legacy => None,
            AnchorOrigin::Subscription(id) => Some(id),
        }
    }
}

impl<'de> Deserialize<'de> for ThreadOwnerAnchor {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct Raw {
            owner: SlackThreadOwner,
            origin: AnchorOrigin,
            class: ThreadAnchorClass,
        }
        let raw = Raw::deserialize(deserializer)?;
        match raw.origin {
            AnchorOrigin::Legacy if raw.class == ThreadAnchorClass::Seed => Ok(Self {
                owner: raw.owner,
                origin: AnchorOrigin::Legacy,
                class: ThreadAnchorClass::Seed,
            }),
            AnchorOrigin::Legacy => {
                Err(serde::de::Error::custom("a legacy thread anchor is always Seed"))
            }
            AnchorOrigin::Subscription(subscription) => {
                Ok(Self::subscribed(raw.owner, subscription, raw.class))
            }
        }
    }
}

/// What the store keeps about one followed thread: how far its replies have
/// been read, the newest edit already handed over, the sessions whose
/// subscriptions put the thread on their radar, and the sessions that joined
/// it by posting.
///
/// The cursor is usually the string Slack sent, but not always: a thread
/// forge starts tracking seeds it one microsecond below the reply that
/// brought the thread in, since the cursor is exclusive. The per-tick read
/// sends one microsecond below the cursor as the walk's lower bound, so a
/// reply at the cursor is re-read for an edit; the periodic whole read passes
/// none. It is compared as a string throughout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlackThreadRecord {
    pub cursor: String,
    /// Which instantiation of this row it is. A pruned thread re-created
    /// under the same key carries a new value, so a walk that listed the old
    /// row cannot write its reply page cursor onto the new one: the store
    /// compares the generation the walk read against the row's inside the
    /// write's own transaction. Zero is a row written before this field
    /// existed.
    #[serde(default)]
    pub generation: u64,
    /// The newest edit stamp this thread has already handed over. Durable
    /// with the row: held in memory only, a restart re-offers every
    /// correction in the thread on the next whole read. A row written before
    /// this field existed reads as `None` and is approximated by its cursor,
    /// which drops an unjudged edit below that cursor and can re-offer an
    /// already-handed one above it.
    pub edit_watermark: Option<String>,
    /// The reasons this row delivers to an owner. **The delivery set
    /// (`owners`) is derived from these**: a watch that narrows or goes away
    /// rewrites only its own anchors, and the owners are recomputed from
    /// what remains.
    ///
    /// **The boundary against the pre-anchor build is this list being
    /// empty.** A row with no anchors was written before anchoring existed:
    /// its owners are that build's, the alive-owner rule governs them, and
    /// no subscription rewrite matches them; the first anchor such a row
    /// gains turns its owners into subscription-less legacy anchors. A row
    /// with any anchor derives its owners from the anchors alone.
    #[serde(default)]
    pub anchors: Vec<ThreadOwnerAnchor>,
    /// The delivery set, materialized from `anchors` on every anchor write.
    pub owners: Vec<SlackThreadOwner>,
    /// The sessions that posted into this thread, which keeps them in its
    /// delivery set without a subscription. Not `owners`: an owner is the
    /// seat a delivered message anchored the thread to and is pruned with
    /// its subscriptions, while a participant joined by posting and outlives
    /// them. Kept apart from `participating`, which says the *user* is in the
    /// thread and drives whole reads, not delivery.
    #[serde(default)]
    pub participants: Vec<SlackThreadOwner>,
    /// Whether the user is in this thread: set by a join, where forge posted
    /// as the user, or once a walk reads it off the thread's replies. Kept
    /// because a reply cannot un-happen: once true, every walk can read past
    /// the cursor instead of reading the thread whole.
    #[serde(default)]
    pub participating: bool,
    /// The conversation's class as a listing named it: `Some(true)` for a DM,
    /// `Some(false)` for a channel, `None` until a listing classifies the
    /// conversation. Durable so a learned class outlives the listing's TTL:
    /// the directory is a cache and a TTL-sized gap is how a followed DM was
    /// once walked as a channel and its replies skipped.
    #[serde(default)]
    pub dm_class: Option<bool>,
}

impl SlackThreadRecord {
    /// Record an owner's anchor and recompute the delivery set.
    ///
    /// **A row written before anchors existed keeps its owners.** On the
    /// first anchor such a row gains, its pre-anchor owners become
    /// subscription-less [`ThreadAnchorClass::Seed`] anchors first, so the
    /// recompute cannot drop them; the prune's alive-owner rule governs
    /// those from then on.
    pub fn add_anchor(&mut self, anchor: ThreadOwnerAnchor) {
        if self.anchors.is_empty() && !self.owners.is_empty() {
            for owner in &self.owners {
                let legacy = ThreadOwnerAnchor {
                    owner: owner.clone(),
                    origin: AnchorOrigin::Legacy,
                    class: ThreadAnchorClass::Seed,
                };
                if !self.anchors.contains(&legacy) {
                    self.anchors.push(legacy);
                }
            }
        }
        if !self.anchors.contains(&anchor) {
            self.anchors.push(anchor);
        }
        self.refresh_owners();
    }

    /// Rewrite one subscription's anchors: drop every anchor of
    /// `subscription` whose class matches `from` (`None` = every class) and,
    /// when `to` is `Some`, anchor the same owner under that class instead.
    /// The delivery set is recomputed; participants are untouched.
    ///
    /// **A row with no anchors is left alone**: its owners are the
    /// pre-anchor build's, and no subscription can claim or rewrite them.
    pub fn rewrite_anchors(
        &mut self,
        subscription: Uuid,
        from: Option<ThreadAnchorClass>,
        to: Option<ThreadAnchorClass>,
    ) {
        if self.anchors.is_empty() {
            return;
        }
        let mut next: Vec<ThreadOwnerAnchor> = Vec::with_capacity(self.anchors.len());
        for anchor in &self.anchors {
            let matched = anchor.origin == AnchorOrigin::Subscription(subscription)
                && from.is_none_or(|class| anchor.class == class);
            if matched {
                if let Some(class) = to {
                    let replaced =
                        ThreadOwnerAnchor::subscribed(anchor.owner.clone(), subscription, class);
                    if !next.contains(&replaced) {
                        next.push(replaced);
                    }
                }
            } else if !next.contains(anchor) {
                next.push(anchor.clone());
            }
        }
        self.anchors = next;
        self.refresh_owners();
    }

    /// Reconcile a row's anchors against the live subscriptions.
    ///
    /// **A subscription anchor is kept only while its subscription is live,
    /// and only an AllWatch anchor has a class to prove.** A dead id is
    /// dropped - the healing the pre-anchor alive-owner rule gave, so a
    /// follow written from a subscription removed before its pass cannot
    /// deliver for ever. An AllWatch anchor whose live subscription no
    /// longer records thread high-water is dropped too: a sweep or event
    /// holding a pre-narrowing snapshot can write one after the narrowing
    /// rewrite passed, and a live id alone would keep the owner on the row
    /// delivering every reply for ever. Mention, Probe and Seed anchors
    /// stand - they say the subscription anchored the thread directly, which
    /// a mentions-only watch may still do. **A narrowing drops AllWatch
    /// anchors; it never converts them.**
    ///
    /// `live` maps each live subscription id to whether it records thread
    /// high-water, or is `None` when the durable subscription set could not
    /// be loaded. **A failed load reconciles nothing**: the in-memory set is
    /// incomplete, so every anchor is kept - subscription anchors by id and
    /// legacy anchors alike - rather than reading the empty set as "no
    /// subscription owns anything". A [`AnchorOrigin::Legacy`] anchor
    /// otherwise follows the owner alive-owner rule.
    ///
    /// **The two sets live at different scopes on purpose.** `live` is
    /// keyed by subscription id - one watch's identity, which ends with the
    /// watch - while `alive` is keyed by owner, which outlives any single
    /// subscription because one owner may hold several, and a legacy anchor
    /// predates all of them. So a subscription anchor is judged against the
    /// ids, and a legacy anchor against the owners.
    ///
    /// **A row with no anchors at all is untouched** - its owners are the
    /// pre-anchor build's, and the caller's alive-owner rule governs them. A
    /// row left with no owners and no participants is the caller's to
    /// delete.
    pub fn reconcile_anchors(
        &mut self,
        live: Option<&std::collections::HashMap<Uuid, bool>>,
        alive: &std::collections::HashSet<(String, Option<String>)>,
    ) {
        if self.anchors.is_empty() {
            return;
        }
        let Some(live) = live else { return };
        self.anchors.retain(|anchor| match anchor.origin {
            AnchorOrigin::Legacy => {
                alive.contains(&(anchor.owner.project.clone(), anchor.owner.team_role.clone()))
            }
            AnchorOrigin::Subscription(id) => live
                .get(&id)
                .is_some_and(|records| *records || anchor.class != ThreadAnchorClass::AllWatch),
        });
        self.refresh_owners();
    }

    /// Recompute the delivery set from the anchors, in anchor order.
    pub fn refresh_owners(&mut self) {
        self.owners.clear();
        for anchor in &self.anchors {
            if !self.owners.contains(&anchor.owner) {
                self.owners.push(anchor.owner.clone());
            }
        }
    }
}

/// One thread row a subscription's anchor rewrite removed: the facts the
/// subsystem's drop contract needs - to forget the row's clocks, clear a
/// resume mark naming its conversation, and report a participating
/// thread's loss.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadRowDrop {
    pub conversation: String,
    pub parent_ts: String,
    pub generation: u64,
    pub cursor: String,
    pub participating: bool,
}

/// What one subscription's anchor rewrite did: the rows it removed, and the
/// store failure that stopped it if one did.
///
/// **A pass that stopped early still reports its removals.** Each row is
/// deleted from the store as its guarded update lands, so when a later
/// row's update fails those rows are already gone; the outcome carries them
/// beside the error, and the caller's drop contract - clocks, a resume
/// mark, a participating row's loss line - runs for them before the
/// failure is logged.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ThreadAnchorRewrite {
    pub removed: Vec<ThreadRowDrop>,
    pub error: Option<String>,
}

/// One followed thread as the pump sees it, minus the cursor it reads
/// through its own port method.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlackFollowedThread {
    pub parent_ts: String,
    /// The row's generation, so a page cursor written from this listing only
    /// lands on the row it was read from.
    pub generation: u64,
    /// The class a listing has already named for this row's conversation,
    /// `None` until one does.
    pub dm_class: Option<bool>,
    pub owners: Vec<SlackThreadOwner>,
    /// The sessions that posted into the thread; delivery is
    /// owners ∪ participants. Not the `participating` flag below: that one
    /// says the *user* is in the thread and drives how much of it is read,
    /// while a participant is a session's delivery membership.
    pub participants: Vec<SlackThreadOwner>,
    /// Whether the user is already known to be in this thread.
    pub participating: bool,
}

/// The thread a held draft replies into, named for the card: the parent's
/// author and one flattened line of its text, so the reader is not asked to
/// read a ts.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SlackThreadName {
    /// The parent's author: a bot's own name when the parent carries one,
    /// else the resolved display name, else the raw user id when that lookup
    /// fails. Never invented.
    pub author: String,
    /// The parent's text flattened to one line and cut at the last space
    /// before the bound where there is one. Empty when the parent carried no
    /// text.
    pub excerpt: String,
}

/// One person a held draft tags. `name` is the resolved display name; `None`
/// when the lookup failed, and the card draws the id rather than a guess.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SlackPerson {
    pub id: String,
    pub name: Option<String>,
}

/// A composed but unsent Slack message. The workspace holds it until the
/// user approves it in the dock prompt; nothing reaches Slack otherwise.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SlackDraft {
    pub id: Uuid,
    pub workspace: String,
    pub conversation: String,
    /// Display name for the conversation, which the approval prompt shows
    /// in place of the id: the DM partner's id when Slack names none.
    pub conversation_label: String,
    /// `None` posts a root message; `Some(ts)` replies into that thread.
    pub thread_ts: Option<String>,
    pub text: String,
    /// What the draft would do, which the approval prompt's verbs follow:
    /// the MCP tool alone cannot tell an edit from a delete, and the card
    /// must not say "post" for either.
    pub operation: SlackDraftOperation,
    /// The thread named for the card. `None` on a root message, and `None`
    /// when the parent could not be read: nothing is named that was not read.
    #[serde(default)]
    pub thread: Option<SlackThreadName>,
    /// Every person the draft's text tags, in order of first appearance. A
    /// mention the lookup could not name keeps its id, so no tag is dropped.
    #[serde(default)]
    pub tagged: Vec<SlackPerson>,
}

/// What a held draft would do in Slack.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlackDraftOperation {
    Post,
    Edit,
    Delete,
    React,
    Unreact,
    Upload,
}

/// The reader's answer to a held draft, which is what the blocked call
/// receives.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlackDraftAnswer {
    /// Let it go out.
    Approve,
    /// Do not send it.
    Decline,
    /// Do not send it, and hand the note back to the agent to revise.
    SendBack { note: String },
}

/// What ended a held draft, which a view that did not answer it has no
/// other way to learn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlackDraftEnding {
    /// The reader answered it, in whichever view: `approved` says whether
    /// the message went out.
    Answered { approved: bool },
    /// The reader sent it back with words for the agent; nothing went out.
    SentBack,
    /// The asking session went away before anyone answered.
    Abandoned,
}

/// One message as the pump sees it, after matching. Carries what delivery
/// needs and nothing the wire happened to include.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlackMessage {
    pub workspace: String,
    pub conversation: String,
    /// Conversation name for display; the DM partner's id when unnamed.
    /// Not `Option`, so a caller never has to invent a fallback.
    pub conversation_label: String,
    pub ts: String,
    /// `None` on a message with no thread at all. Equal to `ts` on a
    /// thread's parent, and the parent's `ts` on a reply.
    pub thread_ts: Option<String>,
    pub user: Option<String>,
    /// The name to display for the author, resolved by the connector: the
    /// handle the search path sends, a bot's own name, or a `users.info`
    /// lookup. `None` means no name is known, and `user` carries a raw id
    /// that must never be shown as one.
    pub author: Option<String>,
    pub text: String,
    /// Set on a reply, carrying the parent's author. This, not `thread_ts`,
    /// is what marks a reply: a parent carries `thread_ts` too.
    pub parent_user_id: Option<String>,
    /// A parent's newest reply `ts`. Absent on a message with no replies.
    pub latest_reply: Option<String>,
    /// The `ts` of the message's newest edit, absent on one never edited.
    /// An edit keeps the message's own `ts`, so this is what says the text
    /// changed after it was sent - and what keeps a redelivered correction
    /// distinct from a re-run of the delivery it corrects.
    pub edited: Option<String>,
    /// Files shared on the message. A file-share with no text is a real
    /// message, and the ids are what `slack__attachment` fetches with.
    pub files: Vec<SlackFile>,
    /// True on a notice the Events API reported deleted. `text` carries
    /// whatever the delete event still knew of the message, which may be
    /// nothing: polling cannot see a delete at all, so this marker exists
    /// only on the push path.
    pub deleted: bool,
    /// Set on a reaction notice. The event names a reaction on a message,
    /// not a message body: `ts` is the message it landed on and `text` is
    /// empty.
    pub reaction: Option<SlackReaction>,
}

/// One reaction an event reported on a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlackReaction {
    /// Slack's shortcode without colons, e.g. `white_check_mark`.
    pub name: String,
    /// Whether the reaction was added (`true`) or removed (`false`).
    pub added: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_never_reaches_the_config_debug_output() {
        let config = SlackConfig {
            workspace: "acme".to_owned(),
            token: "xoxp-supersecret".to_owned(),
            app_token: Some("xapp-appsupersecret".to_owned()),
            poll_seconds: 30,
            dm_poll_seconds: 150,
            thread_idle_days: 14,
            stale_after_hours: 24,
        };
        let rendered = format!("{config:?}");
        assert!(!rendered.contains("supersecret"), "token leaked: {rendered}");
        assert!(!rendered.contains("appsupersecret"), "app token leaked: {rendered}");
        assert!(rendered.contains("acme"), "the label stays readable: {rendered}");
    }

    /// An entry written before the push transport existed carries no
    /// `app_token` key, and the field is the switch between polling-only
    /// and Socket Mode: dropping it at decode would fail every old entry.
    #[test]
    fn an_entry_without_an_app_token_decodes_as_polling_only() {
        let entry = r#"{"workspace":"acme","token":"xoxp-test"}"#;
        let config: SlackConfig = serde_json::from_str(entry).expect("the old shape decodes");
        assert_eq!(config.app_token, None, "no app token means polling only");
    }

    /// Records written before conversation names were captured carry no
    /// `name` key; dropping them at decode would silently unsubscribe
    /// every session on restart.
    #[test]
    fn a_target_recorded_without_a_name_still_decodes() {
        let old = r#"{"Conversation":{"id":"C0C0T5E6RM1","mode":"All"}}"#;
        let target: SlackSubscriptionTarget =
            serde_json::from_str(old).expect("the old shape decodes");
        assert_eq!(
            target,
            SlackSubscriptionTarget::Conversation {
                id: "C0C0T5E6RM1".to_owned(),
                name: None,
                mode: SlackWatchMode::All,
            },
            "a missing name decodes as None, never as a decode failure",
        );
    }

    /// A send-back carries the reader's words, so the shape has to hold them
    /// whole: a note flattened to a tag would reach the agent as a hint rather
    /// than as what the reader said.
    #[test]
    fn a_draft_answer_carries_the_note_verbatim() {
        let answer = SlackDraftAnswer::SendBack { note: "tone it down".to_owned() };
        let encoded = serde_json::to_value(&answer).expect("an answer serialises");
        assert_eq!(
            encoded,
            serde_json::json!({ "send_back": { "note": "tone it down" } }),
            "the note rides the variant as its own field",
        );
        assert_eq!(
            serde_json::from_value::<SlackDraftAnswer>(encoded).expect("and decodes back"),
            answer,
        );
    }

    /// The card's verbs are chosen from this field, and the client narrows an
    /// unknown value to "post" - so every name is pinned: a renamed variant
    /// would draw post copy for a delete with nothing else red.
    #[test]
    fn a_draft_operation_crosses_as_the_name_the_card_reads() {
        for (operation, name) in [
            (SlackDraftOperation::Post, "post"),
            (SlackDraftOperation::Edit, "edit"),
            (SlackDraftOperation::Delete, "delete"),
            (SlackDraftOperation::React, "react"),
            (SlackDraftOperation::Unreact, "unreact"),
            (SlackDraftOperation::Upload, "upload"),
        ] {
            assert_eq!(
                serde_json::to_value(operation).expect("an operation serialises"),
                serde_json::json!(name),
                "this is the name the card reads the operation from",
            );
        }
    }

    /// The card names the thread it replies into and the people it tags
    /// instead of drawing a ts and raw ids. A draft recorded before those
    /// fields existed still decodes - the frame is additive, and a client
    /// older than it draws the line it always drew.
    #[test]
    fn a_draft_carries_its_thread_and_tags_and_an_older_draft_still_decodes() {
        let draft = SlackDraft {
            id: Uuid::nil(),
            workspace: "acme".to_owned(),
            conversation: "C1".to_owned(),
            conversation_label: "staging".to_owned(),
            thread_ts: Some("1758901234.482910".to_owned()),
            text: "confirmed <@U2>".to_owned(),
            operation: SlackDraftOperation::Post,
            thread: Some(SlackThreadName {
                author: "alice".to_owned(),
                excerpt: "the staging deploy is green...".to_owned(),
            }),
            tagged: vec![
                SlackPerson { id: "U2".to_owned(), name: Some("bob".to_owned()) },
                SlackPerson { id: "U3".to_owned(), name: None },
            ],
        };
        let encoded = serde_json::to_value(&draft).expect("a draft serialises");
        assert_eq!(
            encoded["thread"],
            serde_json::json!({
                "author": "alice",
                "excerpt": "the staging deploy is green...",
            }),
            "the thread crosses as its author and one line of the parent",
        );
        assert_eq!(
            encoded["tagged"],
            serde_json::json!([
                {"id": "U2", "name": "bob"},
                {"id": "U3", "name": null},
            ]),
            "an unresolved mention crosses with no name rather than being dropped",
        );
        assert_eq!(serde_json::from_value::<SlackDraft>(encoded).expect("and decodes back"), draft,);

        let older = serde_json::json!({
            "id": Uuid::nil(),
            "workspace": "acme",
            "conversation": "C1",
            "conversation_label": "staging",
            "thread_ts": null,
            "text": "hello",
            "operation": "post",
        });
        let decoded: SlackDraft =
            serde_json::from_value(older).expect("a draft recorded before the fields decodes");
        assert_eq!(
            (decoded.thread, decoded.tagged),
            (None, Vec::new()),
            "the absent fields read as no thread and no tags",
        );
    }

    /// A view that did not answer still hears how the draft ended, and a
    /// send-back is not a plain decline: the reader wrote something.
    #[test]
    fn a_sent_back_ending_crosses_as_its_own_name() {
        assert_eq!(
            serde_json::to_value(SlackDraftEnding::SentBack).expect("an ending serialises"),
            serde_json::json!("sent_back"),
        );
    }

    fn owner(project: &str, role: Option<&str>) -> SlackThreadOwner {
        SlackThreadOwner { project: project.to_owned(), team_role: role.map(str::to_owned) }
    }

    fn anchor(
        owner: SlackThreadOwner,
        subscription: Uuid,
        class: ThreadAnchorClass,
    ) -> ThreadOwnerAnchor {
        ThreadOwnerAnchor::subscribed(owner, subscription, class)
    }

    fn record(anchors: Vec<ThreadOwnerAnchor>, owners: Vec<SlackThreadOwner>) -> SlackThreadRecord {
        SlackThreadRecord {
            cursor: "100.0".to_owned(),
            generation: 0,
            edit_watermark: None,
            anchors,
            owners,
            participants: Vec::new(),
            participating: false,
            dm_class: None,
        }
    }

    /// **A legacy anchor is Seed by construction and at decode.** The
    /// fabricated pair `{origin: Legacy, class: AllWatch}` compiled and
    /// decoded through the old public fields; the constructor takes no class
    /// and the deserializer refuses the pair, so nothing can turn a
    /// pre-anchor owner into an all-replies anchor.
    #[test]
    fn a_legacy_anchor_is_seed_by_construction_and_at_decode() {
        let a = owner("forge", Some("a"));
        let legacy = ThreadOwnerAnchor::legacy(a.clone());
        assert_eq!(legacy.class(), ThreadAnchorClass::Seed, "the constructor takes no class");
        assert_eq!(legacy.origin(), AnchorOrigin::Legacy);
        let fabricated = serde_json::json!({
            "owner": {"project": "forge", "team_role": "a"},
            "origin": "Legacy",
            "class": "AllWatch",
        });
        assert!(
            serde_json::from_value::<ThreadOwnerAnchor>(fabricated).is_err(),
            "a stored legacy anchor naming AllWatch is refused",
        );
        let round_tripped: ThreadOwnerAnchor =
            serde_json::from_str(&serde_json::to_string(&legacy).expect("serialize"))
                .expect("the real legacy anchor decodes");
        assert_eq!(round_tripped, legacy, "and it round-trips unchanged");

        let subscription = Uuid::new_v4();
        let live = ThreadOwnerAnchor::subscribed(a, subscription, ThreadAnchorClass::Probe);
        assert_eq!(live.subscription(), Some(subscription));
        let round_tripped: ThreadOwnerAnchor =
            serde_json::from_str(&serde_json::to_string(&live).expect("serialize"))
                .expect("a subscription anchor decodes");
        assert_eq!(round_tripped, live, "the subscription anchor round-trips too");
    }

    /// The delivery set is the anchors' owners, recomputed on every write;
    /// an exact duplicate anchor is one anchor.
    #[test]
    fn anchors_derive_the_delivery_set() {
        let watch = Uuid::new_v4();
        let probe = Uuid::new_v4();
        let a = owner("forge", Some("a"));
        let b = owner("forge", Some("b"));
        let mut row = record(Vec::new(), Vec::new());
        row.add_anchor(anchor(a.clone(), watch, ThreadAnchorClass::AllWatch));
        row.add_anchor(anchor(b.clone(), probe, ThreadAnchorClass::Probe));
        assert_eq!(row.owners, vec![a.clone(), b.clone()], "both anchors' owners");
        row.add_anchor(anchor(a.clone(), watch, ThreadAnchorClass::AllWatch));
        assert_eq!(row.anchors.len(), 2, "the same anchor is not written twice");
        assert_eq!(row.owners, vec![a, b], "and the set is unchanged");
    }

    /// **The rewrite converts one subscription's class when asked.** With
    /// `to = Some(Mention)` that subscription's all-watch anchors become
    /// mention anchors (one per owner), and other subscriptions' anchors
    /// and the owners stay. Production's narrowing passes `to = None` and
    /// drops them; the widening drives this conversion the other way
    /// (Mention to AllWatch).
    #[test]
    fn the_rewrite_converts_only_one_subscriptions_class() {
        let narrowing = Uuid::new_v4();
        let other = Uuid::new_v4();
        let a = owner("forge", Some("a"));
        let b = owner("forge", None);
        let mut row = record(
            vec![
                anchor(a.clone(), narrowing, ThreadAnchorClass::AllWatch),
                anchor(b.clone(), narrowing, ThreadAnchorClass::AllWatch),
                anchor(a.clone(), other, ThreadAnchorClass::AllWatch),
            ],
            vec![a.clone(), b.clone()],
        );
        row.rewrite_anchors(
            narrowing,
            Some(ThreadAnchorClass::AllWatch),
            Some(ThreadAnchorClass::Mention),
        );
        assert_eq!(
            row.anchors,
            vec![
                anchor(a.clone(), narrowing, ThreadAnchorClass::Mention),
                anchor(b.clone(), narrowing, ThreadAnchorClass::Mention),
                anchor(a.clone(), other, ThreadAnchorClass::AllWatch),
            ],
            "the narrowed subscription keeps both owners, under the mention class",
        );
        assert_eq!(row.owners, vec![a, b], "and the delivery set is unchanged");
    }

    /// **A removal drops only that subscription's anchors, every class.**
    /// An owner another subscription still anchors stays; an owner it alone
    /// anchored drops out of the delivery set; participants are untouched.
    #[test]
    fn a_removal_drops_only_that_subscriptions_anchors() {
        let removed = Uuid::new_v4();
        let kept = Uuid::new_v4();
        let a = owner("forge", Some("a"));
        let b = owner("forge", None);
        let mut row = record(
            vec![
                anchor(a.clone(), removed, ThreadAnchorClass::Mention),
                anchor(a.clone(), kept, ThreadAnchorClass::AllWatch),
                anchor(b.clone(), removed, ThreadAnchorClass::Probe),
            ],
            vec![a.clone(), b],
        );
        row.participants.push(owner("forge", Some("joined")));
        row.rewrite_anchors(removed, None, None);
        assert_eq!(
            row.anchors,
            vec![anchor(a.clone(), kept, ThreadAnchorClass::AllWatch)],
            "only the kept subscription's anchor remains",
        );
        assert_eq!(row.owners, vec![a], "the owner it alone anchored left the set");
        assert_eq!(row.participants.len(), 1, "participants are not anchors and survive");
    }

    /// **A row written before anchors keeps its owners until a resolver
    /// decides.** A rewrite on such a row changes nothing; the first anchor
    /// it gains turns its owners into subscription-less seed anchors so the
    /// recompute cannot drop them.
    #[test]
    fn a_legacy_row_keeps_its_owners() {
        let sub = Uuid::new_v4();
        let legacy = owner("forge", Some("old"));
        let fresh = owner("forge", None);
        let mut row = record(Vec::new(), vec![legacy.clone()]);
        row.rewrite_anchors(sub, None, None);
        assert_eq!(row.owners, vec![legacy.clone()], "no anchors, nothing rewritten");
        row.add_anchor(anchor(fresh.clone(), sub, ThreadAnchorClass::AllWatch));
        assert_eq!(row.owners, vec![legacy.clone(), fresh], "the legacy owner is kept");
        assert!(
            row.anchors.iter().any(|held| held.origin == AnchorOrigin::Legacy
                && held.class() == ThreadAnchorClass::Seed
                && held.owner == legacy),
            "and represented by a subscription-less seed anchor: {:?}",
            row.anchors,
        );
    }

    /// **A subscription-less anchor follows the alive-owner rule.** Once a
    /// live subscription is gone, its owner's legacy anchor is dropped; a
    /// row with no anchors at all is not this call's to rewrite.
    #[test]
    fn subscriptionless_anchors_follow_the_alive_owner_rule() {
        let sub = Uuid::new_v4();
        let legacy = owner("forge", Some("old"));
        let live = owner("forge", Some("live"));
        let mut row = record(
            vec![
                ThreadOwnerAnchor::legacy(legacy.clone()),
                anchor(live.clone(), sub, ThreadAnchorClass::AllWatch),
            ],
            vec![legacy.clone(), live.clone()],
        );
        let alive: std::collections::HashSet<(String, Option<String>)> =
            [(live.project.clone(), live.team_role.clone())].into_iter().collect();
        let live_ids: std::collections::HashMap<Uuid, bool> = [(sub, true)].into_iter().collect();
        row.reconcile_anchors(Some(&live_ids), &alive);
        assert_eq!(row.owners, vec![live.clone()], "the dead owner's legacy anchor is gone");
        let mut untouched = record(Vec::new(), vec![legacy]);
        untouched.reconcile_anchors(Some(&live_ids), &alive);
        assert_eq!(untouched.owners.len(), 1, "a no-anchor row is left to the caller's rule");
    }

    /// **A subscription anchor whose id is not live is dropped.** The
    /// pre-anchor prune healed an owner whose subscription was gone; an
    /// anchored row gets the same healing by id, and an anchor whose
    /// subscription is live stays.
    #[test]
    fn a_dead_subscription_anchor_is_dropped() {
        let dead = Uuid::new_v4();
        let live = Uuid::new_v4();
        let a = owner("forge", Some("a"));
        let b = owner("forge", Some("b"));
        let mut row = record(
            vec![
                anchor(a.clone(), dead, ThreadAnchorClass::AllWatch),
                anchor(b.clone(), live, ThreadAnchorClass::Mention),
            ],
            vec![a, b.clone()],
        );
        let alive: std::collections::HashSet<(String, Option<String>)> =
            [(b.project.clone(), b.team_role.clone())].into_iter().collect();
        let live_ids: std::collections::HashMap<Uuid, bool> = [(live, true)].into_iter().collect();
        row.reconcile_anchors(Some(&live_ids), &alive);
        assert_eq!(
            row.anchors,
            vec![anchor(b.clone(), live, ThreadAnchorClass::Mention)],
            "only the live subscription's anchor survives",
        );
        assert_eq!(row.owners, vec![b], "and the delivery set follows it");
    }

    /// **A failed subscription load reconciles nothing.** An empty or
    /// partial live set would drop every subscription anchor and every
    /// legacy anchor, so the prune keeps them all when the set could not be
    /// read - the upgrade path's rows are all legacy, and the empty set is
    /// the failed read's shape, not the truth.
    #[test]
    fn a_failed_subscription_load_keeps_subscription_anchors() {
        let a = owner("forge", Some("a"));
        let old = owner("forge", Some("old"));
        let mut row = record(
            vec![
                anchor(a.clone(), Uuid::new_v4(), ThreadAnchorClass::AllWatch),
                ThreadOwnerAnchor::legacy(old.clone()),
            ],
            vec![a.clone(), old.clone()],
        );
        let alive = std::collections::HashSet::new();
        row.reconcile_anchors(None, &alive);
        assert_eq!(
            row.owners,
            vec![a, old],
            "every anchor and its owner survive a failed load, legacy included",
        );
        assert_eq!(row.anchors.len(), 2);
    }

    /// **A live id alone does not keep an AllWatch anchor.** A sweep or
    /// event holding a pre-narrowing snapshot can write one after the
    /// narrowing rewrite passed; the subscription is still live, but its
    /// watch no longer records thread high-water, so the class is stale and
    /// the anchor is dropped. Mention, Probe and Seed anchors stand: a
    /// mentions-only subscription may still anchor a thread directly.
    #[test]
    fn a_stale_all_watch_anchor_on_a_narrowed_subscription_is_dropped() {
        let narrowed = Uuid::new_v4();
        let a = owner("forge", Some("a"));
        let mut row = record(
            vec![
                anchor(a.clone(), narrowed, ThreadAnchorClass::AllWatch),
                anchor(a.clone(), narrowed, ThreadAnchorClass::Probe),
            ],
            vec![a.clone()],
        );
        let alive = std::collections::HashSet::new();

        let narrow: std::collections::HashMap<Uuid, bool> =
            [(narrowed, false)].into_iter().collect();
        row.reconcile_anchors(Some(&narrow), &alive);
        assert_eq!(
            row.anchors,
            vec![anchor(a.clone(), narrowed, ThreadAnchorClass::Probe)],
            "the stale all-watch anchor is gone and the probe anchor stands",
        );
        assert_eq!(row.owners, vec![a.clone()], "its owner stays on the probe anchor");

        let recording: std::collections::HashMap<Uuid, bool> =
            [(narrowed, true)].into_iter().collect();
        let mut kept =
            record(vec![anchor(a.clone(), narrowed, ThreadAnchorClass::AllWatch)], vec![a.clone()]);
        kept.reconcile_anchors(Some(&recording), &alive);
        assert_eq!(kept.anchors.len(), 1, "an all-replies watch's AllWatch anchor is live");
        assert_eq!(kept.owners, vec![a], "and its owner stays");
    }

    /// A row recorded before anchors existed decodes with none; its owners
    /// are the pre-anchor build's and are not dropped at decode.
    #[test]
    fn a_record_without_anchors_decodes_as_legacy() {
        let json = serde_json::json!({
            "cursor": "100.0",
            "edit_watermark": null,
            "owners": [{"project": "forge", "team_role": "tester"}],
            "participants": [],
            "participating": false,
        });
        let row: SlackThreadRecord =
            serde_json::from_value(json).expect("the pre-anchor shape decodes");
        assert!(row.anchors.is_empty(), "no anchors on a pre-anchor row");
        assert_eq!(row.owners.len(), 1, "and its owners survive the decode");
    }
}
