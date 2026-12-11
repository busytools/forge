//! The Playwright driver's tab list, as the service reads it.
//!
//! **The CDP target id is the one name a page has that the browser and the
//! driver agree on.** Upstream's list is positional and renumbers on every
//! close, so the service keys its own small tab numbers by the page target
//! and drives and selects by it.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant};

use forge_primitives::SessionSlot;
use forge_primitives::browser::{BrowserTabDialog, BrowserTabRow, BrowserTabState};
use serde::Deserialize;

/// One tab as the driver lists it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct DriverTab {
    #[serde(rename = "i")]
    pub index: usize,
    /// The page's CDP target id.
    pub target: String,
    pub title: String,
    pub url: String,
    pub current: bool,
}

const EXPORT: &str = "FORGE-TABS ";

/// The export line's rows, or why the listing cannot be trusted.
pub fn parse_export(text: &str) -> Result<Vec<DriverTab>, String> {
    let line = text.lines().find(|line| line.starts_with(EXPORT)).ok_or_else(|| {
        "the driver's tab list carried no FORGE-TABS export, so no tab can be named".to_owned()
    })?;
    serde_json::from_str(&line[EXPORT.len()..])
        .map_err(|why| format!("the driver's tab export did not parse: {why}"))
}

/// The pages the driver lists that no tab claims. **A page the driver made
/// for itself is not a host tab**, and it is closed by its target so the
/// listing cannot grow pages nothing paints.
pub fn orphan_targets(tabs: &TabRegistry, listing: &[DriverTab]) -> Vec<String> {
    let known: HashSet<String> = tabs
        .numbers()
        .into_iter()
        .filter_map(|number| tabs.target(number).map(str::to_owned))
        .collect();
    listing
        .iter()
        .filter(|row| !row.target.is_empty() && !known.contains(&row.target))
        .map(|row| row.target.clone())
        .collect()
}

/// The profile's tabs, keyed by the host's own tab number. **The registry
/// never mints one**: the host's numbers are what frames, mouse input and
/// `TabClosed` already carry, and a second counter would drift from them.
#[derive(Default)]
pub struct TabRegistry {
    tabs: BTreeMap<u16, Tab>,
    current: HashMap<SessionSlot, u16>,
    /// Every number this registry has ever taken. **A retired number is
    /// never handed out again**, so a hand-off written against it can never
    /// come to mean another tab.
    retired: HashSet<u16>,
    /// Tabs whose page a listing could not name. **Their pages are not
    /// orphans**: the prune closes nothing while one is unresolved, or a live
    /// document would be closed because its row could not be paired.
    unresolved: HashSet<u16>,
    /// Numbers the host has reported ended, including ones no row ever
    /// took. **A birth for one of these is not waiting for a page**: a popup
    /// the host gave up closed before its page existed, and a birth kept for
    /// it would be re-deferred for ever - a driver recovery on every pass.
    closed: HashSet<u16>,
}

pub(crate) struct Tab {
    pub(crate) owner: SessionSlot,
    /// When the tab was taken for its owner, as a refusal by name reports it.
    since: Instant,
    /// **A tab the PERSON owns**: a popup or any new top-level target the
    /// host opened. No slot's driver drives it - a scoped driver detaches the
    /// target at once, before a page object exists - and the tab tools cannot
    /// name it; the person views and drives it through the viewer path.
    pub(crate) person: bool,
    /// The tab whose page opened this one; `None` for a tab a session owns
    /// outright. **A window closing hands nothing back**: the session never
    /// left its own tab, and the surface's follow is the client's.
    opener: Option<u16>,
    /// The page's CDP target id: the name the browser and the driver share.
    pub(crate) target: String,
    title: String,
    url: String,
    busy: bool,
}

impl TabRegistry {
    /// Take the host's tab `number` for `owner`, and make it the seat's
    /// current tab. A number the registry has seen before is a refusal: the
    /// host never reuses one, so a duplicate is a bug in the pairing, not a
    /// tab to overwrite.
    pub fn adopt(
        &mut self,
        number: u16,
        owner: SessionSlot,
        target: &str,
        title: &str,
        url: &str,
    ) -> Result<u16, String> {
        self.insert(number, owner.clone(), target, title, url)?;
        self.current.insert(owner, number);
        Ok(number)
    }

    /// The row itself, without touching any seat's current tab.
    fn insert(
        &mut self,
        number: u16,
        owner: SessionSlot,
        target: &str,
        title: &str,
        url: &str,
    ) -> Result<u16, String> {
        if self.tabs.contains_key(&number) {
            return Err(format!("tab {number} is already open"));
        }
        if self.retired.contains(&number) {
            return Err(format!("tab {number} was already used by this host"));
        }
        // **One page is one row.** A second row over the same page target
        // would let two seats drive one page through two drivers; a binding
        // race fails here loudly instead of sharing it.
        if !target.is_empty()
            && let Some((number, _)) = self.tabs.iter().find(|(_, tab)| tab.target == target)
        {
            return Err(format!("the page '{target}' is already tab {number}"));
        }
        self.retired.insert(number);
        self.tabs.insert(
            number,
            Tab {
                owner,
                since: Instant::now(),
                person: false,
                opener: None,
                target: target.to_owned(),
                title: title.to_owned(),
                url: url.to_owned(),
                busy: false,
            },
        );
        Ok(number)
    }

    /// A popup or new top-level target the host opened: **a person's window**
    /// (a row the person owns).
    /// Its owner is the seat whose page opened it (the strip lists it under
    /// that seat, and the seat's end closes it), but no driver drives it -
    /// the seat's scoped driver detaches the target at once - and the tab
    /// tools cannot name it.
    pub fn create_under(
        &mut self,
        opener: u16,
        number: u16,
        target: &str,
        title: &str,
        url: &str,
    ) -> Result<u16, String> {
        let owner = self
            .owner(opener)
            .cloned()
            .ok_or_else(|| format!("the popup's opener {opener} is not open"))?;
        let adopted = self.insert(number, owner, target, title, url)?;
        if let Some(tab) = self.tabs.get_mut(&adopted) {
            tab.opener = Some(opener);
            tab.person = true;
        }
        Ok(adopted)
    }

    /// Remove one tab and answer the session that owned it. **The unresolved
    /// flag goes even for a row already gone**: a close landing between a
    /// listing and its mark must not leave the flag on a retired number.
    ///
    /// **Closing changes no session's place**: an agent tab is the only kind
    /// a session can be on, and a person window was never one. A window
    /// opened by a window keeps its chain: the rows that named this tab as
    /// their opener take this tab's own opener, so a middle window closing
    /// leaves its children pointing at the page still there rather than at a
    /// number nobody holds.
    pub fn close(&mut self, tab: u16) -> Option<SessionSlot> {
        self.unresolved.remove(&tab);
        // **The number is ended whether or not a row took it**, so a birth
        // still waiting for this tab's page is dropped rather than deferred.
        self.closed.insert(tab);
        let removed = self.tabs.remove(&tab)?;
        for other in self.tabs.values_mut() {
            if other.opener == Some(tab) {
                other.opener = removed.opener;
            }
        }
        self.current.retain(|_, number| *number != tab);
        Some(removed.owner)
    }

    /// Remember that a listing could not name this tab's page, so no page is
    /// pruned as an orphan while the row is unresolved. **Only an open row is
    /// marked**: a number with no row has no page to protect.
    pub fn mark_unresolved(&mut self, tab: u16) {
        if self.tabs.contains_key(&tab) {
            self.unresolved.insert(tab);
        }
    }

    /// The tabs whose page a listing could not name.
    pub fn unresolved_tabs(&self) -> Vec<u16> {
        self.unresolved.iter().copied().collect()
    }

    /// Whether the host has reported this number ended. **A birth for one is
    /// answered rather than kept**: nothing will ever list its page.
    pub fn was_closed(&self, tab: u16) -> bool {
        self.closed.contains(&tab)
    }

    pub fn current(&self, session: &SessionSlot) -> Option<u16> {
        self.current.get(session).copied().filter(|tab| self.tabs.contains_key(tab))
    }

    /// Forget a session's current tab without closing it: a replacement
    /// keeps the slot but inherits none of the occupant's place.
    pub fn forget_current(&mut self, session: &SessionSlot) {
        self.current.remove(session);
    }

    pub fn select(&mut self, session: &SessionSlot, tab: u16) -> Result<(), String> {
        self.owned(session, tab)?;
        self.current.insert(session.clone(), tab);
        Ok(())
    }

    pub fn target(&self, tab: u16) -> Option<&str> {
        self.tabs.get(&tab).map(|tab| tab.target.as_str())
    }

    /// The tab a page target names, or `None` when that page is gone.
    ///
    /// **The identity an open resolves**: a tab number survives a host
    /// replacement in name only, and the successor's first tab takes number 1
    /// again.
    pub fn number_of(&self, target: &str) -> Option<u16> {
        // **An empty target is not a page**, and a tab whose page a listing
        // could not name holds one; resolving it would open the wrong tab
        // for a caller that named nothing.
        if target.is_empty() {
            return None;
        }
        self.tabs.iter().find(|(_, tab)| tab.target == target).map(|(number, _)| *number)
    }

    /// The tabs as one line, for a refusal that names what is open now.
    pub fn listing(&self) -> String {
        if self.tabs.is_empty() {
            return "no tabs are open".to_owned();
        }
        self.tabs
            .iter()
            .map(|(number, tab)| format!("{number}: {}", tab.url))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// A tab's title and url, for the listing the tools answer with.
    pub fn title_url(&self, tab: u16) -> Option<(&str, &str)> {
        self.tabs.get(&tab).map(|tab| (tab.title.as_str(), tab.url.as_str()))
    }

    /// The tab whose page is `target`, if this session owns it. **The page id
    /// is the tab's address**: the host's number restarts with every host, so
    /// an id no row carries is refused rather than resolved to whatever holds
    /// that number today.
    pub fn owned_target(&self, session: &SessionSlot, target: &str) -> Result<u16, String> {
        if target.is_empty() {
            return Err("a tab is addressed by its page id, and this one is empty".to_owned());
        }
        let (number, tab) = self
            .tabs
            .iter()
            .find(|(_, tab)| tab.target == target)
            .map(|(number, tab)| (*number, tab))
            .ok_or_else(|| format!("no tab has the page id '{target}'"))?;
        // **A person's window is never a session's to drive**, even on the
        // seat whose page opened it: the popup was surfaced to the person and
        // a scoped driver detaches the target at once, never driving it.
        if tab.person {
            return Err(format!(
                "the window with page id '{target}' belongs to the person; this session's calls \
                 drive only its own tab"
            ));
        }
        if &tab.owner != session {
            return Err(format!(
                "the tab with page id '{target}' belongs to {}",
                tab.owner.display()
            ));
        }
        Ok(number)
    }

    /// Whether this tab is the person's window (a popup or new target).
    pub fn is_person(&self, tab: u16) -> bool {
        self.tabs.get(&tab).is_some_and(|tab| tab.person)
    }

    /// Whether the registry holds a row for this number. **A number with no
    /// row is gone, not merely unnamed**: the host never hands it out again,
    /// so a watch on it has nothing left to describe.
    pub fn contains(&self, tab: u16) -> bool {
        self.tabs.contains_key(&tab)
    }

    pub fn owner(&self, tab: u16) -> Option<&SessionSlot> {
        self.tabs.get(&tab).map(|tab| &tab.owner)
    }

    /// The sessions other than `except` holding a tab, each with how long it
    /// has held its oldest one: what a host end must not take with it.
    pub fn other_owners(&self, except: &SessionSlot) -> Vec<(SessionSlot, Duration)> {
        self.other_owners_at(except, Instant::now())
    }

    /// [`Self::other_owners`] against a clock the caller owns, so a test
    /// needs no instant older than the machine's boot.
    pub fn other_owners_at(
        &self,
        except: &SessionSlot,
        now: Instant,
    ) -> Vec<(SessionSlot, Duration)> {
        let mut held: Vec<(SessionSlot, Instant)> = Vec::new();
        for tab in self.tabs.values() {
            if &tab.owner == except {
                continue;
            }
            match held.iter_mut().find(|(owner, _)| owner == &tab.owner) {
                Some((_, since)) => *since = (*since).min(tab.since),
                None => held.push((tab.owner.clone(), tab.since)),
            }
        }
        held.into_iter()
            .map(|(owner, since)| (owner, now.saturating_duration_since(since)))
            .collect()
    }

    pub fn mark_busy(&mut self, tab: u16, busy: bool) {
        if let Some(entry) = self.tabs.get_mut(&tab) {
            entry.busy = busy;
        }
    }

    /// Replace a row's title and url, answering whether either changed.
    pub fn update(&mut self, tab: u16, title: &str, url: &str) -> bool {
        let Some(entry) = self.tabs.get_mut(&tab) else { return false };
        let changed = entry.title != title || entry.url != url;
        title.clone_into(&mut entry.title);
        url.clone_into(&mut entry.url);
        changed
    }

    pub(crate) fn owned(&self, session: &SessionSlot, tab: u16) -> Result<&Tab, String> {
        let entry =
            self.tabs.get(&tab).ok_or_else(|| format!("the tab or window {tab} is not open"))?;
        // **A person's window is never a session's to drive**, even on the
        // seat whose page opened it: **the refusal lives here**, so every
        // predicate and mutator that goes through ownership carries it.
        if entry.person {
            return Err(format!(
                "the window with page id '{}' belongs to the person; this session's calls drive \
                 only its own tab",
                entry.target
            ));
        }
        if &entry.owner != session {
            return Err(format!("tab {tab} belongs to {}", entry.owner.display()));
        }
        Ok(entry)
    }

    /// The rows the strip draws. **A held tab outranks a busy one**: the
    /// person is being asked about it, which is the fact worth seeing. **A
    /// tab a person is driving is in use**, like one a call is driving: the
    /// spec's in-use is either.
    pub fn rows(
        &self,
        held: &HashSet<u16>,
        controlled: &HashSet<u16>,
        dialogs: &HashMap<u16, BrowserTabDialog>,
    ) -> Vec<BrowserTabRow> {
        self.tabs
            .iter()
            .map(|(number, tab)| BrowserTabRow {
                number: *number,
                title: tab.title.clone(),
                url: tab.url.clone(),
                owner: tab.owner.clone(),
                person: tab.person,
                opener: tab.opener,
                state: if held.contains(number) {
                    BrowserTabState::Held
                } else if tab.busy || controlled.contains(number) {
                    BrowserTabState::InUse
                } else {
                    BrowserTabState::Idle
                },
                dialog: dialogs.get(number).cloned(),
            })
            .collect()
    }

    pub fn is_empty(&self) -> bool {
        self.tabs.is_empty()
    }

    pub fn numbers(&self) -> Vec<u16> {
        self.tabs.keys().copied().collect()
    }

    /// A number the host never used, for the test fake's own numbering. **A
    /// real host never reuses a number**, so the fake does not either. The
    /// scan is bounded and answers nothing at the ceiling rather than
    /// spinning there.
    #[cfg(test)]
    pub fn fresh_number(&self) -> Option<u16> {
        let after = self
            .tabs
            .keys()
            .chain(self.retired.iter())
            .max()
            .copied()
            .unwrap_or(0)
            .saturating_add(1);
        (after..=u16::MAX)
            .chain(0..after)
            .find(|number| !self.retired.contains(number) && !self.tabs.contains_key(number))
    }

    /// The age of the youngest person window, or `None` when none is open.
    /// **The window is kept, not explained**: no driver drives it, and
    /// ending the host while a person is mid sign-in would close their
    /// window. Past the keep, a page still standing is the wedge rather than
    /// a sign-in in progress. **`person`, not `opener`**: an opener that
    /// closes first hands its children `None`, and the window is still the
    /// person's.
    pub fn popup_age(&self, now: Instant) -> Option<Duration> {
        self.tabs
            .values()
            .filter(|tab| tab.person)
            .map(|tab| now.saturating_duration_since(tab.since))
            .min()
    }
}

#[cfg(test)]
mod tests {
    use super::{DriverTab, TabRegistry, orphan_targets, parse_export};
    use forge_primitives::SessionSlot;
    use forge_primitives::browser::{BrowserTabDialog, BrowserTabState};
    use std::collections::{HashMap, HashSet};
    use std::time::{Duration, Instant};

    #[test]
    fn the_hosts_number_is_the_tabs_name() {
        let seat = SessionSlot::orchestrator("O", "p");
        let mut registry = TabRegistry::default();
        let one = registry.adopt(1, seat.clone(), "t1", "one", "http://a/").expect("the first tab");
        let two =
            registry.adopt(2, seat.clone(), "t2", "two", "http://b/").expect("the second tab");
        assert_eq!((one, two), (1, 2));
        assert!(
            registry.adopt(2, seat.clone(), "t3", "three", "http://c/").is_err(),
            "a number is never reused",
        );
        registry.close(one);
        assert_eq!(registry.owner(two), Some(&seat), "a page keeps its number");
        assert!(
            registry.adopt(1, seat, "t4", "four", "http://d/").is_err(),
            "a closed number stays retired",
        );
    }

    /// **A page target names its row**, and an empty target names none: a
    /// driver notice or a close resolves the tab it belongs to this way.
    #[test]
    fn a_page_target_names_its_row() {
        let mut registry = TabRegistry::default();
        registry.adopt(1, SessionSlot::orchestrator("O", "p"), "T1", "", "").expect("a row");
        assert_eq!(registry.number_of("T1"), Some(1));
        assert_eq!(registry.number_of("other"), None);
        assert_eq!(registry.number_of(""), None, "an empty target is not a page");
    }

    /// **One page is one row.** A second row over a page another row already
    /// carries is refused, so a binding race fails loudly rather than
    /// letting two seats drive one page; an unnamed row may repeat.
    #[test]
    fn one_page_is_one_row() {
        let mut registry = TabRegistry::default();
        registry
            .adopt(1, SessionSlot::orchestrator("O", "p"), "T1", "", "")
            .expect("the first row");
        let refused = registry
            .adopt(2, SessionSlot::thread("O", "p", "w"), "T1", "", "")
            .expect_err("the page is already the first row");
        assert!(refused.contains("already tab 1"), "{refused}");

        registry.adopt(3, SessionSlot::thread("O", "p", "w"), "", "", "").expect("an unnamed row");
        registry
            .adopt(4, SessionSlot::thread("O", "p", "v"), "", "", "")
            .expect("another unnamed row");
    }

    #[test]
    fn only_an_owner_selects_or_closes_its_tab() {
        let orchestrator = SessionSlot::orchestrator("O", "p");
        let thread = SessionSlot::thread("O", "p", "w");
        let mut registry = TabRegistry::default();
        let mine = registry.adopt(1, orchestrator.clone(), "t1", "one", "u").expect("the tab");
        assert_eq!(registry.current(&orchestrator), Some(mine), "a new tab is its owner's current");
        assert!(registry.select(&thread, mine).is_err(), "a foreign tab is refused");
        assert!(registry.owned(&thread, mine).is_err(), "and not closed");
        registry.select(&orchestrator, mine).expect("its owner selects it");
        assert_eq!(registry.current(&orchestrator), Some(mine));
        registry.close(mine);
        assert_eq!(
            registry.current(&orchestrator),
            None,
            "closing the current tab clears the pointer"
        );
    }

    /// **The holder's clock starts at its oldest tab.** One entry per foreign
    /// seat and the caller left out: a newest-tab answer would tell a person a
    /// five-minute-old holder is a minute old, and counting the caller as a
    /// holder would refuse every end.
    #[test]
    fn other_owners_names_each_foreign_seat_once_with_its_oldest_tab() {
        let orchestrator = SessionSlot::orchestrator("O", "p");
        let thread = SessionSlot::thread("O", "p", "w");
        let other = SessionSlot::thread("O", "p", "x");
        let mut registry = TabRegistry::default();
        registry.adopt(1, orchestrator.clone(), "T1", "", "").expect("the caller's tab");
        registry.adopt(2, thread.clone(), "T2", "", "").expect("the thread's first");
        registry.adopt(3, thread.clone(), "T3", "", "").expect("the thread's second");
        registry.adopt(4, other.clone(), "T4", "", "").expect("another seat's tab");
        // **The clock is the test's own**, so no instant older than the
        // machine's boot is ever needed.
        let base = Instant::now();
        let now = base + Duration::from_secs(5 * 60);
        registry.tabs.get_mut(&2).expect("the thread's first").since = base;
        registry.tabs.get_mut(&3).expect("the thread's second").since =
            base + Duration::from_secs(4 * 60);
        registry.tabs.get_mut(&4).expect("another seat's tab").since =
            base + Duration::from_secs(4 * 60);

        let holders = registry.other_owners_at(&orchestrator, now);
        assert_eq!(
            holders.len(),
            2,
            "one entry per foreign seat, the caller left out: {holders:?}"
        );
        assert_eq!(holders[0].0, thread);
        assert_eq!(
            holders[0].1,
            Duration::from_secs(5 * 60),
            "the oldest tab is the thread's clock, not its newest: {:?}",
            holders[0].1,
        );
        assert_eq!(holders[1].0, other);
        assert_eq!(
            holders[1].1,
            Duration::from_secs(60),
            "the other seat's clock is its own tab's age: {:?}",
            holders[1].1,
        );
        assert!(
            registry.other_owners_at(&thread, now).iter().all(|(seat, _)| seat != &thread),
            "a seat is never its own holder",
        );
    }

    /// **The youngest popup sets the age.** A keep window is a popup's own
    /// age, so an old popup beside a fresh sign-in must not age the fresh one
    /// out and end the host under it. An ordinary tab is no popup at all.
    #[test]
    fn the_youngest_popup_sets_the_age() {
        let seat = SessionSlot::orchestrator("O", "p");
        let mut registry = TabRegistry::default();
        registry.adopt(1, seat.clone(), "opener", "", "").expect("the opener's row");
        registry.create_under(1, 2, "old", "", "").expect("the old popup's row");
        registry.create_under(1, 3, "fresh", "", "").expect("the fresh popup's row");
        let now = Instant::now();
        let old = now.checked_sub(Duration::from_secs(10 * 60)).expect("ten minutes back");
        let fresh = now.checked_sub(Duration::from_secs(10)).expect("ten seconds back");
        registry.tabs.get_mut(&2).expect("the old popup").since = old;
        registry.tabs.get_mut(&3).expect("the fresh popup").since = fresh;

        assert_eq!(
            registry.popup_age(now),
            Some(Duration::from_secs(10)),
            "the freshest popup is the one a keep window is measured from",
        );

        let mut plain = TabRegistry::default();
        plain.adopt(1, seat, "t1", "", "").expect("an ordinary tab");
        assert_eq!(plain.popup_age(now), None, "an ordinary tab has no age");
    }

    /// **A page target outlives a tab number.** The replace case is the one
    /// this exists for: a successor host's first tab is number 1 again.
    #[test]
    fn a_page_target_resolves_to_its_tab_and_a_gone_one_names_the_listing() {
        let orchestrator = SessionSlot::orchestrator("O", "p");
        let mut registry = TabRegistry::default();
        registry.adopt(1, orchestrator.clone(), "t1", "one", "http://a/").expect("the tab");
        // **The page, not just the only tab**: a second page proves the
        // lookup resolves the target rather than answering the first row.
        registry.adopt(2, orchestrator.clone(), "t2", "two", "http://b/").expect("the second tab");
        // **A row whose page a listing could not name carries an empty
        // target**, and it must not answer a caller that named nothing.
        registry
            .adopt(3, orchestrator, "", "three", "http://c/")
            .expect("a row with no page named");
        assert_eq!(registry.number_of("t1"), Some(1));
        assert_eq!(registry.number_of("t2"), Some(2));
        assert_eq!(registry.number_of("t9"), None);
        assert_eq!(registry.number_of(""), None, "a page nobody named is not a page");
        assert_eq!(registry.listing(), "1: http://a/, 2: http://b/, 3: http://c/");
    }

    #[test]
    fn rows_say_who_owns_each_tab_and_what_state_it_is_in() {
        let orchestrator = SessionSlot::orchestrator("O", "p");
        let thread = SessionSlot::thread("O", "p", "w");
        let mut registry = TabRegistry::default();
        let held = registry
            .adopt(1, orchestrator.clone(), "t1", "one", "http://a/")
            .expect("the held tab");
        let busy =
            registry.adopt(2, thread.clone(), "t2", "two", "http://b/").expect("the busy tab");
        registry.mark_busy(busy, true);
        let dialogs = HashMap::from([(
            held,
            BrowserTabDialog { kind: "confirm".to_owned(), message: "Leave?".to_owned() },
        )]);
        let rows = registry.rows(&HashSet::from([held]), &HashSet::new(), &dialogs);
        assert_eq!(rows[0].state, BrowserTabState::Held);
        assert_eq!(rows[1].state, BrowserTabState::InUse);
        assert_eq!(rows[0].owner, orchestrator);
        assert_eq!(rows[1].owner, thread);
        assert_eq!(rows[0].dialog.as_ref().map(|dialog| dialog.kind.as_str()), Some("confirm"));
        assert_eq!(rows[1].dialog, None, "a tab with no dialog carries none");

        // **A person's control is a use too.** A tab nobody's call is driving
        // reads in use while a viewer holds its role.
        let driven =
            registry.adopt(3, thread.clone(), "t3", "three", "http://c/").expect("the driven tab");
        let rows = registry.rows(&HashSet::from([held]), &HashSet::from([driven]), &dialogs);
        assert_eq!(rows[2].state, BrowserTabState::InUse, "the controlled tab is in use");

        // A neighbour's close moves no number and leaves the held tab held.
        registry.close(busy);
        registry.close(driven);
        let rows = registry.rows(&HashSet::from([held]), &HashSet::new(), &dialogs);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].number, held, "the held tab keeps the number the person was shown");
        assert_eq!(rows[0].state, BrowserTabState::Held);
    }

    /// **A page the driver made for itself is an orphan; a host tab is
    /// not.** The orphan is closed by target, and a row whose target the
    /// driver could not read is left alone rather than closed blind.
    #[test]
    fn only_a_driver_made_page_is_an_orphan() {
        let seat = SessionSlot::orchestrator("O", "p");
        let mut registry = TabRegistry::default();
        registry.adopt(1, seat, "T1", "one", "http://a/").expect("the host tab");
        let listing = [
            tab_row(0, "T1"),
            tab_row(1, "T2"),
            DriverTab {
                index: 2,
                target: String::new(),
                title: String::new(),
                url: String::new(),
                current: false,
            },
        ];
        assert_eq!(orphan_targets(&registry, &listing), vec!["T2".to_owned()]);
    }

    /// **A close clears the unresolved flag, and a number with no row is
    /// never marked**: a close landing between a listing and its mark must
    /// not hold the prune on a retired number.
    #[test]
    fn an_unresolved_flag_goes_with_its_row() {
        let seat = SessionSlot::orchestrator("O", "p");
        let mut registry = TabRegistry::default();
        let one = registry.adopt(1, seat, "T1", "one", "u").expect("the tab");
        registry.mark_unresolved(one);
        assert_eq!(registry.unresolved_tabs(), vec![one]);
        registry.close(one);
        assert!(registry.unresolved_tabs().is_empty(), "a close clears the flag");

        registry.mark_unresolved(9);
        assert!(registry.unresolved_tabs().is_empty(), "a number with no row is not marked");
        registry.mark_unresolved(one);
        assert!(registry.unresolved_tabs().is_empty(), "a retired number is never marked");
    }

    fn tab_row(index: usize, target: &str) -> DriverTab {
        DriverTab {
            index,
            target: target.to_owned(),
            title: String::new(),
            url: String::new(),
            current: false,
        }
    }

    /// **A tab is addressed by its page id, never its number.** The host's
    /// numbers restart with every host, so only the page id names one tab for
    /// its whole life; an id no row carries is refused rather than resolved
    /// to whatever holds that number today.
    #[test]
    fn a_tab_is_addressed_by_its_page_id() {
        let orchestrator = SessionSlot::orchestrator("O", "p");
        let thread = SessionSlot::thread("O", "p", "w");
        let mut registry = TabRegistry::default();
        let mine =
            registry.adopt(1, orchestrator.clone(), "T1", "one", "http://a/").expect("the tab");
        registry.adopt(2, thread.clone(), "T2", "two", "http://b/").expect("the thread's tab");

        assert_eq!(
            registry.owned_target(&orchestrator, "T1"),
            Ok(mine),
            "the id finds its own tab"
        );
        assert_eq!(
            registry.owned_target(&orchestrator, "T2"),
            Err(format!("the tab with page id 'T2' belongs to {}", thread.display())),
            "another session's id is refused by name",
        );
        assert_eq!(
            registry.owned_target(&orchestrator, "gone"),
            Err("no tab has the page id 'gone'".to_owned()),
            "an id no row carries is a refusal, never the tab that holds that number now",
        );
        assert!(
            registry.owned_target(&orchestrator, "").is_err(),
            "an empty id addresses nothing: a row whose page is unnamed is not a wildcard",
        );
    }

    #[test]
    fn a_popup_belongs_to_its_openers_owner() {
        let thread = SessionSlot::thread("O", "p", "w");
        let mut registry = TabRegistry::default();
        let opener = registry.adopt(1, thread.clone(), "t1", "one", "u").expect("the opener");
        let popup =
            registry.create_under(opener, 2, "t2", "two", "http://b/").expect("the opener exists");
        assert_eq!(
            registry.owner(popup),
            Some(&thread),
            "the popup is the opener's, not the caller's"
        );
        assert!(
            registry.create_under(99, 3, "t3", "three", "http://c/").is_err(),
            "an unknown opener is refused",
        );
    }

    /// **A popup is a person's window and never the session's place.** It is
    /// opened under the page that raised it, the session stays on its own tab
    /// while it is open, and closing it (or closing the opener first) hands
    /// nothing back: the session was never on it.
    #[test]
    fn a_popup_never_takes_the_sessions_place() {
        let thread = SessionSlot::thread("O", "p", "w");
        let mut registry = TabRegistry::default();
        let opener = registry.adopt(1, thread.clone(), "t1", "one", "u").expect("the opener");
        let popup = registry.create_under(opener, 2, "t2", "two", "http://b/").expect("the popup");
        assert!(registry.is_person(popup), "a popup is a person's window");
        assert_eq!(registry.current(&thread), Some(opener), "the session stays on its own tab");
        registry.close(popup);
        assert_eq!(registry.current(&thread), Some(opener), "and closing it changes nothing");

        let popup =
            registry.create_under(opener, 3, "t3", "three", "http://c/").expect("a second popup");
        registry.close(opener);
        assert_eq!(registry.current(&thread), None, "the opener's close leaves no place");
        assert_eq!(registry.owner(popup), Some(&thread), "the popup keeps its owner for the sweep");
        assert!(registry.is_person(popup), "and stays the person's window");
        assert!(
            registry.popup_age(Instant::now()).is_some(),
            "**the popup is still a popup after its opener goes**, or the attach-timeout hold \
             stops covering a sign-in page that is open",
        );

        // **A chain survives its middle.** A popup opened by a popup keeps
        // its own opener link, and the session stays on its own tab
        // throughout: no popup is ever a place a session can be.
        let root = registry.adopt(4, thread.clone(), "t4", "four", "u").expect("a root");
        let middle = registry.create_under(root, 5, "t5", "five", "http://e/").expect("the middle");
        let leaf = registry.create_under(middle, 6, "t6", "six", "http://f/").expect("the leaf");
        registry.close(middle);
        assert_eq!(registry.current(&thread), Some(root), "the session never left its tab");
        registry.close(leaf);
        assert_eq!(registry.current(&thread), Some(root), "and closing the leaf changes nothing");
    }

    /// **The export is Playwright's own line plus one machine line.** The
    /// agent never sees it: the service re-renders the list in forge's words.
    #[test]
    fn the_export_names_each_tab_target_and_position() {
        let text = "FORGE-TABS [{\"i\":0,\"target\":\"T1\",\"title\":\"one\",\
                    \"url\":\"http://a/\",\"current\":true},{\"i\":1,\
                    \"target\":\"T2\",\"title\":\"two\",\"url\":\"http://b/\",\"current\":false}]\n\
                    - 0: (current) [one](http://a/)\n- 1: [two](http://b/)\n";
        let tabs = parse_export(text).expect("the export parses");
        assert_eq!(tabs.len(), 2);
        assert_eq!(tabs[1].index, 1);
        assert_eq!(tabs[1].target, "T2", "the target is where CDP drives it");
        assert_eq!(tabs[1].title, "two");
        assert!(tabs[0].current, "the first tab is the current one");
        assert!(
            parse_export("- 0: [one](http://a/)\n").is_err(),
            "a listing with no export is refused"
        );
    }
}
