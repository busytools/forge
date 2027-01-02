use super::*;
use std::fs;
use tempfile::tempdir;

/// A layer that records every event's `event_name` and its rendered
/// fields, for the boot tests that assert what was logged.
#[derive(Clone, Default)]
struct CapturedEventNames {
    names: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    levels: std::sync::Arc<std::sync::Mutex<Vec<tracing::Level>>>,
    fields: std::sync::Arc<std::sync::Mutex<Vec<(String, String)>>>,
}

struct EventFields {
    name: String,
    fields: Vec<String>,
}

impl tracing::field::Visit for EventFields {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if field.name() == "event_name" {
            self.name = value.to_owned();
        } else {
            self.fields.push(format!("{}={}", field.name(), value));
        }
    }

    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "event_name" && self.name.is_empty() {
            self.name = format!("{value:?}").trim_matches('"').to_owned();
        } else if field.name() != "event_name" {
            self.fields.push(format!("{}={:?}", field.name(), value));
        }
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for CapturedEventNames {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        let mut visitor = EventFields { name: String::new(), fields: Vec::new() };
        event.record(&mut visitor);
        if visitor.name.is_empty() {
            return;
        }
        self.fields
            .lock()
            .expect("capture")
            .push((visitor.name.clone(), visitor.fields.join(", ")));
        self.names.lock().expect("capture").push(visitor.name);
        self.levels.lock().expect("capture").push(*event.metadata().level());
    }
}

impl CapturedEventNames {
    fn contains(&self, name: &str) -> bool {
        self.names.lock().expect("capture").iter().any(|logged| logged == name)
    }

    /// The level of the last event carrying `name`.
    fn level_for(&self, name: &str) -> Option<tracing::Level> {
        let names = self.names.lock().expect("capture");
        let levels = self.levels.lock().expect("capture");
        names
            .iter()
            .zip(levels.iter())
            .rev()
            .find(|(event, _)| event.as_str() == name)
            .map(|(_, level)| *level)
    }

    /// The rendered fields of the last event carrying `name`.
    fn fields_for(&self, name: &str) -> Option<String> {
        self.fields
            .lock()
            .expect("capture")
            .iter()
            .rev()
            .find(|(event, _)| event == name)
            .map(|(_, fields)| fields.clone())
    }
}

/// Boot a workspace under a subscriber capturing every event name.
fn boot_capturing(dir: &std::path::Path) -> (Workspace, CapturedEventNames) {
    use tracing_subscriber::layer::SubscriberExt;
    let logged = CapturedEventNames::default();
    let subscriber = tracing_subscriber::registry().with(logged.clone());
    let workspace =
        tracing::subscriber::with_default(subscriber, || Workspace::new_for_test(dir.to_owned()))
            .expect("boot");
    (workspace, logged)
}

/// Every auth class logs the repair line that can actually repair
/// it. The base-url class is load-bearing: a global `[env]` setup
/// token reaches base-url accounts too, and a token-first mapping
/// would send their 401 to the re-mint advice against a credential
/// those endpoints never read.
#[test]
fn auth_repair_hint_keys_on_the_credential_shape() {
    use forge_primitives::account::AccountAuth;

    assert_eq!(
        auth_repair_hint(AccountAuth::BaseUrl),
        "usage_poll fetch failed with auth error; fix the account's token and \
             base_url keys and restart forge",
        "the base-url class is repaired by a flat-key edit",
    );
    assert_eq!(
        auth_repair_hint(AccountAuth::Token),
        "usage_poll fetch failed with auth error; mint the setup token on the account \
             block (claude setup-token) and restart forge",
        "the token class repairs through the account block's setup token",
    );
}

/// The supersession guard that keeps a re-spawn intact: a stale
/// predecessor task exiting must NOT wipe
/// the successor's pool entry, command sender, or domain handle -
/// all three are gated together on `Arc` identity. The current
/// owner's own exit still releases all three.
#[test]
fn release_session_if_current_is_supersession_safe() {
    let (ws, _rx) = Workspace::testing_stub();
    let key = SessionSlot::from_str_for_test("sup-key");

    let (ha, _rxa) = Workspace::testing_stub_handle();
    let arc_a = Arc::new(ha);
    let (hb, _rxb) = Workspace::testing_stub_handle();
    let arc_b = Arc::new(hb);

    // The successor (account B) owns all three registrations.
    let (tx, _cmd_rx) = mpsc::unbounded_channel::<Command>();
    ws.pool.lock().insert(
        key.clone(),
        PooledAgent {
            handle: Arc::clone(&arc_b),
            account: AccountKey("B".to_owned()),
            permission_mode: None,
            registration: None,
            session_id: "pooled-session".to_owned(),
        },
    );
    ws.command_senders.lock().insert(key.clone(), tx);
    ws.register_domain_session(key.clone(), Some(Arc::clone(&arc_b)));
    // The successor's held asks live in slot-keyed registries, the shape
    // a child death has to leave alone when the exiting task is a
    // superseded predecessor.
    let ask = forge_primitives::settings::SettingsWriteAsk {
        id: uuid::Uuid::new_v4(),
        edits: vec![forge_primitives::settings::SettingsWriteChange {
            key: "sessions.heal_attempts".to_owned(),
            current: serde_json::json!(2),
            proposed: serde_json::json!(4),
            unset: false,
            removed: false,
        }],
    };
    ws.register_settings_write(&key, ask);
    ws.vault_asks.register(
        &key,
        forge_primitives::vault::VaultDraft::new(
            forge_primitives::vault::VaultTool::Search,
            "search for 'bank'",
        ),
        false,
    );
    ws.register_document_hand_off(
        &key,
        "/proj/docs/plan.md",
        true,
        "approve the plan before I cut it",
    );

    // The superseded predecessor (account A) exits and runs its
    // cleanup. Its handle no longer matches the pooled one, so the
    // guard no-ops across every map and B's live session survives.
    ws.release_session_if_current(&key, &arc_a);
    assert!(ws.pool.lock().contains_key(&key), "pool entry for B survives A's exit");
    assert!(ws.command_senders.lock().contains_key(&key), "command sender for B survives");
    assert!(ws.domain_handles.lock().contains_key(&key), "domain handle for B survives");
    assert_eq!(ws.pending_asks(&key).len(), 3, "B's held asks survive A's exit");

    // The current owner's own exit DOES release all three maps, and the
    // asks it was holding with them.
    ws.release_session_if_current(&key, &arc_b);
    assert!(!ws.pool.lock().contains_key(&key), "current owner removes the pool entry");
    assert!(!ws.command_senders.lock().contains_key(&key), "command sender removed");
    assert!(!ws.domain_handles.lock().contains_key(&key), "domain handle removed");
    assert!(ws.pending_asks(&key).is_empty(), "and the asks it held end with it");
}

/// A superseded task's release is a no-op: the identity check returns
/// false before the pool entry leaves, and the slot's remembered
/// documents root survives for the successor.
#[test]
fn release_session_if_current_with_a_stale_handle_keeps_the_remembered_documents_root() {
    let (ws, _rx) = Workspace::testing_stub();
    let key = SessionSlot::from_str_for_test("stale-release-documents-root");
    let (stale_handle, _stale_rx) = Workspace::testing_stub_handle();
    let stale_handle = Arc::new(stale_handle);
    let (current_handle, _current_rx) = Workspace::testing_stub_handle();
    let current_handle = Arc::new(current_handle);
    ws.pool.lock().insert(
        key.clone(),
        PooledAgent {
            handle: Arc::clone(&current_handle),
            account: AccountKey("Acct".to_owned()),
            permission_mode: None,
            registration: None,
            session_id: "current-id".to_owned(),
        },
    );
    ws.remember_documents_root(&key, Some("/seat/documents"));
    let remembered = Some(PathBuf::from("/seat/documents"));
    assert_eq!(ws.remembered_documents_root(&key), remembered, "the control");

    assert!(
        !ws.release_session_if_current(&key, &stale_handle),
        "a stale predecessor releases nothing",
    );
    assert_eq!(
        ws.remembered_documents_root(&key),
        remembered,
        "the successor's remembered documents root survives a stale release",
    );
    assert!(ws.pool.lock().contains_key(&key), "and its pool entry survives");
}

/// The matching owner's release forgets the slot's remembered documents
/// root while the pool lock is still held, so a successor spawn cannot
/// insert between the pool removal and the clear.
#[test]
fn release_session_if_current_forgets_the_remembered_documents_root_under_the_pool_lock() {
    let (ws, _rx) = Workspace::testing_stub();
    let key = SessionSlot::from_str_for_test("release-if-current-documents-root");
    let (handle, _handle_rx) = Workspace::testing_stub_handle();
    let handle = Arc::new(handle);
    ws.pool.lock().insert(
        key.clone(),
        PooledAgent {
            handle: Arc::clone(&handle),
            account: AccountKey("Acct".to_owned()),
            permission_mode: None,
            registration: None,
            session_id: "pooled-session".to_owned(),
        },
    );
    ws.remember_documents_root(&key, Some("/seat/documents"));
    assert_eq!(
        ws.remembered_documents_root(&key),
        Some(PathBuf::from("/seat/documents")),
        "the control: the slot holds a remembered root",
    );

    let probe_ws = Arc::clone(&ws);
    let probe_key = key.clone();
    *ws.release_probe.lock() = Some(Arc::new(move || {
        assert!(
            probe_ws.pool.try_lock().is_none(),
            "the pool lock is still held when the remembered root is forgotten",
        );
        assert_eq!(
            probe_ws.remembered_documents_root(&probe_key),
            None,
            "the remembered documents root is already gone under the pool lock",
        );
    }));
    assert!(ws.release_session_if_current(&key, &handle), "the matching owner releases");
    *ws.release_probe.lock() = None;

    assert_eq!(
        ws.remembered_documents_root(&key),
        None,
        "the released slot's remembered documents root is gone",
    );
}

/// `release_session` drops the released slot's remembered documents root.
#[test]
fn release_session_forgets_the_remembered_documents_root() {
    let (ws, _rx) = Workspace::testing_stub();
    let key = SessionSlot::from_str_for_test("release-documents-root");
    let (handle, _handle_rx) = Workspace::testing_stub_handle();
    let handle = Arc::new(handle);
    ws.pool.lock().insert(
        key.clone(),
        PooledAgent {
            handle,
            account: AccountKey("Acct".to_owned()),
            permission_mode: None,
            registration: None,
            session_id: "pooled-session".to_owned(),
        },
    );
    ws.remember_documents_root(&key, Some("/seat/documents"));
    assert_eq!(
        ws.remembered_documents_root(&key),
        Some(PathBuf::from("/seat/documents")),
        "the control: the slot holds a remembered root",
    );

    ws.release_session(&key);

    assert_eq!(
        ws.remembered_documents_root(&key),
        None,
        "the released slot's remembered documents root is gone",
    );
}

/// `release_session` retires the seat's domain: the handle leaves the map
/// and the retired domain's occupant id is cleared, so a reader still
/// holding the domain sees the seat gone rather than a stale live id.
#[test]
fn release_session_clears_the_retired_domains_session_id() {
    let (ws, _rx) = Workspace::testing_stub();
    let key = SessionSlot::from_str_for_test("release-clears-id");
    let domain = ws.register_domain_session(key.clone(), None);
    domain.lock().session_id = Some(forge_primitives::SessionId::new("released-id"));

    ws.release_session(&key);

    assert!(!ws.domain_handles.lock().contains_key(&key), "the domain handle leaves the map");
    assert!(domain.lock().session_id.is_none(), "and its retired occupant id is cleared");
}

/// **The release retires the seat's domain under the pool lock.** A
/// successor spawn hoists the seat's domain first and only then takes the
/// pool to insert its entry; if the dying task dropped the pool before
/// clearing the domain, a successor could insert and connect in the gap
/// and have its live session id wiped. The probe runs after the
/// retirement and must find the pool still locked, so a lock released
/// anywhere before the clear is caught (#3225, delta 2, T3).
#[test]
fn a_release_retires_the_domain_under_the_pool_lock() {
    let (ws, _rx) = Workspace::testing_stub();
    let key = SessionSlot::from_str_for_test("retire-under-lock");
    let (dying_handle, _rx) = Workspace::testing_stub_handle();
    let dying_handle = Arc::new(dying_handle);
    ws.pool.lock().insert(
        key.clone(),
        PooledAgent {
            handle: Arc::clone(&dying_handle),
            account: AccountKey("Acct".to_owned()),
            permission_mode: None,
            registration: None,
            session_id: "dying-id".to_owned(),
        },
    );
    let domain = ws.register_domain_session(key.clone(), Some(Arc::clone(&dying_handle)));
    domain.lock().session_id = Some(forge_primitives::SessionId::new("dying-id"));

    let probe_ws = Arc::clone(&ws);
    *ws.release_probe.lock() = Some(Arc::new(move || {
        assert!(
            probe_ws.pool.try_lock().is_none(),
            "the pool lock is still held while the seat's domain retires",
        );
    }));
    ws.release_session_if_current(&key, &dying_handle);
    *ws.release_probe.lock() = None;

    assert!(domain.lock().session_id.is_none(), "the dying seat's id is cleared");
    assert!(!ws.pool.lock().contains_key(&key), "its pool entry is gone");

    // A release whose seat a successor already took is a no-op, so the
    // live successor's id and registrations survive the dying task.
    let (successor_handle, _rx) = Workspace::testing_stub_handle();
    let successor_handle = Arc::new(successor_handle);
    ws.pool.lock().insert(
        key.clone(),
        PooledAgent {
            handle: Arc::clone(&successor_handle),
            account: AccountKey("Acct".to_owned()),
            permission_mode: None,
            registration: None,
            session_id: "successor-id".to_owned(),
        },
    );
    let live = ws.register_domain_session(key.clone(), Some(Arc::clone(&successor_handle)));
    live.lock().session_id = Some(forge_primitives::SessionId::new("successor-id"));

    ws.release_session_if_current(&key, &dying_handle);

    assert!(
        ws.pool.lock().contains_key(&key),
        "the successor's pool entry survives the dying task's release",
    );
    assert_eq!(
        live.lock().session_id.as_ref().map(forge_primitives::SessionId::as_str),
        Some("successor-id"),
        "and its live session id is not wiped",
    );
}

/// The workspace's `VaultHost::seat_live` delegate reads the command
/// sender registry: a seat is live only while its sender exists.
#[test]
fn the_workspace_host_reports_a_seat_live_only_while_its_sender_exists() {
    let (ws, _rx) = Workspace::testing_stub();
    let key = SessionSlot::from_str_for_test("host-seat-live");
    let (tx, _cmd_rx) = mpsc::unbounded_channel::<Command>();
    ws.command_senders.lock().insert(key.clone(), tx);
    assert!(
        <Workspace as forge_tools::vault::VaultHost>::seat_live(ws.as_ref(), &key),
        "a registered sender makes the seat live",
    );
    ws.command_senders.lock().remove(&key);
    assert!(
        !<Workspace as forge_tools::vault::VaultHost>::seat_live(ws.as_ref(), &key),
        "the seat is not live once its sender leaves",
    );
}

/// **A release retires the seat's sender before the asks are swept.** A
/// vault tool handler blocked on a parked card checks `seat_live` after
/// the sweep; if the sweep ran first it could park a fresh card for a seat
/// already gone. The probe runs at the start of `abandon_asks_for` and
/// must find the sender removed already, on both release doors.
#[test]
fn a_release_retires_the_seat_before_sweeping_its_asks() {
    for if_current in [false, true] {
        let door = if if_current { "release_session_if_current" } else { "release_session" };
        let (ws, _rx) = Workspace::testing_stub();
        let key = SessionSlot::from_str_for_test("release-before-sweep");
        let (handle, _handle_rx) = Workspace::testing_stub_handle();
        let handle = Arc::new(handle);
        ws.pool.lock().insert(
            key.clone(),
            PooledAgent {
                handle: Arc::clone(&handle),
                account: AccountKey("Acct".to_owned()),
                permission_mode: None,
                registration: None,
                session_id: "pooled-session".to_owned(),
            },
        );
        let _domain = ws.register_domain_session(key.clone(), Some(Arc::clone(&handle)));
        let (tx, _cmd_rx) = mpsc::unbounded_channel::<Command>();
        ws.command_senders.lock().insert(key.clone(), tx);
        let (vault_id, _vault) = ws.vault_asks.register(
            &key,
            forge_primitives::vault::VaultDraft::new(
                forge_primitives::vault::VaultTool::Search,
                "search for 'bank'",
            ),
            false,
        );
        assert_eq!(ws.pending_asks(&key).len(), 1, "{door}: the control: the ask is parked");

        let probe_ws = Arc::clone(&ws);
        let probe_key = key.clone();
        let probe_door = door.to_owned();
        let ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let probe_ran = Arc::clone(&ran);
        *ws.sweep_probe.lock() = Some(Arc::new(move || {
            assert!(
                !probe_ws.session_is_live(&probe_key),
                "{probe_door}: the seat's command sender leaves before its asks are swept",
            );
            probe_ran.store(true, std::sync::atomic::Ordering::SeqCst);
        }));
        if if_current {
            ws.release_session_if_current(&key, &handle);
        } else {
            ws.release_session(&key);
        }
        *ws.sweep_probe.lock() = None;

        assert!(ran.load(std::sync::atomic::Ordering::SeqCst), "{door}: the sweep probe ran");
        assert!(!ws.session_is_live(&key), "{door}: the released seat is not live");
        assert!(ws.pending_asks(&key).is_empty(), "{door}: the released seat holds no ask");
        assert!(!ws.vault_asks.is_waiting(vault_id, &key), "{door}: the vault ask ended");
    }
}

/// A release drops the gateway binding of the occupant it removes, on
/// both release doors; a superseded handle's release removes nothing.
#[test]
fn releasing_a_seat_drops_its_gateway_binding() {
    for if_current in [false, true] {
        let (ws, _rx) = Workspace::testing_stub();
        let key = SessionSlot::from_str_for_test("release-binding");
        let (handle, _handle_rx) = Workspace::testing_stub_handle();
        let handle = Arc::new(handle);
        ws.pool.lock().insert(
            key.clone(),
            PooledAgent {
                handle: Arc::clone(&handle),
                account: AccountKey("A".to_owned()),
                permission_mode: None,
                registration: Some(forge_gateway::binding::Registration {
                    org: "Org".to_owned(),
                    project: "forge".to_owned(),
                    session: "bound-id".to_owned(),
                    account: AccountKey("A".to_owned()),
                    provider: forge_primitives::account::Provider::Anthropic,
                }),
                session_id: "bound-id".to_owned(),
            },
        );
        ws.gateway.bindings.bind("Org", "forge", "bound-id", AccountKey("A".to_owned()));
        let door = if if_current { "release_session_if_current" } else { "release_session" };
        if if_current {
            ws.release_session_if_current(&key, &handle);
        } else {
            ws.release_session(&key);
        }
        assert_eq!(
            ws.gateway.bindings.binding_for("Org", "forge", "bound-id"),
            None,
            "{door}: the released occupant's gateway binding is dropped",
        );
        ws.gateway.bindings.bind("Org", "forge", "bound-id", AccountKey("Late".to_owned()));
        assert_eq!(
            ws.gateway.bindings.binding_for("Org", "forge", "bound-id"),
            None,
            "{door}: a late bind for the released session is refused",
        );
    }

    // A superseded handle's release removes nothing and leaves the live
    // occupant's binding intact.
    let (ws, _rx) = Workspace::testing_stub();
    let key = SessionSlot::from_str_for_test("stale-release-binding");
    let (stale, _stale_rx) = Workspace::testing_stub_handle();
    let stale = Arc::new(stale);
    let (current, _current_rx) = Workspace::testing_stub_handle();
    let current = Arc::new(current);
    ws.pool.lock().insert(
        key.clone(),
        PooledAgent {
            handle: Arc::clone(&current),
            account: AccountKey("B".to_owned()),
            permission_mode: None,
            registration: Some(forge_gateway::binding::Registration {
                org: "Org".to_owned(),
                project: "forge".to_owned(),
                session: "successor-id".to_owned(),
                account: AccountKey("B".to_owned()),
                provider: forge_primitives::account::Provider::Anthropic,
            }),
            session_id: "successor-id".to_owned(),
        },
    );
    ws.gateway.bindings.bind("Org", "forge", "successor-id", AccountKey("B".to_owned()));
    assert!(!ws.release_session_if_current(&key, &stale), "the stale handle releases nothing");
    assert_eq!(
        ws.gateway.bindings.binding_for("Org", "forge", "successor-id"),
        Some(AccountKey("B".to_owned())),
        "the live occupant's gateway binding survives a superseded release",
    );
}

/// A release drops the gateway forward client of the occupant it removes,
/// on both release doors; a superseded handle's release leaves it intact.
#[test]
fn releasing_a_seat_drops_its_session_client() {
    for if_current in [false, true] {
        let (ws, _rx) = Workspace::testing_stub();
        let key = SessionSlot::from_str_for_test("release-client");
        let (handle, _handle_rx) = Workspace::testing_stub_handle();
        let handle = Arc::new(handle);
        ws.pool.lock().insert(
            key.clone(),
            PooledAgent {
                handle: Arc::clone(&handle),
                account: AccountKey("A".to_owned()),
                permission_mode: None,
                registration: Some(forge_gateway::binding::Registration {
                    org: "Org".to_owned(),
                    project: "forge".to_owned(),
                    session: "bound-id".to_owned(),
                    account: AccountKey("A".to_owned()),
                    provider: forge_primitives::account::Provider::Anthropic,
                }),
                session_id: "bound-id".to_owned(),
            },
        );
        ws.gateway.seed_session_client_for_test("Org", "forge", "bound-id");
        let door = if if_current { "release_session_if_current" } else { "release_session" };
        if if_current {
            ws.release_session_if_current(&key, &handle);
        } else {
            ws.release_session(&key);
        }
        assert!(
            !ws.gateway.has_session_client_for_test("Org", "forge", "bound-id"),
            "{door}: the released occupant's forward client is dropped",
        );
    }

    // A superseded handle's release removes nothing and leaves the live
    // occupant's forward client intact.
    let (ws, _rx) = Workspace::testing_stub();
    let key = SessionSlot::from_str_for_test("stale-release-client");
    let (stale, _stale_rx) = Workspace::testing_stub_handle();
    let stale = Arc::new(stale);
    let (current, _current_rx) = Workspace::testing_stub_handle();
    let current = Arc::new(current);
    ws.pool.lock().insert(
        key.clone(),
        PooledAgent {
            handle: Arc::clone(&current),
            account: AccountKey("B".to_owned()),
            permission_mode: None,
            registration: Some(forge_gateway::binding::Registration {
                org: "Org".to_owned(),
                project: "forge".to_owned(),
                session: "successor-id".to_owned(),
                account: AccountKey("B".to_owned()),
                provider: forge_primitives::account::Provider::Anthropic,
            }),
            session_id: "successor-id".to_owned(),
        },
    );
    ws.gateway.seed_session_client_for_test("Org", "forge", "successor-id");
    assert!(!ws.release_session_if_current(&key, &stale), "the stale handle releases nothing");
    assert!(
        ws.gateway.has_session_client_for_test("Org", "forge", "successor-id"),
        "the live occupant's forward client survives a superseded release",
    );
}

/// The workspace gateway is built with the per-session client host
/// installed: removing the host install reverts every forward to one
/// shared client.
#[test]
fn a_workspace_gateway_installs_the_per_session_client_host() {
    let (ws, _rx) = Workspace::testing_stub();
    assert!(
        ws.gateway.has_session_client_host_for_test(),
        "the workspace gateway installs the per-session client host"
    );
}

/// A workspace built by the real constructor installs the per-session
/// client host; the testing stub alone would not catch the boot path
/// bypassing the shared helper.
#[test]
fn a_booted_workspace_installs_the_per_session_client_host() {
    let dir = make_workspace_dir();
    let workspace = Workspace::new_for_test(dir.path().to_owned()).expect("workspace boots");
    assert!(
        workspace.gateway.has_session_client_host_for_test(),
        "the boot path installs the per-session client host",
    );
}

/// A task row for the board tests: project `proj`, test-commit evidence
/// and epoch timestamps; callers override what a case needs.
fn board_task(
    id: &str,
    status: forge_primitives::tasks::TaskStatus,
    owner: Option<SessionSlot>,
) -> forge_primitives::tasks::Task {
    use forge_primitives::tasks::{Evidence, Task, TaskId, TaskKind};
    Task {
        id: TaskId::from(id),
        project_name: "proj".to_owned(),
        subject: format!("subject {id}"),
        active_form: None,
        detail: None,
        status,
        kind: TaskKind::Finite,
        owner,
        parent: None,
        waiting_on: None,
        request: None,
        estimate: None,
        cadence: None,
        rank: None,
        verify: None,
        attested: None,
        reserved: None,
        links: Vec::new(),
        evidence: Some(Evidence {
            commit: Some("test-commit".to_owned()),
            repo: None,
            path: None,
            orchestrator_verified: None,
            excerpt: None,
            verified_at: None,
            verified_repo: None,
            problem: None,
        }),
        version: 0,
        archived_at: None,
        created_at: std::time::SystemTime::UNIX_EPOCH,
        updated_at: std::time::SystemTime::UNIX_EPOCH,
    }
}

/// A workspace over a temp config dir with `proj` seeded at
/// `project_path` and a redb store beside it.
fn board_workspace(
    project_path: &str,
) -> (tempfile::TempDir, Arc<Workspace>, mpsc::UnboundedReceiver<SeatUpdate>) {
    let dir = tempdir().expect("tempdir");
    let (ws, rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
    ws.seed_test_project("proj", project_path);
    ws.install_db_for_test(crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"));
    (dir, ws, rx)
}

/// A workspace whose config carries a real `forge.toml` naming `proj`,
/// for the board arms that resolve the project through `config.projects`.
fn board_workspace_with_forge_toml()
-> (tempfile::TempDir, Arc<Workspace>, mpsc::UnboundedReceiver<SeatUpdate>) {
    let dir = tempdir().expect("tempdir");
    let path = dir.path().join("proj").display().to_string();
    write_forge_toml(
        dir.path(),
        "TestOrg",
        &["Stargate"],
        "",
        &[("proj", &path, None)],
        &[("Stargate", "t", &["claude-sonnet-5"], "anthropic", None)],
    );
    let config = crate::config::load_from_dir(dir.path()).expect("load config");
    let (ws, rx) = Workspace::testing_stub_with_config(dir.path().to_owned(), config)
        .expect("the stub config is well-formed");
    ws.install_db_for_test(crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"));
    (dir, ws, rx)
}

/// A board notice names the board it came from, its marker, and the
/// board-sweep skill that settles it.
fn assert_board_notice(text: &str, marker: &str) {
    assert!(text.contains("task board:"), "{text}");
    assert!(text.contains(marker), "{marker:?} missing: {text}");
    assert!(
        text.contains("Run forge-board-sweep to settle it."),
        "the notice names the board-sweep skill: {text}",
    );
}

/// The board's reserve toggle reaches the store through the command bus
/// (#2423/C): the pick is the user's, and releasing it clears it.
#[tokio::test]
async fn a_board_reservation_dispatches_and_lands() {
    use forge_primitives::tasks::ReservedBy;
    let (_dir, ws, _rx) = board_workspace("/tmp/tp-board-reserve");
    ws.push_task(board_task("t-1", forge_primitives::tasks::TaskStatus::Pending, None));

    ws.dispatch(Command::TaskReserve {
        project: "proj".to_owned(),
        id: "t-1".to_owned(),
        reserved: true,
    })
    .expect("app-level commands are accepted");
    assert_eq!(
        ws.tasks_for_project("proj")[0].reserved,
        Some(ReservedBy::User),
        "the pick is reserved through the board's own command",
    );

    ws.dispatch(Command::TaskReserve {
        project: "proj".to_owned(),
        id: "t-1".to_owned(),
        reserved: false,
    })
    .expect("accepted");
    assert_eq!(ws.tasks_for_project("proj")[0].reserved, None, "and released");
}

/// The board's reopen reaches the store through the command bus
/// (#2423/B): an attestation is struck, the gate re-minted and the row
/// parked on the user again.
#[tokio::test]
async fn a_board_reopen_dispatches_and_parks_the_row() {
    use forge_primitives::tasks::{By, TaskId, TaskStatus, Verify};
    let (_dir, ws, mut rx) = board_workspace("/tmp/tp-board-reopen");
    let owner = SessionSlot::new("TestOrg", "proj", "w1");
    let _owner_routed = install_fake_session_task(&ws, &owner);
    let orchestrator = SessionSlot::orchestrator("TestOrg", "proj");
    ws.push_task(board_task("epic", TaskStatus::Pending, None));
    let mut child = board_task("t-1", TaskStatus::Pending, Some(owner.clone()));
    child.parent = Some(TaskId::from("epic"));
    child.verify = Some(Verify::User);
    ws.push_task(child);
    ws.update_task("proj", &TaskId::from("t-1"), By::System, |task| {
        task.status = TaskStatus::Completed;
    })
    .expect("no refusal")
    .expect("the row is there");
    ws.attest_task("proj", &TaskId::from("t-1"), &orchestrator, "looks good")
        .expect("no refusal")
        .expect("the row is there");

    ws.dispatch(Command::TaskReopen { project: "proj".to_owned(), id: "t-1".to_owned() })
        .expect("app-level commands are accepted");
    let (key, text) = told_one(&mut rx);
    assert_eq!(key, owner, "the notice goes to the row's owner");
    assert_board_notice(&text, "reopened");
    let reopened = ws
        .tasks_for_project("proj")
        .into_iter()
        .find(|task| task.id == TaskId::from("t-1"))
        .expect("t-1");
    assert_eq!(reopened.status, TaskStatus::Waiting, "the row is back on the look");
    assert_eq!(reopened.attested, None, "the attestation is struck");
    assert_eq!(reopened.verify, Some(Verify::User), "and the gate re-minted");
    assert!(
        reopened.waiting_on.as_ref().is_some_and(|wait| wait.verification),
        "parked on the user: {:?}",
        reopened.waiting_on,
    );
}

/// The board's edits reach the store through the command bus, and a
/// refusal says so on the service line - a press that did nothing and
/// a press the core refused must not read the same.
#[tokio::test]
async fn a_board_verdict_dispatches_and_a_refusal_says_so() {
    use forge_primitives::tasks::{By, TaskId, TaskStatus};
    let (_dir, ws, mut rx) = board_workspace("/tmp/tp-board-dispatch");
    let mut row = board_task("t-1", TaskStatus::Pending, None);
    // A child, so the approval completes it on the live board -
    // a root would close and archive, which is a different test.
    row.parent = Some(TaskId::from("epic"));
    row.verify = Some(forge_primitives::tasks::Verify::User);
    ws.push_task(row);
    ws.update_task("proj", &TaskId::from("t-1"), By::System, |task| {
        task.status = TaskStatus::Completed;
    })
    .expect("no refusal")
    .expect("the row is there");

    ws.dispatch(Command::TaskVerdict {
        project: "proj".to_owned(),
        id: "t-1".to_owned(),
        approve: true,
        words: None,
    })
    .expect("app-level commands are accepted");
    let stored = ws.tasks_for_project("proj");
    assert_eq!(stored[0].status, TaskStatus::Completed, "the verdict landed");

    // The same verdict again names a row no longer waiting: the refusal
    // reaches the service line rather than only the log.
    ws.dispatch(Command::TaskVerdict {
        project: "proj".to_owned(),
        id: "t-1".to_owned(),
        approve: true,
        words: None,
    })
    .expect("accepted");
    let mut refused = false;
    while let Ok(frame) = rx.try_recv() {
        if let crate::protocol::SessionUpdate::ServiceStatus { message, .. } =
            std::sync::Arc::unwrap_or_clone(frame.update)
            && message.contains("refused a verdict")
        {
            refused = true;
        }
    }
    assert!(refused, "a refused edit is said on the service line");
}

/// The rest of the board's edits say so too, the not-found case included:
/// a rank or an assignment naming a row that has gone, and an assignment
/// naming a project this forge does not carry, are presses whose silence
/// would read as success.
#[tokio::test]
async fn a_board_edit_that_does_not_land_says_so() {
    use forge_primitives::tasks::TaskStatus;
    let (_dir, ws, mut rx) = board_workspace("/tmp/tp-board-misses");

    for (command, named) in [
        (
            Command::TaskRank {
                project: "proj".to_owned(),
                id: "gone".to_owned(),
                to: crate::protocol::RankMove::Top,
            },
            "refused a re-order",
        ),
        (
            Command::TaskAssign {
                project: "proj".to_owned(),
                id: "gone".to_owned(),
                owner: Some("orchestrator".to_owned()),
            },
            "refused an assignment",
        ),
        (
            Command::TaskMove {
                project: "proj".to_owned(),
                id: "gone".to_owned(),
                to: TaskStatus::InProgress,
                place: None,
            },
            "refused a move",
        ),
        (
            Command::TaskAssign {
                project: "no-such-project".to_owned(),
                id: "gone".to_owned(),
                owner: None,
            },
            "refused an assignment",
        ),
    ] {
        ws.dispatch(command).expect("app-level commands are accepted");
        let mut said = false;
        while let Ok(frame) = rx.try_recv() {
            if let crate::protocol::SessionUpdate::ServiceStatus { message, .. } =
                std::sync::Arc::unwrap_or_clone(frame.update)
                && message.contains(named)
            {
                said = true;
            }
        }
        assert!(said, "{named} was not said on the service line");
    }
}

/// **A drop into Waiting on a row with no wait is refused on the
/// service line.** The board's move runs the same commit path as the
/// tool, so the card stays where it was and the line says why rather
/// than landing a waiting row the approve and the answer both refuse
/// (#3260 review).
#[tokio::test]
async fn a_board_drop_into_waiting_on_a_plain_row_says_why() {
    use forge_primitives::tasks::TaskStatus;
    let (_dir, ws, mut rx) = board_workspace("/tmp/tp-board-drop-waiting");
    let mut row = board_task("t-1", TaskStatus::Pending, None);
    row.subject = "the plain row".to_owned();
    row.evidence = None;
    ws.push_task(row);

    ws.dispatch(Command::TaskMove {
        project: "proj".to_owned(),
        id: "t-1".to_owned(),
        to: TaskStatus::Waiting,
        place: None,
    })
    .expect("app-level commands are accepted");
    let mut said = None;
    while let Ok(frame) = rx.try_recv() {
        if let crate::protocol::SessionUpdate::ServiceStatus { message, .. } =
            std::sync::Arc::unwrap_or_clone(frame.update)
            && message.contains("refused a move")
        {
            said = Some(message);
        }
    }
    let said = said.expect("the refusal is said on the service line");
    for clause in ["refused a move", "holds a wait", "tasks__wait"] {
        assert!(said.contains(clause), "the line owes {clause:?}: {said}");
    }
    assert_eq!(
        ws.tasks_for_project("proj")[0].status,
        TaskStatus::Pending,
        "the drop did not land",
    );
}

/// **A drag carries its place**: a move with a `place` lands the row at
/// the position the drop chose, and one without it leaves the queue
/// alone - the keyboard's lane step moves state only.
#[tokio::test]
async fn a_board_move_with_a_place_lands_the_row_there() {
    use forge_primitives::tasks::TaskStatus;
    let (_dir, ws, _rx) = board_workspace("/tmp/tp-board-place");
    let owner = SessionSlot::new("TestOrg", "proj", "w1");
    for id in ["a", "b", "c"] {
        ws.push_task(board_task(id, TaskStatus::Pending, Some(owner.clone())));
    }
    let order = || {
        let mut rows = ws.tasks_for_project("proj");
        rows.sort_by_key(|t| (t.rank.unwrap_or(i64::MAX), t.created_at));
        rows.iter().map(|t| t.id.as_str().to_owned()).collect::<Vec<_>>()
    };
    assert_eq!(order(), vec!["a", "b", "c"], "the push order is the queue");

    // A drop above `a`, coming from across the board: `c` lands first.
    ws.dispatch(Command::TaskMove {
        project: "proj".to_owned(),
        id: "c".to_owned(),
        to: TaskStatus::InProgress,
        place: Some(crate::protocol::RankMove::Before(Some("a".to_owned()))),
    })
    .expect("accepted");
    assert_eq!(order(), vec!["c", "a", "b"], "the drop IS the priority");

    // The control: a step carrying no place moves state only. It moves
    // the row in the MIDDLE, so a default that ranks it to either end
    // shows - a row already last would be blind to one.
    ws.dispatch(Command::TaskMove {
        project: "proj".to_owned(),
        id: "a".to_owned(),
        to: TaskStatus::InProgress,
        place: None,
    })
    .expect("accepted");
    assert_eq!(order(), vec!["c", "a", "b"], "a step without a place leaves the queue");
}

/// Every `ChatAppended` frame the stub's stream carries, each with the
/// seat it is addressed to.
fn told(rx: &mut mpsc::UnboundedReceiver<SeatUpdate>) -> Vec<(SessionSlot, String)> {
    drain_updates(rx)
        .into_iter()
        .filter_map(|update| match update {
            crate::protocol::SessionUpdate::ChatAppended { key, msg, .. } => {
                Some((key, format!("{msg:?}")))
            }
            _ => None,
        })
        .collect()
}

/// The single frame a dispatch drew, or a failure naming what arrived.
fn told_one(rx: &mut mpsc::UnboundedReceiver<SeatUpdate>) -> (SessionSlot, String) {
    let mut frames = told(rx);
    assert_eq!(frames.len(), 1, "exactly one frame: {frames:?}");
    frames.pop().expect("one frame")
}

/// **A board edit the user makes tells the row's live owner**, one line -
/// and the answer carries the user's own words, because the notice tells
/// the owner to resume and it should not have to go looking for what was
/// said. Forged, so the line draws the moment it lands. The owner is a
/// thread here and the project's orchestrator is just as live, so the frame's
/// seat is what pins the targeting.
#[tokio::test]
async fn a_board_edit_tells_the_rows_live_owner() {
    use forge_primitives::tasks::{TaskStatus, Waiting, WaitingKind};
    let (_dir, ws, mut rx) = board_workspace("/tmp/tp-board-owner-told");
    let owner = SessionSlot::new("TestOrg", "proj", "w1");
    let orchestrator = SessionSlot::new("TestOrg", "proj", "orchestrator");
    // Both registered (a conn each) so `seat_is_live` reads true: the
    // owner holds the rows, and the orchestrator is the seat a fallback would
    // reach for.
    let _owner_routed = install_fake_session_task(&ws, &owner);
    let _orchestrator_routed = install_fake_session_task(&ws, &orchestrator);
    let sample = |id: &str, status: TaskStatus| board_task(id, status, Some(owner.clone()));
    let question = || Waiting {
        kind: Some(WaitingKind::User),
        detail: None,
        question: None,
        on: Vec::new(),
        verification: false,
        parked: false,
        replan: false,
        since: None,
        raised_at: None,
        due: None,
        acknowledged_at: None,
        snoozed: None,
        expired_at: None,
    };

    // The wait, answered: the words ride the notice, and it goes to the
    // row's owner rather than to the live orchestrator.
    let mut waiting = sample("t-1", TaskStatus::Waiting);
    waiting.waiting_on = Some(question());
    ws.push_task(waiting);
    ws.dispatch(Command::TaskAnswer {
        project: "proj".to_owned(),
        id: "t-1".to_owned(),
        choice: None,
        text: Some("get going".to_owned()),
        disposition: None,
        lesson: None,
        words: String::new(),
    })
    .expect("app-level commands are accepted");
    let (key, text) = told_one(&mut rx);
    assert_eq!(key, owner, "the owner hears it, not the orchestrator");
    assert_board_notice(&text, "the user answered");
    assert!(text.contains("get going"), "the words ride the notice: {text}");
    assert!(text.contains("answered"), "and it says what happened: {text}");

    // An answer with no words says so rather than pointing at a detail
    // the empty append never filled.
    let mut quiet = sample("t-2", TaskStatus::Waiting);
    quiet.waiting_on = Some(question());
    ws.push_task(quiet);
    ws.dispatch(Command::TaskAnswer {
        project: "proj".to_owned(),
        id: "t-2".to_owned(),
        choice: None,
        text: Some(String::new()),
        disposition: None,
        lesson: None,
        words: String::new(),
    })
    .expect("accepted");
    let (key, text) = told_one(&mut rx);
    assert_eq!(key, owner, "the owner hears it, not the orchestrator");
    assert_board_notice(&text, "no words");
    assert!(text.contains("no words"), "an empty answer is said plainly: {text}");

    // A disposition answer names the disposition in the notice, not a
    // blank: the choice is the answer, and the owner reads it there.
    let mut disposed = sample("t-7", TaskStatus::Waiting);
    disposed.waiting_on = Some(question());
    ws.push_task(disposed);
    ws.dispatch(Command::TaskAnswer {
        project: "proj".to_owned(),
        id: "t-7".to_owned(),
        choice: None,
        text: None,
        disposition: Some("retry".to_owned()),
        lesson: None,
        words: String::new(),
    })
    .expect("accepted");
    let (key, text) = told_one(&mut rx);
    assert_eq!(key, owner, "the owner hears it, not the orchestrator");
    assert_board_notice(&text, "retry");
    assert!(text.contains("retry"), "the disposition rides the notice: {text}");

    // A send-back carries the words too.
    let mut sent = sample("t-3", TaskStatus::Waiting);
    sent.waiting_on = Some(Waiting { verification: true, ..question() });
    ws.push_task(sent);
    ws.dispatch(Command::TaskVerdict {
        project: "proj".to_owned(),
        id: "t-3".to_owned(),
        approve: false,
        words: Some("narrow it".to_owned()),
    })
    .expect("accepted");
    let (key, text) = told_one(&mut rx);
    assert_eq!(key, owner, "the owner hears it, not the orchestrator");
    assert_board_notice(&text, "narrow it");
    assert!(text.contains("narrow it"), "a send-back carries the words: {text}");
    assert!(text.contains("came back"), "and names what happened: {text}");

    // A send-back with no words at all says so, the same as the answer.
    let mut bare = sample("t-6", TaskStatus::Waiting);
    bare.waiting_on = Some(Waiting { verification: true, ..question() });
    ws.push_task(bare);
    ws.dispatch(Command::TaskVerdict {
        project: "proj".to_owned(),
        id: "t-6".to_owned(),
        approve: false,
        words: None,
    })
    .expect("accepted");
    let (key, text) = told_one(&mut rx);
    assert_eq!(key, owner, "the owner hears it, not the orchestrator");
    assert_board_notice(&text, "no words");
    assert!(text.contains("no words"), "an empty send-back is said plainly: {text}");

    // A re-order that lands the row where it started is not an edit: the
    // queue is unchanged and nobody is told.
    let mut queued = sample("t-4", TaskStatus::Pending);
    queued.rank = Some(0);
    ws.push_task(queued);
    ws.dispatch(Command::TaskRank {
        project: "proj".to_owned(),
        id: "t-4".to_owned(),
        to: crate::protocol::RankMove::Up,
    })
    .expect("accepted");
    assert!(told(&mut rx).is_empty(), "no change to the queue, no notice");

    // And a re-order that does move the row is told: the owner hears it.
    let beside = sample("t-5", TaskStatus::Pending);
    ws.push_task(beside);
    ws.dispatch(Command::TaskRank {
        project: "proj".to_owned(),
        id: "t-5".to_owned(),
        to: crate::protocol::RankMove::Up,
    })
    .expect("accepted");
    let (key, text) = told_one(&mut rx);
    assert_eq!(key, owner, "the owner hears it, not the orchestrator");
    assert_board_notice(&text, "re-ordered");
    assert!(text.contains("re-ordered"), "the owner hears the re-order: {text}");
}

/// A row with no owner, or a sleeping owner, tells nobody even though the
/// project's orchestrator is live: the notice goes to the row's owner,
/// and there is no fallback.
#[tokio::test]
async fn a_board_edit_on_an_ownerless_row_tells_nobody() {
    use forge_primitives::tasks::TaskStatus;
    for (label, owner, message) in [
        (
            "ownerless",
            None,
            "an ownerless row has nobody to tell, and the board is where the move shows",
        ),
        (
            "sleeping owner",
            Some(SessionSlot::new("TestOrg", "proj", "sleeper")),
            "a sleeping owner is told when it wakes, from the board",
        ),
    ] {
        let (_dir, ws, mut rx) = board_workspace("/tmp/tp-board-ownerless");
        // Live, so silence can only be the ownerless hold, never a missing
        // recipient.
        let orchestrator = SessionSlot::new("TestOrg", "proj", "orchestrator");
        let _orchestrator_routed = install_fake_session_task(&ws, &orchestrator);
        ws.push_task(board_task("t-1", TaskStatus::InProgress, owner));
        ws.dispatch(Command::TaskMove {
            project: "proj".to_owned(),
            id: "t-1".to_owned(),
            to: TaskStatus::Waiting,
            place: None,
        })
        .expect("accepted");
        assert!(told(&mut rx).is_empty(), "{label}: {message}");
    }
}

/// **A drag is told by the lane the row LANDED in, not the one it asked
/// for**: the verify gate turns a drag into `completed` on a verify=user
/// row into a wait, and `pending` reads as the board's own `backlog`.
#[tokio::test]
async fn a_board_move_is_told_by_its_landed_lane() {
    use forge_primitives::tasks::{TaskStatus, Verify};
    let (_dir, ws, mut rx) = board_workspace("/tmp/tp-board-landed-lane");
    let owner = SessionSlot::new("TestOrg", "proj", "w1");
    let _owner_routed = install_fake_session_task(&ws, &owner);
    let sample = |id: &str, verify: Option<Verify>| {
        let mut row = board_task(id, TaskStatus::InProgress, Some(owner.clone()));
        row.verify = verify;
        row
    };

    // Backlog is the board's word for `Pending`, and the notice wears it.
    ws.push_task(sample("t-1", None));
    ws.dispatch(Command::TaskMove {
        project: "proj".to_owned(),
        id: "t-1".to_owned(),
        to: TaskStatus::Pending,
        place: None,
    })
    .expect("accepted");
    let (key, text) = told_one(&mut rx);
    assert_eq!(key, owner);
    assert_board_notice(&text, "moved");
    assert!(text.contains("backlog"), "the lane's own word: {text}");
    assert!(!text.contains("pending"), "not the state's spelling: {text}");

    // The verify gate holds the user's own drag too: completed lands in
    // waiting, and the notice follows the row, not the drop.
    ws.push_task(sample("t-2", Some(Verify::User)));
    ws.dispatch(Command::TaskMove {
        project: "proj".to_owned(),
        id: "t-2".to_owned(),
        to: TaskStatus::Completed,
        place: None,
    })
    .expect("accepted");
    let (key, text) = told_one(&mut rx);
    assert_eq!(key, owner, "the notice goes to the row's owner");
    assert_board_notice(&text, "moved");
    assert!(text.contains("moved") && text.contains("waiting"), "the landed lane: {text}");
    assert!(!text.contains("completed"), "not the asked one: {text}");
}

/// **An assignment tells both ends of the hand-over** - the seat that
/// lost the row and the one that got it - and a re-assignment to the
/// same owner tells nobody, because nothing changed.
#[tokio::test]
async fn a_board_assignment_tells_both_ends() {
    use forge_primitives::tasks::TaskStatus;
    // The assign arm resolves the project through `config.projects`,
    // which the test overlay does not populate - so this stub carries a
    // real forge.toml.
    let (_dir, ws, mut rx) = board_workspace_with_forge_toml();
    let orchestrator = SessionSlot::new("TestOrg", "proj", "orchestrator");
    let thread = SessionSlot::new("TestOrg", "proj", "w1");
    let _orchestrator_routed = install_fake_session_task(&ws, &orchestrator);
    let _thread_routed = install_fake_session_task(&ws, &thread);
    ws.push_task(board_task("t-1", TaskStatus::InProgress, Some(orchestrator.clone())));
    ws.dispatch(Command::TaskAssign {
        project: "proj".to_owned(),
        id: "t-1".to_owned(),
        owner: Some("w1".to_owned()),
    })
    .expect("accepted");
    let mut frames = told(&mut rx).into_iter();
    let (first_key, first_text) = frames.next().expect("the seat that lost it is told");
    assert_eq!(first_key, orchestrator, "the one who lost the row hears first");
    assert_board_notice(&first_text, "took");
    assert!(first_text.contains("took"), "and hears what happened: {first_text}");
    let (second_key, second_text) = frames.next().expect("the seat that got it is told");
    assert_eq!(second_key, thread, "then the one who got it");
    assert_board_notice(&second_text, "gave");
    assert!(second_text.contains("gave"), "hearing what happened: {second_text}");
    assert!(frames.next().is_none(), "and exactly the two ends");

    // The same owner again: nothing changed, nobody is told.
    ws.dispatch(Command::TaskAssign {
        project: "proj".to_owned(),
        id: "t-1".to_owned(),
        owner: Some("w1".to_owned()),
    })
    .expect("accepted");
    assert!(told(&mut rx).is_empty(), "a re-assignment to the same owner is not an edit");
}

fn usage_workspace() -> (tempfile::TempDir, Arc<Workspace>) {
    let dir = tempdir().expect("tempdir");
    let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
    ws.install_db_for_test(crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"));
    (dir, ws)
}

#[test]
fn scan_usage_rolls_up_lifetime_and_dedups() {
    let (dir, ws) = usage_workspace();
    let slug_dir = dir.path().join("projects").join("-slug");
    std::fs::create_dir_all(&slug_dir).expect("mkdir");
    let rec = |id: &str, model: &str, out: u64| {
        format!(
            r#"{{"type":"assistant","timestamp":"2026-07-08T09:30:34.184Z","message":{{"id":"{id}","model":"{model}","usage":{{"output_tokens":{out}}}}}}}"#
        )
    };
    // "a" appears twice (a resume re-log) and must count once; "b"
    // lands on a second model in the same project.
    std::fs::write(
        slug_dir.join("s.jsonl"),
        [rec("a", "m", 10), rec("a", "m", 10), rec("b", "n", 5)].join("\n"),
    )
    .expect("write");

    let report = ws.scan_usage();
    assert_eq!(report.lifetime.total.output, 15, "duplicate id counted once");
    let m = report.lifetime.by_model.iter().find(|r| r.label == "m").expect("m row");
    assert_eq!(m.output, 10, "the re-logged duplicate is not double-counted");
    assert_eq!(report.lifetime.by_model.iter().find(|r| r.label == "n").expect("n row").output, 5,);
    assert_eq!(report.lifetime.by_project.len(), 1, "one project folds from one slug");
    assert_eq!(report.lifetime.by_project[0].output, 15);
}

#[test]
fn scan_usage_reuses_cached_summary_for_unchanged_file() {
    let (dir, ws) = usage_workspace();
    let slug_dir = dir.path().join("projects").join("-slug");
    std::fs::create_dir_all(&slug_dir).expect("mkdir");
    std::fs::write(
        slug_dir.join("s.jsonl"),
        r#"{"type":"assistant","timestamp":"2026-07-08T00:00:00Z","message":{"id":"a","model":"m","usage":{"output_tokens":10}}}"#,
    )
    .expect("write");

    // First scan parses and caches the file.
    let _ = ws.scan_usage();

    // Poison the cache under the exact key scan_usage uses, keeping
    // the file's real mtime/size so the reuse condition holds. A
    // second scan returning the poison proves it did not re-parse.
    let canonical = std::fs::canonicalize(dir.path().join("projects")).expect("canon");
    let file =
        forge_env::token_usage::usage_files(&canonical).into_iter().next().expect("one file");
    let meta = std::fs::metadata(&file).expect("meta");
    let mut days = std::collections::BTreeMap::new();
    days.insert(
        "2026-07-08".to_owned(),
        forge_env::token_usage::TokenCounts {
            output: 999,
            ..forge_env::token_usage::TokenCounts::default()
        },
    );
    let mut by_model_day = std::collections::BTreeMap::new();
    by_model_day.insert("POISON".to_owned(), days);
    ws.store_usage_summary(
        &file.to_string_lossy(),
        &forge_env::token_usage::FileUsageSummary {
            mtime: meta.modified().expect("mtime"),
            size: meta.len(),
            folded_project: "slug".to_owned(),
            project_resolved: true,
            by_model_day,
        },
    );

    let report = ws.scan_usage();
    assert!(
        report.lifetime.by_model.iter().any(|r| r.label == "POISON"),
        "an unchanged file reuses the cached summary instead of re-parsing",
    );
}

#[test]
fn scan_usage_reparses_a_changed_file() {
    let (dir, ws) = usage_workspace();
    let slug_dir = dir.path().join("projects").join("-slug");
    std::fs::create_dir_all(&slug_dir).expect("mkdir");
    let path = slug_dir.join("s.jsonl");
    let rec = |id: &str, out: u64| {
        format!(
            r#"{{"type":"assistant","timestamp":"2026-07-08T09:30:34.184Z","message":{{"id":"{id}","model":"m","usage":{{"output_tokens":{out}}}}}}}"#
        )
    };
    std::fs::write(&path, rec("a", 10)).expect("write");
    assert_eq!(ws.scan_usage().lifetime.total.output, 10);

    // Appending a record grows the file, so the cached summary's size
    // no longer matches and the file must be re-parsed - otherwise
    // "usage never updates" until a restart.
    std::fs::write(&path, [rec("a", 10), rec("b", 5)].join("\n")).expect("rewrite");
    assert_eq!(
        ws.scan_usage().lifetime.total.output,
        15,
        "a changed file is re-parsed, not served stale from the cache",
    );
}

#[test]
fn scan_usage_re_derives_only_an_unresolved_project_label() {
    let (dir, ws) = usage_workspace();
    let rec = r#"{"type":"assistant","timestamp":"2026-07-08T09:30:34.184Z","message":{"id":"a","model":"m","usage":{"output_tokens":10}}}"#;
    for slug in ["-guessed", "-settled"] {
        let slug_dir = dir.path().join("projects").join(slug);
        std::fs::create_dir_all(&slug_dir).expect("mkdir");
        std::fs::write(slug_dir.join("s.jsonl"), rec).expect("write");
    }
    let _ = ws.scan_usage();

    // Poison both cached labels, keeping each file's real mtime/size
    // so the reuse condition still holds. The unresolved row stands
    // for a label guessed while the repo was not checked out.
    let canonical = std::fs::canonicalize(dir.path().join("projects")).expect("canon");
    for file in forge_env::token_usage::usage_files(&canonical) {
        let mut summary = ws
            .load_usage_summary(&file.to_string_lossy())
            .expect("the first scan cached this file");
        let guessed = file.to_string_lossy().contains("-guessed");
        summary.folded_project = if guessed { "GUESS-POISON" } else { "SETTLED-POISON" }.to_owned();
        summary.project_resolved = !guessed;
        ws.store_usage_summary(&file.to_string_lossy(), &summary);
    }

    let labels: Vec<String> =
        ws.scan_usage().lifetime.by_project.into_iter().map(|row| row.label).collect();
    assert!(
        labels.iter().any(|l| l == "guessed") && !labels.iter().any(|l| l == "GUESS-POISON"),
        "a guessed label is re-derived on cache reuse, so it heals: {labels:?}",
    );
    assert!(
        labels.iter().any(|l| l == "SETTLED-POISON"),
        "a settled label is trusted from cache, not re-derived: {labels:?}",
    );
}

#[test]
fn pricing_is_fresh_only_within_the_daily_window() {
    let (_dir, ws) = usage_workspace();
    assert!(!ws.pricing_is_fresh(), "no cache is not fresh");
    ws.store_pricing(&crate::store::pricing::CachedPricing {
        fetched_at: std::time::SystemTime::now(),
        json: r#"{"m":{"input_cost_per_token":1,"output_cost_per_token":1}}"#.to_owned(),
    });
    assert!(ws.pricing_is_fresh(), "a just-now fetch is within the window");
    ws.store_pricing(&crate::store::pricing::CachedPricing {
        fetched_at: std::time::SystemTime::now() - std::time::Duration::from_secs(2 * 24 * 60 * 60),
        json: "{}".to_owned(),
    });
    assert!(!ws.pricing_is_fresh(), "a two-day-old fetch is stale and re-fetched");
}

// -- /model pricing cache ----------------------------------------

#[test]
fn store_fresh_pricing_keeps_a_good_cache_on_a_garbage_response() {
    let (_dir, ws) = usage_workspace();
    let good = r#"{"m":{"input_cost_per_token":0.001,"output_cost_per_token":0.002}}"#;
    assert!(ws.store_fresh_pricing(good.to_owned()), "a valid table stores");
    assert!(!ws.load_pricing().is_empty(), "the cache holds the priced model");
    // A garbage 200 parses empty and must NOT wipe the good cache.
    assert!(!ws.store_fresh_pricing("not json".to_owned()), "garbage is rejected");
    assert!(!ws.load_pricing().is_empty(), "the good cache survives the garbage response");
}

#[test]
fn project_name_for_path_resolves_by_cwd_and_degrades_cleanly() {
    let dir = tempdir().expect("tempdir");
    let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());

    let path = "/tmp/cron-project-path-proj";
    ws.seed_test_project("cronproj", path);

    // The escalation guard for the one-time Connected stamp: a clean
    // project-root cwd MUST resolve the name. If this ever returns
    // None the prefix logic itself is broken, not the input cwd.
    assert_eq!(
        ws.project_name_for_path(path).as_deref(),
        Some("cronproj"),
        "a clean project-root cwd resolves the project name",
    );
    assert_eq!(
        ws.project_name_for_path(&format!("{path}/.claude/worktrees/reviewer")).as_deref(),
        Some("cronproj"),
        "a worktree thread's cwd resolves to its parent project",
    );
    assert!(
        ws.project_name_for_path("/tmp/no-such-configured-project").is_none(),
        "a cwd mapping to no configured project resolves to no name",
    );
    assert!(ws.project_name_for_path("").is_none(), "a blank cwd resolves to no name");
}

/// Regression guard for symmetric matching: the project root exists
/// on disk under a symlinked ancestor (`link` -> `real`, so the root
/// canonicalizes to a different path) while the queried worktree
/// subdir does NOT exist. A per-side canonicalize would resolve the
/// root but leave the absent subdir lexical, so the two would stop
/// sharing a prefix and the tab's SCHEDULES / GOTIFY would go blank.
/// Lexical matching keeps both sides in the same form.
#[test]
#[cfg(unix)]
fn project_name_for_path_resolves_absent_worktree_under_symlinked_root() {
    let dir = tempdir().expect("tempdir");
    let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());

    std::fs::create_dir_all(dir.path().join("real").join("proj")).expect("create real root");
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(dir.path().join("real"), &link).expect("symlink");
    let root = link.join("proj");
    ws.seed_test_project("symproj", &root.to_string_lossy());

    let absent_worktree = root.join(".claude").join("worktrees").join("reviewer");
    assert_eq!(
        ws.project_name_for_path(&absent_worktree.to_string_lossy()).as_deref(),
        Some("symproj"),
        "an absent worktree subdir under a symlinked-ancestor root resolves to its parent",
    );
}

/// Buffer tracing output so the applied record can be read back.
#[derive(Clone, Default)]
struct LogCapture(Arc<Mutex<Vec<u8>>>);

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

/// A stuck one-shot is re-evaluated on every 60s tick, so its warning
/// has to be given once rather than once a minute for as long as the
/// directory is missing. The repeat is still recorded, at debug, under
/// the same `event_name`, so one filter still finds the whole story.
///
/// The clearing is the half that matters. The state holds only the
/// last pass's answer, so a cron that goes unwakeable AGAIN warns
/// again; a set that never cleared would leave a durable cron that IS
/// firing silent, which is the failure this family of changes exists
/// to remove.
///
/// Runs real fire passes under a log capture, which is why it sits
/// beside `LogCapture` rather than with the other cron tests.
#[test]
fn a_stuck_cron_warns_once_then_warns_again_after_it_clears() {
    use forge_primitives::cron::{CronEntry, CronId, CronKind};
    let (ws, _rx) = Workspace::testing_stub();
    let db_dir = tempdir().expect("db dir");
    ws.install_db_for_test(
        crate::store::Db::open(&db_dir.path().join("db.redb")).expect("open db"),
    );
    let project_dir = tempdir().expect("project dir");
    ws.seed_test_project("proj", &project_dir.path().to_string_lossy());
    let key = ws.project_key_for_name("proj").expect("seeded project");
    // A git thread whose worktree is not there, so the wave would skip
    // it and no fire can land.
    ws.record_thread_row(
        &key,
        "steward",
        "steward-uuid",
        "c",
        None,
        None,
        false,
        crate::threads::ThreadTree { is_git_repo: true, cwd: None },
        None,
    )
    .expect("seed the stranded row");

    // A whole minute, so the recurring's next `*/5` slot is at least a
    // minute later and the middle pass below cannot catch it.
    let t0 = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(600_000_000);
    for (id, kind) in
        [("once", CronKind::Once(t0)), ("again", CronKind::Recurring("*/5 * * * *".to_owned()))]
    {
        ws.push_cron(CronEntry {
            id: CronId::from(id),
            project_name: "proj".to_owned(),
            kind,
            prompt: "p".to_owned(),
            created_at: std::time::SystemTime::UNIX_EPOCH,
            description: None,
            last_fire: None,
            next_fire: t0,
            team_role: Some("steward".to_owned()),
            wake: true,
        });
    }

    let log_of = |capture: &LogCapture| String::from_utf8_lossy(&capture.0.lock()).into_owned();
    let warns = |capture: &LogCapture| -> usize {
        log_of(capture)
            .lines()
            .filter(|line| line.contains("cron_owner_cannot_be_woken") && line.contains("WARN"))
            .count()
    };
    let pass = |capture: &LogCapture, now: std::time::SystemTime| {
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .with_writer(capture.clone())
            .finish();
        tracing::subscriber::with_default(subscriber, || ws.fire_due_crons(now));
    };

    let first = LogCapture::default();
    pass(&first, t0);
    assert_eq!(
        warns(&first),
        2,
        "both crons are newly unwakeable, so both warn: {}",
        log_of(&first)
    );

    // Half a minute on: the one-shot is still stuck and still due, and
    // the recurring has advanced past this pass entirely.
    let second = LogCapture::default();
    pass(&second, t0 + std::time::Duration::from_secs(30));
    assert_eq!(
        warns(&second),
        0,
        "a cron that was already unwakeable last pass does not warn again: {}",
        log_of(&second),
    );
    assert!(
        log_of(&second).contains("cron_owner_cannot_be_woken"),
        "and it is still recorded, at debug, under the same event_name: {}",
        log_of(&second),
    );

    // A day on, the recurring is due again with its owner still
    // stranded: this time that is new again.
    let third = LogCapture::default();
    pass(&third, t0 + std::time::Duration::from_secs(86_400));
    assert_eq!(
        warns(&third),
        1,
        "a cron unwakeable again after a pass that did not see it must warn again - a \
             set that never cleared would leave a firing cron silent: {}",
        log_of(&third),
    );
}

/// The applied record names the keys a project contributed and must
/// never carry their values - it is always-on, so a widened field
/// writes tokens to disk on every spawn. Asserted on a DIRECT call:
/// the record is emitted in this crate before any subprocess, so
/// this needs no binary and no wait.
#[test]
fn the_applied_record_logs_key_names_and_never_a_value() {
    const SENTINEL: &str = "value-must-never-be-logged";
    let dir = tempdir().expect("tempdir");
    let root = dir.path().join("solo");
    fs::create_dir_all(&root).expect("root");
    let forge_dir = crate::config::ensure_forge_data_dir(dir.path()).expect("forge dir");
    fs::write(
        forge_dir.join("forge.toml"),
        format!(
            r#"
[[orgs]]
name = "Personal"
accounts = ["Stargate"]
[[orgs.projects]]
name = "solo"
path = "{root}"
env = {{ SOLO_TOKEN = "value-must-never-be-logged" }}
[[accounts]]
display_name = "Stargate"
token = "t"
models = ["claude-sonnet-5"]
provider = "anthropic"
"#,
            root = root.display()
        ),
    )
    .expect("write forge.toml");
    let config = crate::config::load_from_dir(dir.path()).expect("load config");
    let project = config.projects[0].clone();

    let capture = LogCapture::default();
    let subscriber = tracing_subscriber::fmt().with_writer(capture.clone()).finish();
    tracing::subscriber::with_default(subscriber, || {
        session_env_for(&project, &std::collections::HashMap::new());
    });
    let log = String::from_utf8_lossy(&capture.0.lock()).into_owned();

    assert!(log.contains("SOLO_TOKEN"), "the record names the key: {log}");
    assert!(!log.contains(SENTINEL), "and never its value: {log}");
}

/// Two projects at one path collide on the session-storage key, so
/// neither can be told apart: an ambiguous key resolves to NO project
/// rather than the first match's, which is what refuses the spawn rather
/// than handing it one twin's env and the other's pin. Second assertion
/// is the control: an unambiguous project still resolves, so the refusal
/// above is about the twins and not about the lookup being broken for
/// every key.
#[test]
fn an_ambiguous_storage_key_resolves_to_no_project() {
    let dir = tempdir().expect("tempdir");
    let shared = dir.path().join("shared");
    let solo = dir.path().join("solo");
    fs::create_dir_all(&shared).expect("shared");
    fs::create_dir_all(&solo).expect("solo");
    let forge_dir = crate::config::ensure_forge_data_dir(dir.path()).expect("forge dir");
    fs::write(
        forge_dir.join("forge.toml"),
        format!(
            r#"
[[orgs]]
name = "Personal"
accounts = ["Stargate"]
[[orgs.projects]]
name = "twin-a"
path = "{shared}"
env = {{ TWIN_TOKEN = "twin-a-secret" }}
[[orgs.projects]]
name = "twin-b"
path = "{shared}"
[[orgs.projects]]
name = "solo"
path = "{solo}"
env = {{ SOLO_TOKEN = "solo-secret" }}

[[accounts]]
display_name = "Stargate"
token = "t"
models = ["claude-sonnet-5"]
provider = "anthropic"
"#,
            shared = shared.display(),
            solo = solo.display()
        ),
    )
    .expect("write forge.toml");
    let config = crate::config::load_from_dir(dir.path()).expect("load config");
    let (ws, _rx) = Workspace::testing_stub_with_config(dir.path().to_owned(), config)
        .expect("the stub config's [[slack]] entries are well-formed");
    let key = |p: &std::path::Path| {
        ProjectKey::new(forge_userdata::catalog::scan::project_key_for_directory(Some(
            &p.to_string_lossy(),
        )))
    };

    assert!(
        ws.project_for_key(&key(&shared)).is_none(),
        "two projects sharing a storage key resolve to no project, not the first match",
    );
    assert_eq!(
        ws.project_for_key(&key(&solo)).map(|project| project.name),
        Some("solo".to_owned()),
        "an unambiguous key still resolves its project",
    );

    let ambiguous = SessionTarget::FreshInProject {
        slot: SessionSlot::thread("TestOrg", "no-such-project", "minted-twin-id"),
        cwd: None,
    };
    assert!(
        ws.project_for_target(&ambiguous).is_none(),
        "a slot naming no declared project resolves to none, which refuses the spawn",
    );

    let solo_target = SessionTarget::Named("solo".to_owned());
    assert_eq!(
        ws.project_for_target(&solo_target).map(|project| project.name),
        Some("solo".to_owned()),
        "an unambiguous project still resolves with nothing on disk yet",
    );
}

/// The case where cwd has nothing to read: a resume of a session
/// whose transcript is gone. The slot names the project, so the
/// project resolves from `forge.toml` with an empty catalog - there
/// is no transcript to carry it.
#[test]
fn a_resume_with_no_transcript_resolves_its_project() {
    let dir = tempdir().expect("tempdir");
    write_forge_toml(
        dir.path(),
        "Personal",
        &["Stargate"],
        "",
        &[("gone", "/tmp/gone", None)],
        &[("Stargate", "t", &["claude-sonnet-5"], "anthropic", None)],
    );
    let config = crate::config::load_from_dir(dir.path()).expect("load config");
    let (ws, _rx) = Workspace::testing_stub_with_config(dir.path().to_owned(), config)
        .expect("the stub config's [[slack]] entries are well-formed");
    assert!(ws.catalog.lock().is_empty(), "no transcript was ever scanned");
    let key = SessionSlot::orchestrator("Personal", "gone");

    assert_eq!(
        ws.project_for_target(&SessionTarget::Session(key)).map(|p| p.name),
        Some("gone".to_owned()),
        "the project resolves from the slot, with no transcript to read it from",
    );
}

/// A mock `claude` that reports the id the spawn was told to resume, so
/// a test can see which session the seat actually runs under. The
/// fixture always names `mock-session-001`; awk rewrites that on each
/// line and flushes, because a buffered init line would stall the
/// handshake instead of arriving.
fn id_preserving_mock(dir: &std::path::Path) -> String {
    use std::os::unix::fs::PermissionsExt;

    let fixture =
        concat!(env!("CARGO_MANIFEST_DIR"), "/../forge-sdk/tests/fixtures/mock_claude.sh");
    let path = dir.join("mock_claude_id.sh");
    fs::write(
        &path,
        format!(
            r#"#!/bin/sh
id=""
prev=""
for arg in "$@"; do
  if [ "$prev" = "--resume" ] || [ "$prev" = "--session-id" ]; then
    id="$arg"
  fi
  prev="$arg"
done
if [ -z "$id" ]; then id="mock-session-001"; fi
"{fixture}" "$@" | awk -v id="$id" '{{ gsub("mock-session-001", id); print; fflush() }}'
"#
        ),
    )
    .expect("write the id-preserving mock");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod the mock");
    path.to_string_lossy().into_owned()
}

/// A mock `claude` that refuses the id written in `marker` (both
/// `--resume` and `--session-id`) and starts normally under any other:
/// the bridge's fallback to a fresh id, which connects under an id the
/// window never named. The test writes the id the spawn was told into
/// the marker after the window opens, before the bridge attempts the
/// resume. Like the real CLI, it re-fires `system/init` after every turn,
/// which is the frame that tells the seat its lifecycle capability.
fn refuses_one_id_mock(dir: &std::path::Path) -> (String, std::path::PathBuf) {
    use std::os::unix::fs::PermissionsExt;

    let fixture =
        concat!(env!("CARGO_MANIFEST_DIR"), "/../forge-sdk/tests/fixtures/mock_claude.sh");
    let marker = dir.join("refused-session-id");
    let reinit = dir.join("reinit.py");
    fs::write(
        &reinit,
        r#"import json, sys
sid = sys.argv[1]
for line in sys.stdin:
    sys.stdout.write(line.replace("mock-session-001", sid))
    sys.stdout.flush()
    if '"type":"result"' in line:
        sys.stdout.write(json.dumps({
            "type": "system", "subtype": "init", "session_id": sid, "cwd": "/tmp",
            "tools": [], "mcp_servers": [], "model": "claude-opus-4-5",
            "permissionMode": "default", "apiKeySource": "ANTHROPIC_API_KEY",
        }) + "\n")
        sys.stdout.flush()
"#,
    )
    .expect("write the re-init filter");
    let path = dir.join("mock_claude_refuses.sh");
    fs::write(
        &path,
        format!(
            r#"#!/bin/sh
refuse=$(cat "{marker}" 2>/dev/null || true)
want=""
prev=""
for arg in "$@"; do
  if [ "$prev" = "--resume" ] || [ "$prev" = "--session-id" ]; then
    want="$arg"
  fi
  prev="$arg"
done
if [ -n "$refuse" ] && [ "$want" = "$refuse" ]; then
  exit 1
fi
if [ -z "$want" ]; then
  want="mock-session-001"
fi
"{fixture}" "$@" | python3 "{reinit}" "$want"
"#,
            marker = marker.display(),
            reinit = reinit.display(),
        ),
    )
    .expect("write the refuses-one-id mock");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755))
        .expect("chmod the refuses-one-id mock");
    (path.to_string_lossy().into_owned(), marker)
}

/// A workspace whose orchestrator slot has no task, a ready account and a
/// mock CLI that reports the resumed id.
fn resume_workspace(dir: &std::path::Path, project: &std::path::Path) -> Arc<Workspace> {
    let path = project.display().to_string();
    write_forge_toml(
        dir,
        "Default",
        &["Stargate"],
        "",
        &[("forge", &path, Some("claude-sonnet-5"))],
        &[("Stargate", "t", &["claude-sonnet-5"], "anthropic", None)],
    );
    let workspace = Arc::new(Workspace::new_for_test(dir.to_owned()).expect("workspace"));
    workspace.install_db_for_test(crate::store::Db::open(&dir.join("db.redb")).expect("open db"));
    workspace.seed_test_ready_account("Stargate");
    workspace.seed_test_gateway_ready(true);
    workspace
}

/// **A `/resume` on a slot whose task has exited must start the seat.**
/// The task leaves with its child, so the forge command lands with no
/// sender; answering `UnknownSession` is the defect the handoff's
/// recovery promises against. The orchestrator goes through the project wake.
#[tokio::test]
async fn a_resume_with_no_task_starts_the_orchestrator_on_the_named_id() {
    let dir = tempdir().expect("tempdir");
    let project = tempdir().expect("project");
    let workspace = resume_workspace(dir.path(), project.path());
    forge_agent::set_test_sdk_binary(Some(id_preserving_mock(dir.path())));
    let mut updates = workspace.subscribe_mirror();
    let key = SessionSlot::orchestrator("Default", "forge");
    let known = "11111111-2222-3333-4444-555555555555";

    let sent = workspace.dispatch_from_view(Command::Prompt {
        key: key.clone(),
        text: format!("/resume {known}"),
        attachments: Vec::new(),
    });
    assert!(sent.is_ok(), "the resume is taken rather than refused: {sent:?}");
    // **The lead's resume opens the window too.** The wake starts the
    // seat asynchronously, so at this point the successor has not
    // connected and a delivery must already be held for it (#3190).
    assert!(workspace.window_in_progress(&key), "the lead's resume opens the window");

    let connected = tokio::time::timeout(Duration::from_secs(30), async {
        while let Some(seat) = updates.recv().await {
            if let SessionUpdate::Connected { key: seen, session_id, .. } = &*seat.update
                && *seen == key
            {
                return session_id.to_string();
            }
            if let SessionUpdate::ConnectionFailed { key: seen, message, .. } = &*seat.update
                && *seen == key
            {
                panic!("the resume's start failed: {message}");
            }
        }
        panic!("the update stream closed before the resumed seat connected");
    })
    .await
    .expect("the task-less resume reaches Connected");
    assert_eq!(connected, known, "the seat runs under the id that was named");
    let domain = workspace.domain_session_for(&key).expect("the task registered its domain");
    assert_eq!(
        domain.lock().session_id.as_ref().map(std::string::ToString::to_string),
        Some(known.to_owned()),
        "and the domain is the resumed occupant",
    );
    let stored = {
        let db = workspace.db.lock();
        let db = db.as_ref().expect("db");
        crate::store::sessions::get(db, "Default", "forge", "orchestrator")
            .expect("read")
            .and_then(|row| row.session_id)
    };
    assert_eq!(stored.as_deref(), Some(known), "and the row names it for the next boot");
    forge_agent::set_test_sdk_binary(None);
}

/// A capture of every tracing record emitted while `emit` runs, as
/// `name=value` field strings: a log site's event name and fields are
/// what an operator reads, so they are pinned like any other output.
mod log_capture {
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct Caught(Arc<Mutex<Vec<String>>>);

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Caught {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _ctx: tracing_subscriber::layer::Context<'_, S>,
        ) {
            struct Fields(String);
            impl tracing::field::Visit for Fields {
                fn record_debug(
                    &mut self,
                    field: &tracing::field::Field,
                    value: &dyn std::fmt::Debug,
                ) {
                    if !self.0.is_empty() {
                        self.0.push(' ');
                    }
                    let _ =
                        std::fmt::write(&mut self.0, format_args!("{}={value:?}", field.name()));
                }
            }
            let mut fields = Fields(String::new());
            event.record(&mut fields);
            self.0.lock().expect("capture").push(fields.0);
        }
    }

    pub(super) fn logged(emit: impl FnOnce()) -> Vec<String> {
        use tracing_subscriber::layer::SubscriberExt;

        let caught = Caught::default();
        let subscriber = tracing_subscriber::Registry::default().with(caught.clone());
        let _guard = tracing::subscriber::set_default(subscriber);
        emit();
        caught.0.lock().expect("capture").clone()
    }
}

/// **The replacement window's log sites name their event and fields.**
/// The log is how a stuck window is diagnosed, so the event names and the
/// seat, attempt, kind, held and via fields are pinned (#3225, RT2).
#[test]
fn the_replacement_window_sites_name_their_event_and_fields() {
    let (workspace, _rx) = crate::Workspace::testing_stub();
    let slot = SessionSlot::orchestrator("Busytools", "forge");

    let events = log_capture::logged(|| {
        let opened = workspace
            .open_replacement(&slot, crate::handoff::WindowKind::Respawn)
            .expect("the seat is free");
        assert!(workspace.set_successor(&slot, opened, "the-successor"));
        let _ = workspace.close_window(&slot, opened, "start_failed");
        let attempt = workspace.begin_respawn(&slot, "next-id").expect("the seat is free");
        assert_eq!(
            workspace.adopt_window(&slot, "next-id"),
            Some(attempt),
            "premise: the spawn adopts its own window",
        );
        let _ = workspace.close_successor(&slot, attempt, "next-id");
        // A window that fails while holding a prompt draws the released
        // holds warning.
        // A task-less start's window, unadopted so the start-failed
        // settle below is the one that closes it.
        let failed = workspace
            .open_replacement(&slot, crate::handoff::WindowKind::Respawn)
            .expect("the seat is free");
        assert!(workspace.set_successor(&slot, failed, "a-successor"));
        workspace
            .dispatch_workspace_prompt_claiming(
                &slot,
                "a slack delivery".to_owned(),
                PromptSource::Slack,
                "slack-1",
                None,
            )
            .expect("the window holds it");
        workspace.settle_unstarted_window(
            &slot,
            failed,
            "the resume failed before this prompt could run",
        );
    });

    let has = |name: &str, fields: &[&str]| {
        events.iter().any(|event| {
            event.contains(&format!("event_name={name:?}"))
                && fields.iter().all(|field| event.contains(field))
        })
    };
    assert!(
        has(
            "replacement_window_opened",
            &["slot=Busytools/forge/orchestrator", "attempt=", "kind=Respawn"],
        ),
        "the open site: {events:?}",
    );
    assert!(
        has("replacement_window_successor", &["successor=the-successor", "attempt="]),
        "the successor site: {events:?}",
    );
    assert!(
        has(
            "replacement_window_closed",
            &["via=\"start_failed\"", "held=0", "kind=Respawn", "attempt="],
        ),
        "the close site: {events:?}",
    );
    assert!(
        has(
            "replacement_window_closed",
            &["via=\"successor_connect\"", "successor=next-id", "held=0"],
        ),
        "the successor close: {events:?}",
    );
    assert!(
        has("replacement_window_closed", &["via=\"start_failed\"", "held=1"]),
        "a close with held prompts names the count: {events:?}",
    );
    assert!(
        has(
            "replacement_start_failed_holds_released",
            &[
                "slot=Busytools/forge/orchestrator",
                "released=1",
                "reason=the resume failed before this prompt could run",
            ],
        ),
        "the failed start warn: {events:?}",
    );
}

/// **The whole task-less replacement, driven for real.** A `/new` on a
/// seat with no task opens the window, its spawn adopts it under the id
/// the spawn was told, a CLI that falls back to a different id still
/// closes it on the first connect, and what the window held drains into
/// the successor and settles (#3225, RT1). The production adoption at
/// `get_agent_handle_at_key` is exercised here, not hand-installed.
#[tokio::test]
async fn a_taskless_replacement_adopts_its_window_through_a_fallback_connect() {
    let dir = tempdir().expect("tempdir");
    let project = tempdir().expect("project");
    let workspace = resume_workspace(dir.path(), project.path());
    let (mock, marker) = refuses_one_id_mock(dir.path());
    forge_agent::set_test_sdk_binary(Some(mock));
    let mut updates = workspace.subscribe_mirror();
    let key = SessionSlot::orchestrator("Default", "forge");

    // The task-less `/new` names no id, so the workspace mints its
    // successor and opens the window before the spawn starts.
    let started = workspace.dispatch_from_view(Command::Prompt {
        key: key.clone(),
        text: "/new".to_owned(),
        attachments: Vec::new(),
    });
    assert!(started.is_ok(), "the /new is taken: {started:?}");
    assert!(workspace.window_in_progress(&key), "the /new opens the window");

    // The spawn's intended id, recorded on the row before it starts; the
    // mock refuses it, so the bridge falls back to a fresh one.
    let intended = {
        let guard = workspace.db.lock();
        let db = guard.as_ref().expect("db");
        crate::store::sessions::get(db, "Default", "forge", "orchestrator")
            .expect("read")
            .and_then(|row| row.session_id)
            .expect("the /new recorded the successor it starts under")
    };
    fs::write(&marker, &intended).expect("arm the refused id");

    // A delivery lands while the window is open: the window holds it.
    let message = slack_message_for("hello");
    let (claimed, _) = workspace.slack.slack_delivery_claim("forge", None, vec![message.clone()]);
    let disposition = workspace
        .dispatch_workspace_prompt_claiming(
            &key,
            "a slack delivery".to_owned(),
            PromptSource::Slack,
            "slack-1",
            Some(crate::handoff::SlackHeldDelivery {
                project: "forge".to_owned(),
                team_role: None,
                messages: claimed,
                thread_stamp: crate::handoff::ThreadStamp::recording(),
            }),
        )
        .expect("a held prompt is an accepted prompt");
    assert_eq!(
        disposition,
        crate::workspace::PromptDisposition::Held,
        "the window holds the delivery",
    );

    // The resume and the same-id create are both refused; the bridge
    // comes up under a fresh id the window never named.
    let connected = tokio::time::timeout(Duration::from_secs(30), async {
        while let Some(seat) = updates.recv().await {
            if let SessionUpdate::Connected { key: seen, session_id, .. } = &*seat.update
                && *seen == key
            {
                return session_id.to_string();
            }
            if let SessionUpdate::ConnectionFailed { key: seen, message, .. } = &*seat.update
                && *seen == key
            {
                panic!("the replacement's start failed: {message}");
            }
        }
        panic!("the update stream closed before the seat connected");
    })
    .await
    .expect("the task-less replacement reaches Connected");
    assert_ne!(connected, intended, "the bridge fell back to a fresh id");
    assert!(
        !workspace.window_in_progress(&key),
        "the spawn's intended id adopted the window, and its first connect closed it",
    );

    // The hold drains into the successor: its carry is recorded, sent,
    // and settles sent.
    tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(seat) = updates.recv().await {
            if let SessionUpdate::PromptLifecycle { uuid, state, .. } = &*seat.update
                && uuid == "slack-1"
                && matches!(state, crate::protocol::PromptState::Sent)
            {
                return;
            }
        }
        panic!("the update stream closed before the delivery settled");
    })
    .await
    .expect("the delivery the window held ran on the successor");
    forge_agent::set_test_sdk_binary(None);
}

/// **A second `/resume` while a task-less window is open is answered,
/// not started**: the caller hears `ReplacementInFlight` rather than a
/// second successor for the one seat (#3225, RT1).
#[tokio::test]
async fn a_second_resume_on_a_taskless_window_answers_replacement_in_flight() {
    let dir = tempdir().expect("tempdir");
    let project = tempdir().expect("project");
    let workspace = resume_workspace(dir.path(), project.path());
    let key = SessionSlot::orchestrator("Default", "forge");
    // The task-less replacement's window, open on a seat with no task.
    workspace.begin_respawn(&key, "the-first-successor").expect("the seat is free");

    let second = workspace.dispatch_from_view(Command::Prompt {
        key: key.clone(),
        text: "/resume 22222222-3333-4444-5555-666666666666".to_owned(),
        attachments: Vec::new(),
    });
    assert!(
        matches!(second, Err(crate::DispatchError::ReplacementInFlight(_))),
        "the caller hears the replacement is in flight: {second:?}",
    );
}

/// **A named task-less replacement whose spawn loses the cold-spawn race
/// still ends its window.** The window is opened by `start_without_task`
/// ([`super`]'s `open_replacement` and `set_successor`), so it is
/// unadopted until a spawn adopts it; the loser fast-paths to the
/// winner's task-bound handle without adopting, and a settler ends the
/// unadopted window so its held prompts and claims are not stranded for
/// ever (rule B's settlement corollary, #3225 P1). A *running* task's
/// window is owned at open and a loser's settler leaves it alone, which
/// `a_live_tasks_respawn_window_is_not_takeable_by_a_settler` pins. The
/// concurrent-winner branch in `get_agent_handle_at_key` stays
/// race-only - no single-threaded test reaches it - so this drives the
/// fast path; the interleaving where the winner adopts first is driven
/// by `a_losers_settle_leaves_an_adopted_window_to_its_winner`.
#[tokio::test]
async fn a_named_replacement_that_loses_the_spawn_race_settles_its_window() {
    let dir = tempdir().expect("tempdir");
    let (workspace, _rx) = crate::Workspace::testing_stub_with_config_dir(dir.path().to_path_buf());
    workspace
        .install_db_for_test(crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"));
    workspace.seed_test_project("forge", "/tmp/lost-race");
    let view = workspace.list_projects().into_iter().find(|v| v.name == "forge").expect("seeded");
    let slot = SessionSlot::orchestrator(&view.org, &view.name);
    // A live task already consumes the seat: the winner of the race.
    let (handle, _agent_rx) = crate::Workspace::testing_stub_handle();
    workspace.pool.lock().insert(
        slot.clone(),
        crate::workspace::PooledAgent {
            handle: Arc::new(handle),
            account: forge_gateway::AccountKey("acct-a".to_owned()),
            permission_mode: None,
            registration: None,
            session_id: "winner-id".to_owned(),
        },
    );
    let _teardown = workspace.mint_session_teardown(&slot).expect("a task consumes the seat");

    // The named replacement a task-less start opens: its id recorded, its
    // window open (and unadopted until a spawn adopts it), a delivery
    // held behind it.
    let named = "the-named-successor";
    workspace.note_running_session_id(&slot, named);
    let attempt = workspace
        .open_replacement(&slot, crate::handoff::WindowKind::Respawn)
        .expect("the seat is free");
    assert!(workspace.set_successor(&slot, attempt, named), "the window names its successor");
    let message = slack_message_for("hello");
    let (claimed, _) = workspace.slack.slack_delivery_claim("forge", None, vec![message.clone()]);
    let disposition = workspace
        .dispatch_workspace_prompt_claiming(
            &slot,
            "a slack delivery".to_owned(),
            PromptSource::Slack,
            "slack-1",
            Some(crate::handoff::SlackHeldDelivery {
                project: "forge".to_owned(),
                team_role: None,
                messages: claimed,
                thread_stamp: crate::handoff::ThreadStamp::recording(),
            }),
        )
        .expect("the window holds it");
    assert_eq!(
        disposition,
        crate::workspace::PromptDisposition::Held,
        "the window holds the delivery",
    );

    // The named spawn runs and loses: the fast path hands back the
    // winner's handle.
    let outcome = workspace.get_agent_handle_at_key(
        SessionTarget::Session(slot.clone()),
        forge_agent::client::SessionLaunchSettings::default(),
        None,
        &crate::protocol::SpawnRole::Orchestrator,
        true,
        SpawnFreshness::Inferred,
    );
    assert!(outcome.is_ok(), "the losing spawn answers the winner's handle");
    assert!(!workspace.window_in_progress(&slot), "the window settles with the loss");
    let (pending, held) =
        workspace.slack.slack_delivery_claim("forge", None, vec![message.clone()]);
    assert_eq!(pending.len(), 1, "the held claim goes back to its sweep");
    assert!(held.is_empty(), "and is not left in flight");
    // The seat is free again: a later replacement is admitted rather
    // than refused by a stranded window.
    let later = workspace.begin_respawn(&slot, "a-later-successor").expect("not refused");
    let _ = workspace.close_owned_window(&slot, later, "test");
}

/// **A running task's respawn window is owned from the moment it opens,
/// so a settler cannot take it.** `begin_respawn` is the live task's
/// path, and the window it installs names its successor and carries the
/// owner marker in one lock acquisition. A heal or a losing spawn that
/// reaches `settle_window_named_for` therefore finds an adopted window
/// and leaves it - with its held deliveries - for the task that opened
/// it. Before the owner was marked at open, the settler took the window
/// and settled its holds out from under the successor on its way
/// (#3225, A).
#[test]
fn a_live_tasks_respawn_window_is_not_takeable_by_a_settler() {
    let (workspace, _rx) = crate::Workspace::testing_stub();
    let slot = SessionSlot::orchestrator("TestOrg", "forge");
    let attempt = workspace.begin_respawn(&slot, "the-successor").expect("the seat is free");
    workspace
        .dispatch_workspace_prompt_under(
            &slot,
            "held for the successor".to_owned(),
            PromptSource::You,
            "held-1",
        )
        .expect("the window holds it");

    // The heal/spawn path's settler reaches a window the running task
    // owns.
    workspace.settle_window_named_for(&slot, "the-successor");

    assert!(workspace.window_in_progress(&slot), "the live task's window survives a settler");
    let closed = workspace
        .close_owned_window(&slot, attempt, "successor_connect")
        .expect("the owner's own close still has the window");
    assert_eq!(
        closed.held.iter().map(|prompt| prompt.uuid.as_str()).collect::<Vec<_>>(),
        vec!["held-1"],
        "and its hold was never settled out from under the successor",
    );
}

/// **A handoff build's window is owned from the moment it opens, before
/// its successor is minted.** The opener acts for the running task, so a
/// concurrent spawn naming the successor between the open and the
/// connect cannot settle the live handoff's window or strand its holds
/// (#3225, delta 1).
#[test]
fn a_handoff_opened_for_a_running_task_is_not_takeable_by_a_settler() {
    let (workspace, _rx) = crate::Workspace::testing_stub();
    let slot = SessionSlot::orchestrator("TestOrg", "forge");
    let attempt = workspace
        .open_replacement_for_task(&slot, crate::handoff::WindowKind::Handoff)
        .expect("the seat is free");
    assert!(workspace.set_successor(&slot, attempt, "the-successor"));
    workspace
        .dispatch_workspace_prompt_under(
            &slot,
            "held for the successor".to_owned(),
            PromptSource::You,
            "held-1",
        )
        .expect("the window holds it");

    workspace.settle_window_named_for(&slot, "the-successor");

    assert!(workspace.window_in_progress(&slot), "the live handoff's window survives a settler");
    let closed = workspace
        .close_owned_window(&slot, attempt, "successor_connect")
        .expect("the handoff's own close still has it");
    assert_eq!(
        closed.held.iter().map(|p| p.uuid.as_str()).collect::<Vec<_>>(),
        vec!["held-1"],
        "its hold was never settled out from under the successor",
    );
}

/// **A spawn that does not adopt leaves the task's window marker.** An
/// unconditional write of the adoption result erased the closing key of
/// a running task's window whenever a spawn naming a different successor
/// reached the seat, leaving that window unclosable: every later
/// replacement refused with one in flight and its holds never settled
/// (#3225, delta 3).
#[test]
fn a_spawn_that_does_not_adopt_leaves_the_tasks_window_marker() {
    let (workspace, _rx) = crate::Workspace::testing_stub();
    let slot = SessionSlot::orchestrator("TestOrg", "forge");
    let window = workspace
        .open_replacement(&slot, crate::handoff::WindowKind::Respawn)
        .expect("the seat is free");
    assert!(workspace.set_successor(&slot, window, "the-intended"));
    // The closing key the running task already holds.
    let other_slot = SessionSlot::thread("TestOrg", "forge", "another");
    let other = workspace
        .open_replacement(&other_slot, crate::handoff::WindowKind::Respawn)
        .expect("the other seat is free");
    let domain = workspace.register_domain_session(slot.clone(), None);
    domain.lock().adopted_attempt = Some(other);

    // A spawn whose intended id differs does not adopt this window.
    workspace.record_adoption(&slot, "another-spawns-id", &domain);
    assert_eq!(
        domain.lock().adopted_attempt,
        Some(other),
        "the running task keeps its closing key",
    );

    // The spawn the window names adopts and takes the key.
    workspace.record_adoption(&slot, "the-intended", &domain);
    assert_eq!(domain.lock().adopted_attempt, Some(window), "and the window's own spawn owns it");
}

/// **A real spawn that does not adopt leaves the running task's marker.**
/// This drives the production adoption site in `get_agent_handle_at_key`
/// with a store id that differs from the window's, so a reversion to the
/// unconditional write fails here even though the helper test still
/// passes (#3225, T1).
#[tokio::test]
async fn a_real_spawn_that_does_not_adopt_leaves_the_tasks_window_marker() {
    let dir = tempdir().expect("tempdir");
    let project = tempdir().expect("project");
    let workspace = resume_workspace(dir.path(), project.path());
    forge_agent::set_test_sdk_binary(Some(id_preserving_mock(dir.path())));
    let key = SessionSlot::orchestrator("Default", "forge");
    // The running task's window names one successor; the store names
    // another, so the spawn that starts for the seat is a different
    // replacement and does not adopt it.
    let window = workspace
        .open_replacement(&key, crate::handoff::WindowKind::Respawn)
        .expect("the seat is free");
    assert!(workspace.set_successor(&key, window, "the-intended"));
    workspace.note_running_session_id(&key, "another-spawns-id");
    // The closing key the running task already holds.
    let other_slot = SessionSlot::thread("Default", "forge", "another");
    let marker = workspace
        .open_replacement(&other_slot, crate::handoff::WindowKind::Respawn)
        .expect("the other seat is free");
    let domain = workspace.register_domain_session(key.clone(), None);
    domain.lock().adopted_attempt = Some(marker);

    let outcome = workspace.get_agent_handle_at_key(
        SessionTarget::Session(key.clone()),
        forge_agent::client::SessionLaunchSettings::default(),
        None,
        &crate::protocol::SpawnRole::Orchestrator,
        true,
        SpawnFreshness::Inferred,
    );

    assert!(outcome.is_ok(), "the spawn starts");
    assert_eq!(
        domain.lock().adopted_attempt,
        Some(marker),
        "a spawn that did not adopt the window leaves the task's closing key",
    );
    forge_agent::set_test_sdk_binary(None);
}

/// **A spawn naming a different successor does not take the window.**
/// `take_unadopted_window_named` is keyed by the intended id as well as
/// the unadopted marker, so a spawn whose own successor differs cannot
/// settle a window another replacement opened (#3225, M2).
#[test]
fn take_unadopted_refuses_a_successor_mismatch() {
    let (workspace, _rx) = crate::Workspace::testing_stub();
    let slot = SessionSlot::orchestrator("TestOrg", "forge");
    let attempt = workspace
        .open_replacement(&slot, crate::handoff::WindowKind::Respawn)
        .expect("the seat is free");
    assert!(workspace.set_successor(&slot, attempt, "the-intended"));

    assert!(
        workspace.take_unadopted_window_named(&slot, "another-spawns-id").is_none(),
        "a different intended id takes nothing",
    );
    assert!(workspace.window_in_progress(&slot), "and the window is left alone");

    let closed = workspace
        .take_unadopted_window_named(&slot, "the-intended")
        .expect("the window's own successor takes it");
    assert!(!workspace.window_in_progress(&slot), "and the take closes it");
    assert!(closed.held.is_empty(), "with nothing held");
}

/// **A successor's close is scoped to the attempt that opened the
/// window.** A later replacement's window is untouched by a stale
/// attempt's connect, and a connect naming another occupant closes
/// nothing (#3225, M2).
#[test]
fn a_stale_attempt_cannot_close_a_successor_window() {
    let (workspace, _rx) = crate::Workspace::testing_stub();
    let slot = SessionSlot::orchestrator("TestOrg", "forge");
    let first = workspace.begin_respawn(&slot, "first-id").expect("the seat is free");
    let _ = workspace.close_owned_window(&slot, first, "test");
    let second = workspace.begin_respawn(&slot, "second-id").expect("the seat is free");

    assert!(
        workspace.close_successor(&slot, first, "second-id").is_none(),
        "an earlier attempt's connect closes no later window",
    );
    assert!(workspace.attempt_is_current(&slot, second), "the later window survives");

    assert!(
        workspace.close_successor(&slot, second, "another-id").is_none(),
        "a connect naming another occupant closes nothing",
    );
    assert!(workspace.attempt_is_current(&slot, second));

    let closed = workspace.close_successor(&slot, second, "second-id").expect("its own successor");
    assert_eq!(closed.kind, crate::handoff::WindowKind::Respawn);
    assert!(!workspace.window_in_progress(&slot));
}

/// **A `/resume` on a seat with no live task opens the replacement window
/// before it starts.** There is no `SessionTask` to open one, and the
/// first connect the resume starts is the successor's: a delivery landing
/// in between is held for that connect instead of being routed into a
/// task that is not there while the delivery's claim is in flight
/// (#3190).
#[test]
fn a_taskless_resume_opens_the_window_before_it_starts() {
    let dir = tempdir().expect("tempdir");
    let project = tempdir().expect("project");
    let workspace = resume_workspace(dir.path(), project.path());
    let project_key = workspace.project_key_for_name("forge").expect("project");
    let named = "22222222-3333-4444-5555-666666666666";
    workspace
        .record_thread_row(
            &project_key,
            "labourer",
            named,
            "the stored charter",
            None,
            None,
            true,
            crate::threads::ThreadTree {
                is_git_repo: false,
                cwd: Some(project.path().to_string_lossy().into_owned()),
            },
            None,
        )
        .expect("seed the thread row");
    workspace.enable_test_dispatch_intercept();
    let key = SessionSlot::thread("Default", "forge", "labourer");

    workspace
        .resume_without_task(&key, named, SessionLaunchSettings::default())
        .expect("the resume is accepted");

    assert!(workspace.window_in_progress(&key), "the window opens with the resume");
    assert!(!workspace.swap_in_progress(&key), "as a respawn, not a handoff");
    let disposition = workspace
        .dispatch_workspace_prompt_under(
            &key,
            "a slack delivery".to_owned(),
            PromptSource::Slack,
            "slack-1",
        )
        .expect("a held prompt is an accepted prompt");
    assert_eq!(
        disposition,
        PromptDisposition::Held,
        "a delivery in the pre-connect window waits for the successor",
    );
}

/// A workspace whose orchestrator can actually spawn, over a mock CLI that
/// reports the id it was told to resume, with the kick dispatcher
/// running so a stamped note would reach the stream.
fn boot_orchestrator_workspace(dir: &std::path::Path, project: &std::path::Path) -> Arc<Workspace> {
    let workspace = resume_workspace(dir, project);
    forge_agent::set_test_sdk_binary(Some(id_preserving_mock(dir)));
    workspace.start_kick_dispatcher();
    workspace
}

/// Dispatch a `SpawnProject` for the fixture's orchestrator with the launch
/// settings a caller states. The boot wave passes the restart note for
/// a seat it read as working; a parked seat and every other wake pass
/// `None`.
fn spawn_orchestrator(workspace: &Arc<Workspace>, force_new: bool, resume_kick: Option<String>) {
    let spawned = workspace.dispatch(Command::SpawnProject {
        project_name: "forge".to_owned(),
        launch_settings: SessionLaunchSettings { force_new, resume_kick, ..Default::default() },
    });
    assert!(spawned.is_ok(), "the spawn is taken: {spawned:?}");
}

/// Whether `update` is a user turn carrying the restart note on `key`.
fn is_restart_note(update: &SessionUpdate, key: &SessionSlot) -> bool {
    if let SessionUpdate::ChatAppended { key: seen, msg: Message::User { message, .. }, .. } =
        update
        && seen == key
    {
        matches!(
            message.content.first(),
            Some(forge_primitives::ContentBlock::Text { text, .. }) if text == ORCHESTRATOR_RESTART_NOTE
        )
    } else {
        false
    }
}

/// Watch the stream until the orchestrator connects, noting any restart turn
/// that arrives before or just after it. The extra `note_window`
/// after `Connected` is what makes a negative meaningful: the kick
/// dispatcher fires a first enqueue with no added latency, so a note
/// a first boot or `--new` should not send has to be absent by then.
async fn orchestrator_boot_frames(
    updates: &mut tokio::sync::mpsc::UnboundedReceiver<SeatUpdate>,
    key: &SessionSlot,
    note_window: Duration,
) -> (bool, bool) {
    let before = tokio::time::timeout(Duration::from_secs(30), async {
        let mut note_seen = false;
        while let Some(seat) = updates.recv().await {
            note_seen |= is_restart_note(&seat.update, key);
            if let SessionUpdate::Connected { key: seen, .. } = &*seat.update
                && seen == key
            {
                return (true, note_seen);
            }
        }
        (false, note_seen)
    })
    .await
    .expect("the spawn reaches Connected");
    if !before.0 {
        return before;
    }
    let after = tokio::time::timeout(note_window, async {
        while let Some(seat) = updates.recv().await {
            if is_restart_note(&seat.update, key) {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    (true, before.1 || after)
}

/// **The first boot on this build seeds a row written before the field
/// and opens it.** The migration is what every existing install relies
/// on: without it the row's state is absent, which the wave reads as a
/// orchestrator that never spawned, and no project reopens after the upgrade.
#[test]
fn the_boot_seeds_a_row_written_before_the_field_and_opens_it() {
    use crate::store::sessions::SeatState;

    let dir = tempdir().expect("tempdir");
    let project = tempdir().expect("project");
    let path = project.path().display().to_string();
    write_forge_toml(
        dir.path(),
        "Default",
        &["Stargate"],
        "",
        &[("forge", &path, Some("claude-sonnet-5"))],
        &[("Stargate", "t", &["claude-sonnet-5"], "anthropic", None)],
    );
    // A row of the shape the previous build wrote, in the store the
    // workspace will open.
    let app_support = dir.path().join("app-support");
    std::fs::create_dir_all(app_support.join("stores")).expect("stores dir");
    let db = crate::store::Db::open(&crate::store::path_for(&app_support, dir.path()))
        .expect("open the scratch store");
    crate::store::sessions::put_raw_for_test(
        &db,
        "Default",
        "forge",
        "lead",
        br#"{"session_id":"id-1"}"#,
    )
    .expect("plant the pre-change row");
    drop(db);

    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("workspace"));
    let key = SessionSlot::orchestrator("Default", "forge");

    let targets = workspace.boot_wave_targets(None);
    assert_eq!(targets.len(), 1, "the seeded seat is in the wave: {targets:?}");
    assert_eq!(targets[0].project_name, "forge");
    assert_eq!(
        targets[0].resume_kick, None,
        "a row from before the field has no interrupted turn to report",
    );
    assert_eq!(
        workspace.stored_seat_state(&key),
        Some(SeatState::Idle),
        "the migration wrote the state the wave then read",
    );
}

/// **A stored `in_turn` row is migrated to `working` by the boot itself.**
/// The one-way rewrite runs inside `Workspace::new`, above the seed and the
/// first wave read, so an upgrading install's row is not left unreadable
/// behind the strict state enum: the wave reads it as working and hands the
/// orchestrator the restart note.
#[test]
fn the_boot_migrates_a_stored_in_turn_row_before_the_wave() {
    use crate::store::sessions::SeatState;

    let dir = tempdir().expect("tempdir");
    let project = tempdir().expect("project");
    let path = project.path().display().to_string();
    write_forge_toml(
        dir.path(),
        "Default",
        &["Stargate"],
        "",
        &[("forge", &path, Some("claude-sonnet-5"))],
        &[("Stargate", "t", &["claude-sonnet-5"], "anthropic", None)],
    );
    // The row an upgrading install holds: `in_turn` is the spelling the
    // previous build wrote for a seat that was working.
    let app_support = dir.path().join("app-support");
    std::fs::create_dir_all(app_support.join("stores")).expect("stores dir");
    let db = crate::store::Db::open(&crate::store::path_for(&app_support, dir.path()))
        .expect("open the scratch store");
    crate::store::sessions::put_raw_for_test(
        &db,
        "Default",
        "forge",
        "lead",
        br#"{"session_id":"id-1","seat_state":"in_turn"}"#,
    )
    .expect("plant the in_turn row");
    drop(db);

    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("workspace"));
    let key = SessionSlot::orchestrator("Default", "forge");

    assert_eq!(
        workspace.stored_seat_state(&key),
        Some(SeatState::Working),
        "the boot rewrote the pre-rename spelling before anything read the row",
    );
    let targets = workspace.boot_wave_targets(None);
    assert_eq!(targets.len(), 1, "the migrated seat is in the wave: {targets:?}");
    assert_eq!(targets[0].project_name, "forge");
    assert_eq!(
        targets[0].resume_kick,
        Some(ORCHESTRATOR_RESTART_NOTE.to_owned()),
        "a working row earns the restart note from its migrated state",
    );
}

fn write_orchestrator_threads_config(dir: &Path, project: &Path) {
    let path = project.display().to_string();
    write_forge_toml(
        dir,
        "Default",
        &["Stargate"],
        "",
        &[("forge", &path, Some("claude-sonnet-5"))],
        &[("Stargate", "t", &["claude-sonnet-5"], "anthropic", None)],
    );
}

/// **The migration runs above the first durable load.** A pre-cut
/// thread labelled `orchestrator` is renamed, and the cron the boot then
/// loads already carries the legacy label. The seat row, the thread's
/// spawn text and a review author move with it.
#[test]
fn the_reserved_label_migration_runs_before_the_durable_loads() {
    let dir = tempdir().expect("tempdir");
    let project = tempdir().expect("project");
    write_orchestrator_threads_config(dir.path(), project.path());
    let app_support = dir.path().join("app-support");
    fs::create_dir_all(app_support.join("stores")).expect("stores dir");
    let db = crate::store::Db::open(&crate::store::path_for(&app_support, dir.path()))
        .expect("open the scratch store");
    crate::store::sessions::put_raw_for_test(
        &db,
        "Default",
        "forge",
        "lead",
        br#"{"session_id":"id-seat"}"#,
    )
    .expect("plant the seat row");
    crate::store::sessions::put_raw_for_test(
        &db,
        "Default",
        "forge",
        "orchestrator",
        br#"{"session_id":"id-thread","charter":"a worker charter","kick":"message (Default/forge/lead) and report to `lead` with the verdict","resume_kick":"resume it"}"#,
    )
    .expect("plant the pre-cut thread row");
    {
        let txn = db.database().begin_write().expect("begin reviews");
        {
            let reviews = txn
                .open_table(redb::TableDefinition::<(&str, &str), &[u8]>::new("reviews"))
                .expect("reviews");
            let mut reviews = reviews;
            let body = serde_json::to_vec(&serde_json::json!([{
                "id": "rev-1",
                "verb": "comment",
                "comments": [{"author": {"Agent": {"label": "orchestrator"}}, "text": "ok"}],
            }]))
            .expect("review bytes");
            reviews.insert(("forge", "branch"), body.as_slice()).expect("insert review");
        }
        txn.commit().expect("commit reviews");
    }
    let cron = forge_primitives::cron::CronEntry {
        id: forge_primitives::cron::CronId::from("cron-1"),
        project_name: "forge".to_owned(),
        kind: forge_primitives::cron::CronKind::Recurring("* * * * *".to_owned()),
        prompt: "message (Default/forge/lead) and report to `lead` with the verdict".to_owned(),
        description: None,
        created_at: SystemTime::UNIX_EPOCH,
        last_fire: None,
        next_fire: SystemTime::UNIX_EPOCH + Duration::from_secs(3600),
        team_role: Some("orchestrator".to_owned()),
        wake: true,
    };
    crate::store::cron::upsert(&db, &cron).expect("plant the cron");
    drop(db);

    let workspace = Workspace::new_for_test(dir.path().to_owned()).expect("boot");
    let crons = workspace.crons_for_project("forge");
    assert_eq!(crons.len(), 1, "the cron loaded");
    assert_eq!(
        crons[0].team_role.as_deref(),
        Some("orchestrator-legacy-1"),
        "the durable load already read the migrated row",
    );
    assert_eq!(
        crons[0].prompt,
        "message (Default/forge/orchestrator) and report to `orchestrator` with the verdict",
        "the follow-up rewrote the cron prompt before the durable load read it",
    );
    let guard = workspace.db.lock();
    let db = guard.as_ref().expect("the boot's own store");

    let sessions = redb::TableDefinition::<(&str, &str, &str), &[u8]>::new("sessions");
    let txn = db.database().begin_read().expect("read");
    let table = txn.open_table(sessions).expect("sessions");
    let seat = table.get(("Default", "forge", "orchestrator")).expect("get").expect("seat");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(seat.value()).expect("seat")["session_id"],
        "id-seat",
    );
    let thread = table
        .get(("Default", "forge", "orchestrator-legacy-1"))
        .expect("get")
        .expect("the thread re-keyed");
    let thread = serde_json::from_slice::<serde_json::Value>(thread.value()).expect("thread");
    assert_eq!(thread["session_id"], "id-thread");
    assert_eq!(thread["charter"], "a thread charter", "charter rewritten: {}", thread["charter"]);
    assert_eq!(
        thread["kick"],
        "message (Default/forge/orchestrator) and report to `orchestrator` with the verdict",
        "the follow-up pass rewrote the skipped lead forms before the loads",
    );
    assert_eq!(thread["resume_kick"], "resume it");
    assert!(
        crate::store::reserved_label::lead_forms_applied_at(db).expect("stamp").is_some(),
        "the follow-up pass ran on the boot's own store",
    );
    drop(table);
    let reviews = txn
        .open_table(redb::TableDefinition::<(&str, &str), &[u8]>::new("reviews"))
        .expect("reviews");
    let review = reviews.get(("forge", "branch")).expect("get").expect("review");
    let review = serde_json::from_slice::<serde_json::Value>(review.value()).expect("review");
    assert_eq!(
        review[0]["comments"][0]["author"]["Agent"]["label"], "orchestrator-legacy-1",
        "the review author followed the thread",
    );
    drop(reviews);
    drop(txn);
    drop(guard);
    drop(workspace);
}

/// **The follow-up pass runs above the durable loads on a store the
/// first pass already stamped.** A leftover path or label form in a
/// session kick and a cron prompt is rewritten before each one is
/// read; a second boot reports no change.
#[test]
fn the_follow_up_rewrites_a_v1_stamped_store_before_the_loads() {
    let dir = tempdir().expect("tempdir");
    let project = tempdir().expect("project");
    write_orchestrator_threads_config(dir.path(), project.path());
    let app_support = dir.path().join("app-support");
    fs::create_dir_all(app_support.join("stores")).expect("stores dir");
    let db = crate::store::Db::open(&crate::store::path_for(&app_support, dir.path()))
        .expect("open the scratch store");
    {
        let txn = db.database().begin_write().expect("begin versions");
        {
            let mut versions = txn.open_table(crate::store::MIGRATION_VERSIONS).expect("versions");
            versions
                .insert(
                    crate::store::reserved_label::RESERVED_LABEL_MIGRATION,
                    "2026-12-08T17:27:51Z",
                )
                .expect("stamp v1");
        }
        txn.commit().expect("commit versions");
    }
    crate::store::sessions::put_raw_for_test(
        &db,
        "Default",
        "forge",
        "growth",
        br#"{"session_id":"s-growth","kick":"message (Default/forge/lead) and report to `lead` with the verdict"}"#,
    )
    .expect("plant the session row");
    let cron = forge_primitives::cron::CronEntry {
        id: forge_primitives::cron::CronId::from("cron-1"),
        project_name: "forge".to_owned(),
        kind: forge_primitives::cron::CronKind::Recurring("* * * * *".to_owned()),
        prompt: "message (Default/forge/lead) and report to `lead` with the verdict".to_owned(),
        description: None,
        created_at: SystemTime::UNIX_EPOCH,
        last_fire: None,
        next_fire: SystemTime::UNIX_EPOCH + Duration::from_secs(3600),
        team_role: None,
        wake: true,
    };
    crate::store::cron::upsert(&db, &cron).expect("plant the cron");
    drop(db);

    let (workspace, logged) = boot_capturing(dir.path());
    assert!(
        logged.contains("lead_forms_migration_complete"),
        "a clean pass logs the complete event"
    );
    assert!(!logged.contains("lead_forms_migration_pending"), "a clean pass is not pending");
    let crons = workspace.crons_for_project("forge");
    assert_eq!(crons.len(), 1, "the cron loaded");
    assert_eq!(
        crons[0].prompt,
        "message (Default/forge/orchestrator) and report to `orchestrator` with the verdict",
        "the cron load read the rewritten prompt",
    );
    let stored = {
        let guard = workspace.db.lock();
        let db = guard.as_ref().expect("the boot's own store");
        let txn = db.database().begin_read().expect("read");
        let sessions = txn
            .open_table(redb::TableDefinition::<(&str, &str, &str), &[u8]>::new("sessions"))
            .expect("sessions");
        sessions.get(("Default", "forge", "growth")).expect("get").expect("row").value().to_vec()
    };
    let growth: serde_json::Value = serde_json::from_slice(&stored).expect("growth");
    assert_eq!(
        growth["kick"],
        "message (Default/forge/orchestrator) and report to `orchestrator` with the verdict",
        "the stored kick was rewritten before the loads read it",
    );
    drop(workspace);

    // The second boot reports no change and leaves the rows as they are.
    let workspace = Workspace::new_for_test(dir.path().to_owned()).expect("second boot");
    let crons = workspace.crons_for_project("forge");
    assert_eq!(
        crons[0].prompt,
        "message (Default/forge/orchestrator) and report to `orchestrator` with the verdict"
    );
    let guard = workspace.db.lock();
    let db = guard.as_ref().expect("store");
    let txn = db.database().begin_read().expect("read");
    let sessions = txn
        .open_table(redb::TableDefinition::<(&str, &str, &str), &[u8]>::new("sessions"))
        .expect("sessions");
    let growth = sessions.get(("Default", "forge", "growth")).expect("get").expect("row");
    assert_eq!(growth.value(), stored.as_slice(), "the second boot changed nothing");
    drop(txn);
    drop(guard);
    drop(workspace);
}

/// **A follow-up failure does not refuse the boot, and the retired
/// table that caused it is dropped in the same boot.** A v1-stamped
/// store whose `dynamic_workers` table sits under another redb type
/// fails the follow-up's read: the boot comes up, the readable session
/// row keeps its kick, and no v2 stamp lands. The boot's retired-table
/// drop then removes the offending table by name, so the next boot's
/// pass reads cleanly, rewrites the stored lead forms and stamps.
#[test]
fn a_failed_follow_up_does_not_refuse_the_boot() {
    let dir = tempdir().expect("tempdir");
    let project = tempdir().expect("project");
    write_orchestrator_threads_config(dir.path(), project.path());
    let app_support = dir.path().join("app-support");
    fs::create_dir_all(app_support.join("stores")).expect("stores dir");
    let db = crate::store::Db::open(&crate::store::path_for(&app_support, dir.path()))
        .expect("open the scratch store");
    {
        let txn = db.database().begin_write().expect("begin versions");
        {
            let mut versions = txn.open_table(crate::store::MIGRATION_VERSIONS).expect("versions");
            versions
                .insert(
                    crate::store::reserved_label::RESERVED_LABEL_MIGRATION,
                    "2026-12-08T17:27:51Z",
                )
                .expect("stamp v1");
        }
        txn.commit().expect("commit versions");
    }
    crate::store::sessions::put_raw_for_test(
        &db,
        "Default",
        "forge",
        "growth",
        br#"{"session_id":"s-growth","kick":"message (Default/forge/lead) and report to `lead` with the verdict"}"#,
    )
    .expect("plant the session row the pass could rewrite");
    {
        // The retired table under a key type this build cannot read.
        // `migrate_reserved_label` is already stamped, so the first
        // pass returns before it reads the table and only the follow-up
        // fails on it; the boot's drop removes it by name afterwards.
        let txn = db.database().begin_write().expect("begin dynamic");
        {
            let mut table = txn
                .open_table(redb::TableDefinition::<&str, &[u8]>::new("dynamic_workers"))
                .expect("mismatched table");
            table.insert("not-a-seat-key", b"not a thread".as_slice()).expect("plant");
        }
        txn.commit().expect("commit dynamic");
    }
    drop(db);

    let (workspace, logged) = boot_capturing(dir.path());
    assert!(
        logged.contains("lead_forms_migration_failed"),
        "a failed follow-up is logged at the boot"
    );
    {
        let guard = workspace.db.lock();
        let db = guard.as_ref().expect("the boot's own store");
        assert!(
            crate::store::reserved_label::lead_forms_applied_at(db).expect("stamp").is_none(),
            "a failed follow-up must not stamp",
        );
        let growth = crate::store::sessions::get(db, "Default", "forge", "growth")
            .expect("read")
            .expect("the row that could have been rewritten is still there");
        assert_eq!(
            growth.kick.as_deref(),
            Some("message (Default/forge/lead) and report to `lead` with the verdict"),
            "a failed pass leaves every readable row untouched",
        );
        let txn = db.database().begin_read().expect("read");
        assert!(
            matches!(
                txn.open_table(redb::TableDefinition::<&str, &[u8]>::new("dynamic_workers")).err(),
                Some(redb::TableError::TableDoesNotExist(_))
            ),
            "the same boot drops the table that failed the read",
        );
    }
    drop(workspace);

    // The drop removed the failing table, so the next boot's pass reads
    // cleanly, rewrites the stored forms and stamps.
    let (workspace, logged) = boot_capturing(dir.path());
    assert!(
        logged.contains("lead_forms_migration_complete"),
        "the retry completes once the retired table is gone"
    );
    let guard = workspace.db.lock();
    let db = guard.as_ref().expect("store");
    assert!(
        crate::store::reserved_label::lead_forms_applied_at(db).expect("stamp").is_some(),
        "the clean retry stamps",
    );
    let growth =
        crate::store::sessions::get(db, "Default", "forge", "growth").expect("read").expect("row");
    assert_eq!(
        growth.kick.as_deref(),
        Some("message (Default/forge/orchestrator) and report to `orchestrator` with the verdict"),
        "the retry rewrites the stored lead forms",
    );
    drop(guard);
    drop(workspace);
}

/// **A crons table this build cannot read withholds the stamp and
/// warns; the boot continues.** The readable families still rewrite,
/// and the next boot retries the pending pass.
#[test]
fn an_unreadable_crons_table_withholds_the_stamp_at_boot() {
    let dir = tempdir().expect("tempdir");
    let project = tempdir().expect("project");
    write_orchestrator_threads_config(dir.path(), project.path());
    let app_support = dir.path().join("app-support");
    fs::create_dir_all(app_support.join("stores")).expect("stores dir");
    let db = crate::store::Db::open(&crate::store::path_for(&app_support, dir.path()))
        .expect("open the scratch store");
    {
        let txn = db.database().begin_write().expect("begin versions");
        {
            let mut versions = txn.open_table(crate::store::MIGRATION_VERSIONS).expect("versions");
            versions
                .insert(
                    crate::store::reserved_label::RESERVED_LABEL_MIGRATION,
                    "2026-12-08T17:27:51Z",
                )
                .expect("stamp v1");
        }
        txn.commit().expect("commit versions");
    }
    crate::store::sessions::put_raw_for_test(
        &db,
        "Default",
        "forge",
        "growth",
        br#"{"session_id":"s-growth","kick":"message (Default/forge/lead) now"}"#,
    )
    .expect("plant the session row");
    {
        let txn = db.database().begin_write().expect("begin crons");
        {
            let mut table = txn
                .open_table(redb::TableDefinition::<[u8; 16], &[u8]>::new("crons"))
                .expect("mismatched crons");
            table.insert([0xFF; 16], b"not a cron".as_slice()).expect("plant");
        }
        txn.commit().expect("commit crons");
    }
    drop(db);

    let (workspace, logged) = boot_capturing(dir.path());
    assert!(
        logged.contains("lead_forms_migration_pending"),
        "a pending follow-up is logged at the boot"
    );
    {
        let guard = workspace.db.lock();
        let db = guard.as_ref().expect("the boot's own store");
        assert!(
            crate::store::reserved_label::lead_forms_applied_at(db).expect("stamp").is_none(),
            "an unreadable crons table withholds the stamp",
        );
        let txn = db.database().begin_read().expect("read");
        let sessions = txn
            .open_table(redb::TableDefinition::<(&str, &str, &str), &[u8]>::new("sessions"))
            .expect("sessions");
        let growth = sessions.get(("Default", "forge", "growth")).expect("get").expect("row");
        let growth: serde_json::Value = serde_json::from_slice(growth.value()).expect("decode");
        assert_eq!(
            growth["kick"], "message (Default/forge/orchestrator) now",
            "the readable family still rewrites",
        );
    }
    drop(workspace);

    // The next boot boots and retries the pending pass.
    let workspace = Workspace::new_for_test(dir.path().to_owned()).expect("the retry boots");
    let guard = workspace.db.lock();
    let db = guard.as_ref().expect("store");
    assert!(
        crate::store::reserved_label::lead_forms_applied_at(db).expect("stamp").is_none(),
        "the retry still withholds the stamp",
    );
    drop(guard);
    drop(workspace);
}

/// **A collision the migration cannot resolve aborts the boot**, and the
/// error names the backup the reader restores from.
#[test]
fn a_reserved_label_collision_aborts_the_boot_with_the_backup_path() {
    let dir = tempdir().expect("tempdir");
    let project = tempdir().expect("project");
    write_orchestrator_threads_config(dir.path(), project.path());
    let app_support = dir.path().join("app-support");
    fs::create_dir_all(app_support.join("stores")).expect("stores dir");
    let db = crate::store::Db::open(&crate::store::path_for(&app_support, dir.path()))
        .expect("open the scratch store");
    crate::store::sessions::put_raw_for_test(
        &db,
        "Default",
        "forge",
        "lead",
        br#"{"session_id":"id-seat"}"#,
    )
    .expect("plant the seat");
    crate::store::sessions::put_raw_for_test(
        &db,
        "Default",
        "forge",
        "orchestrator",
        br#"{"session_id":"id-thread"}"#,
    )
    .expect("plant the thread");
    crate::store::sessions::put_raw_for_test(
        &db,
        "Default",
        "forge",
        "orchestrator-legacy-1",
        br#"{"session_id":"id-occupied"}"#,
    )
    .expect("plant the occupied legacy label");
    drop(db);

    let error = Workspace::new_for_test(dir.path().to_owned()).err().expect("the collision aborts");
    match error {
        WorkspaceError::ReservedLabelMigration { message, backup } => {
            assert!(
                message.contains("orchestrator label collision: orchestrator-legacy-1"),
                "the error names the collision: {message}"
            );
            assert_eq!(
                backup,
                app_support.join("backups").join("orchestrator-threads").join("latest"),
                "the error names the pre-install backup",
            );
        }
        other => panic!("unexpected boot error: {other}"),
    }
}

/// **A bare boot opens exactly the seats that were open.** A working
/// orchestrator takes the restart note, a parked one is resumed with nothing, a
/// closed one is left shut, and a project whose orchestrator never spawned has
/// no row to open.
#[test]
fn the_boot_wave_opens_the_seats_that_were_open() {
    use crate::store::sessions::SeatState;

    let dir = tempdir().expect("tempdir");
    let project = tempdir().expect("project");
    let workspace = resume_workspace(dir.path(), project.path());
    let key = SessionSlot::orchestrator("Default", "forge");

    assert!(
        workspace.boot_wave_targets(None).is_empty(),
        "an orchestrator that never spawned has no row to open",
    );

    workspace.record_session_id("Default", "forge", "orchestrator", "id-1");
    workspace.record_seat_state(&key, SeatState::Idle);
    let parked = workspace.boot_wave_targets(None);
    assert_eq!(parked.len(), 1, "a parked seat is open");
    assert_eq!(parked[0].project_name, "forge");
    assert_eq!(parked[0].resume_kick, None, "a parked seat is resumed with nothing");

    workspace.record_seat_state(&key, SeatState::Working);
    let interrupted = workspace.boot_wave_targets(None);
    assert_eq!(interrupted.len(), 1, "a seat that was working is open");
    assert_eq!(
        interrupted[0].resume_kick.as_deref(),
        Some(ORCHESTRATOR_RESTART_NOTE),
        "a working seat earns the restart note",
    );

    workspace.record_seat_state(&key, SeatState::Closed);
    assert!(
        workspace.boot_wave_targets(None).is_empty(),
        "the close door keeps the project shut at the next boot",
    );
    let named = workspace.boot_wave_targets(Some("forge"));
    assert_eq!(named.len(), 1, "naming the project opens it whether or not it was closed");
    assert_eq!(named[0].project_name, "forge");
    assert_eq!(named[0].resume_kick, None, "a closed seat has no work to report");
}

/// **A boot spawn that carries a stored id hands the orchestrator the restart
/// note as its first turn.** This is the whole chain: the launch
/// setting the boot wave sends, the spawn's stored-id gate, and the
/// Connected hook.
#[tokio::test]
async fn a_boot_spawn_kicks_a_resumed_orchestrator_with_the_restart_note() {
    let dir = tempdir().expect("tempdir");
    let project = tempdir().expect("project");
    let workspace = boot_orchestrator_workspace(dir.path(), project.path());
    let key = SessionSlot::orchestrator("Default", "forge");
    workspace.record_session_id(
        "Default",
        "forge",
        "orchestrator",
        "11111111-2222-3333-4444-555555555555",
    );

    let mut updates = workspace.subscribe_mirror();
    spawn_orchestrator(&workspace, false, Some(ORCHESTRATOR_RESTART_NOTE.to_owned()));
    let (connected, note) =
        orchestrator_boot_frames(&mut updates, &key, Duration::from_secs(5)).await;
    assert!(connected, "the orchestrator connects before the note arrives");
    assert!(note, "an orchestrator with a stored id to resume is kicked with the restart note");
    forge_agent::set_test_sdk_binary(None);
}

/// **A first boot carries no stored id**, so the orchestrator it starts gets
/// no restart note even though the boot wave asked for one. The
/// `--new` test pins the same gate from the other side, where an id
/// exists and the launch refuses it.
#[tokio::test]
async fn a_first_boot_orchestrator_gets_no_restart_note() {
    let dir = tempdir().expect("tempdir");
    let project = tempdir().expect("project");
    let workspace = boot_orchestrator_workspace(dir.path(), project.path());
    let key = SessionSlot::orchestrator("Default", "forge");

    let mut updates = workspace.subscribe_mirror();
    spawn_orchestrator(&workspace, false, Some(ORCHESTRATOR_RESTART_NOTE.to_owned()));
    let (connected, note) =
        orchestrator_boot_frames(&mut updates, &key, Duration::from_secs(2)).await;
    assert!(connected, "the orchestrator connects, so the absence of a note is the property");
    assert!(!note, "a first boot delivers no restart note");
    forge_agent::set_test_sdk_binary(None);
}

/// **The orchestrator heal hands a seat that was working the restart
/// note.** The boot wave's rule at the heal's own spawn path.
#[tokio::test]
async fn the_orchestrator_heal_spawns_a_working_seat_with_the_restart_note() {
    use crate::store::sessions::SeatState;

    let dir = tempdir().expect("tempdir");
    let project = tempdir().expect("project");
    let workspace = boot_orchestrator_workspace(dir.path(), project.path());
    let key = SessionSlot::orchestrator("Default", "forge");
    workspace.record_session_id(
        "Default",
        "forge",
        "orchestrator",
        "11111111-2222-3333-4444-555555555555",
    );
    workspace.record_seat_state(&key, SeatState::Working);
    let mut updates = workspace.subscribe_mirror();
    let restart = crate::healing::WorkspaceRestart { workspace: Arc::downgrade(&workspace) };

    let outcome = crate::healing::SeatRestart::restart(&restart, &key).await;

    assert!(outcome.is_ok(), "the heal spawns the seat: {outcome:?}");
    let (connected, note) =
        orchestrator_boot_frames(&mut updates, &key, Duration::from_secs(5)).await;
    assert!(connected, "the healed orchestrator connects");
    assert!(note, "a seat that was working when it died heals with the restart note");
    forge_agent::set_test_sdk_binary(None);
}

/// **The same heal leaves an idle seat parked**, with no note delivered.
#[tokio::test]
async fn the_orchestrator_heal_spawns_an_idle_seat_without_a_note() {
    use crate::store::sessions::SeatState;

    let dir = tempdir().expect("tempdir");
    let project = tempdir().expect("project");
    let workspace = boot_orchestrator_workspace(dir.path(), project.path());
    let key = SessionSlot::orchestrator("Default", "forge");
    workspace.record_session_id(
        "Default",
        "forge",
        "orchestrator",
        "11111111-2222-3333-4444-555555555555",
    );
    workspace.record_seat_state(&key, SeatState::Idle);
    let mut updates = workspace.subscribe_mirror();
    let restart = crate::healing::WorkspaceRestart { workspace: Arc::downgrade(&workspace) };

    let outcome = crate::healing::SeatRestart::restart(&restart, &key).await;

    assert!(outcome.is_ok(), "the heal spawns the seat: {outcome:?}");
    let (connected, note) =
        orchestrator_boot_frames(&mut updates, &key, Duration::from_secs(2)).await;
    assert!(connected, "the healed orchestrator connects, so the absence is the property");
    assert!(!note, "an idle orchestrator heals parked with no note");
    forge_agent::set_test_sdk_binary(None);
}

/// **A spawn leaves the seat open with no turn in flight.** The boot
/// wave read the pre-spawn state to decide whether to kick it; once the
/// child is up and parked, the row says so, and only a prompt moves it.
#[tokio::test]
async fn a_spawn_leaves_the_seat_idle() {
    use crate::store::sessions::SeatState;

    let dir = tempdir().expect("tempdir");
    let project = tempdir().expect("project");
    let workspace = boot_orchestrator_workspace(dir.path(), project.path());
    let key = SessionSlot::orchestrator("Default", "forge");

    let mut updates = workspace.subscribe_mirror();
    spawn_orchestrator(&workspace, false, None);
    let (connected, note) =
        orchestrator_boot_frames(&mut updates, &key, Duration::from_secs(2)).await;
    assert!(connected, "the spawn reaches Connected");
    assert!(!note, "a spawn with no requested note is not kicked");
    assert_eq!(
        workspace.stored_seat_state(&key),
        Some(SeatState::Idle),
        "the spawned seat is open and parked",
    );
    forge_agent::set_test_sdk_binary(None);
}

/// **A spawn may not bind to an account the config no longer holds.** A
/// save that removed the account landed on disk while the watcher's
/// reload was still pending, so the bind's own re-read is the one place
/// the spawn sees the account is gone.
#[tokio::test]
async fn a_spawn_whose_account_was_removed_before_reload_is_refused() {
    let dir = tempdir().expect("tempdir");
    let project = tempdir().expect("project");
    let path = project.path().display().to_string();
    write_forge_toml(
        dir.path(),
        "Default",
        &["Stargate", "Qwen4"],
        "",
        &[("forge", &path, Some("claude-sonnet-5"))],
        &[
            ("Stargate", "t", &["claude-sonnet-5"], "anthropic", None),
            ("Qwen4", "t2", &["claude-sonnet-5"], "anthropic", None),
        ],
    );
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("workspace"));
    workspace
        .install_db_for_test(crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"));
    workspace.seed_test_ready_account("Stargate");
    workspace.seed_test_ready_account("Qwen4");
    workspace.seed_test_gateway_ready(true);
    forge_agent::set_test_sdk_binary(Some(id_preserving_mock(dir.path())));

    // Rewrite the file without reloading: the save landed, the watcher's
    // debounce has not fired yet.
    write_forge_toml(
        dir.path(),
        "Default",
        &["Qwen4"],
        "",
        &[("forge", &path, Some("claude-sonnet-5"))],
        &[("Qwen4", "t2", &["claude-sonnet-5"], "anthropic", None)],
    );
    spawn_orchestrator(&workspace, false, None);
    let key = SessionSlot::orchestrator("Default", "forge");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let message = loop {
        if let Some(message) = workspace.spawn_failure(&key) {
            break message;
        }
        assert!(tokio::time::Instant::now() < deadline, "the refusal lands on the slot");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    assert!(message.contains("Stargate"), "the removed account is named: {message}");
    assert!(
        message.contains("no longer declares"),
        "the refusal says the config no longer declares it: {message}",
    );
    assert!(!workspace.pool.lock().contains_key(&key), "no session is pooled for the slot");
    forge_agent::set_test_sdk_binary(None);
}

/// **A spawn may not bind to an account a reload retired after it selected
/// one.** The file the bind re-reads already matches the held config, so the
/// refusal comes from the pool's ordered keys no longer naming the selected
/// account.
#[tokio::test]
async fn a_spawn_whose_account_is_retired_before_bind_is_refused() {
    let dir = tempdir().expect("tempdir");
    let project = tempdir().expect("project");
    let path = project.path().display().to_string();
    write_forge_toml(
        dir.path(),
        "Default",
        &["Stargate", "Qwen4"],
        "",
        &[("forge", &path, Some("claude-sonnet-5"))],
        &[
            ("Stargate", "t", &["claude-sonnet-5"], "anthropic", None),
            ("Qwen4", "t2", &["claude-sonnet-5"], "anthropic", None),
        ],
    );
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("workspace"));
    workspace
        .install_db_for_test(crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"));
    workspace.seed_test_ready_account("Stargate");
    workspace.seed_test_ready_account("Qwen4");
    workspace.seed_test_gateway_ready(true);
    forge_agent::set_test_sdk_binary(Some(id_preserving_mock(dir.path())));

    let probe_workspace = Arc::clone(&workspace);
    let probe_dir = dir.path().to_path_buf();
    let probe_path = path.clone();
    *workspace.spawn_bind_probe.lock() = Some(Arc::new(move || {
        write_forge_toml(
            &probe_dir,
            "Default",
            &["Qwen4"],
            "",
            &[("forge", &probe_path, Some("claude-sonnet-5"))],
            &[("Qwen4", "t2", &["claude-sonnet-5"], "anthropic", None)],
        );
        probe_workspace.reload_config().expect("the reload retires Stargate");
    }));
    spawn_orchestrator(&workspace, false, None);
    let key = SessionSlot::orchestrator("Default", "forge");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let message = loop {
        if let Some(message) = workspace.spawn_failure(&key) {
            break message;
        }
        assert!(tokio::time::Instant::now() < deadline, "the refusal lands on the slot");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    *workspace.spawn_bind_probe.lock() = None;
    assert!(message.contains("Stargate"), "the retired account is named: {message}");
    assert!(
        message.contains("no longer declares"),
        "the refusal says the config no longer declares it: {message}",
    );
    assert!(!workspace.pool.lock().contains_key(&key), "no session is pooled for the slot");
    forge_agent::set_test_sdk_binary(None);
}

/// **`--new` mints over the stored session**, so the orchestrator starts fresh
/// even though an id exists, and gets no restart note.
#[tokio::test]
async fn a_force_new_boot_orchestrator_gets_no_restart_note() {
    let dir = tempdir().expect("tempdir");
    let project = tempdir().expect("project");
    let workspace = boot_orchestrator_workspace(dir.path(), project.path());
    let key = SessionSlot::orchestrator("Default", "forge");
    workspace.record_session_id(
        "Default",
        "forge",
        "orchestrator",
        "11111111-2222-3333-4444-555555555555",
    );

    let mut updates = workspace.subscribe_mirror();
    spawn_orchestrator(&workspace, true, Some(ORCHESTRATOR_RESTART_NOTE.to_owned()));
    let (connected, note) =
        orchestrator_boot_frames(&mut updates, &key, Duration::from_secs(2)).await;
    assert!(connected, "the orchestrator connects, so the absence of a note is the property");
    assert!(!note, "`--new` delivers no restart note over the stored session it replaced");
    forge_agent::set_test_sdk_binary(None);
}

/// **A spawn with a stored id but no requested note sends none.** The
/// note is a request the boot wave makes, not something a resume earns:
/// a wake that states ordinary launch settings (a peer prompt, a cron)
/// resumes the seat without kicking it with a restart note. Without
/// this, defaulting the note whenever an id exists passes every test.
#[tokio::test]
async fn a_stored_id_without_a_requested_note_sends_none() {
    let dir = tempdir().expect("tempdir");
    let project = tempdir().expect("project");
    let workspace = boot_orchestrator_workspace(dir.path(), project.path());
    let key = SessionSlot::orchestrator("Default", "forge");
    workspace.record_session_id(
        "Default",
        "forge",
        "orchestrator",
        "11111111-2222-3333-4444-555555555555",
    );

    let mut updates = workspace.subscribe_mirror();
    spawn_orchestrator(&workspace, false, None);
    let (connected, note) =
        orchestrator_boot_frames(&mut updates, &key, Duration::from_secs(2)).await;
    assert!(connected, "the orchestrator connects, so the absence of a note is the property");
    assert!(!note, "a spawn that was not asked for the note sends none");
    forge_agent::set_test_sdk_binary(None);
}

/// **The thread restore dispatches the row's own spawn.** The id named
/// wins over the stale id its row still holds, and the row's charter,
/// kick, tree, families and interactive flag carry the spawn. The boot
/// re-spawn's tests are the pattern for reading the command.
#[tokio::test]
async fn a_resume_with_no_task_dispatches_the_threads_stored_spawn() {
    let dir = tempdir().expect("tempdir");
    let project = tempdir().expect("project");
    let workspace = resume_workspace(dir.path(), project.path());
    let project_key = workspace.project_key_for_name("forge").expect("project");
    let stale = "33333333-4444-5555-6666-777777777777";
    let named = "22222222-3333-4444-5555-666666666666";
    workspace
        .record_thread_row(
            &project_key,
            "labourer",
            stale,
            "the stored charter",
            Some("the first kick"),
            Some("the stored resume kick"),
            true,
            crate::threads::ThreadTree {
                is_git_repo: false,
                cwd: Some(project.path().to_string_lossy().into_owned()),
            },
            None,
        )
        .expect("seed the thread row");
    workspace.enable_test_dispatch_intercept();
    let key = SessionSlot::thread("Default", "forge", "labourer");

    // The intercept sits on the route, so it would capture the outer
    // `ResumeSession` itself; the fields under test are the spawn the
    // task-less route dispatches, so drive that route's own call. The
    // forged-prompt path is covered by the orchestrator test and the refusals
    // below.
    workspace
        .resume_without_task(&key, named, SessionLaunchSettings::default())
        .expect("the restore is accepted");

    let dispatched = workspace.drain_test_dispatch_buffer();
    let Some(Command::SpawnThread {
        project_key: seen_project,
        label,
        charter,
        resume_existing,
        kick,
        resume_kick,
        interactive,
        cwd,
        from_boot_respawn,
        ..
    }) = dispatched.iter().find(|command| matches!(command, Command::SpawnThread { .. }))
    else {
        panic!("the restore dispatches a thread spawn: {dispatched:?}");
    };
    assert_eq!(seen_project.as_str(), project_key.as_str(), "the row's project");
    assert_eq!(label, "labourer");
    assert_eq!(
        resume_existing.as_deref(),
        Some(named),
        "the id that was named, not the row's stale one",
    );
    assert_eq!(charter, "the stored charter");
    assert_eq!(
        kick.as_deref(),
        Some("the stored resume kick"),
        "the row's resume kick, not its first kick",
    );
    assert!(resume_kick.is_none());
    assert!(*interactive, "the row's interactive flag");
    assert_eq!(cwd.as_deref(), Some(project.path().to_string_lossy().as_ref()), "the row's tree");
    assert!(*from_boot_respawn, "a restore carries the boot re-spawn's row semantics");
}

/// **A failed tombstone is replaced, not doubled.** A failed spawn keeps
/// its entry for a thread with no worktree; it is not live, so an insert
/// that ignored it would append a second entry for the slot and the
/// by-slot reads would move the tombstone while the new entry stranded as
/// a phantom. The restore leaves exactly one entry, the live one.
#[tokio::test]
async fn a_thread_resume_replaces_the_failed_tombstone() {
    use forge_primitives::ThreadLiveness;

    let dir = tempdir().expect("tempdir");
    let project = tempdir().expect("project");
    let workspace = resume_workspace(dir.path(), project.path());
    let project_key = workspace.project_key_for_name("forge").expect("project");
    let stale = "33333333-4444-5555-6666-777777777777";
    let named = "22222222-3333-4444-5555-666666666666";
    workspace
        .record_thread_row(
            &project_key,
            "labourer",
            stale,
            "the stored charter",
            None,
            None,
            false,
            crate::threads::ThreadTree { is_git_repo: false, cwd: None },
            None,
        )
        .expect("seed the thread row");
    let slot = SessionSlot::thread("Default", "forge", "labourer");
    workspace.insert_live_thread(
        &project_key,
        crate::threads::ThreadEntry {
            label: "labourer".to_owned(),
            charter: "the stored charter".to_owned(),
            slot: slot.clone(),
            session_id: Some(forge_primitives::SessionId::new(stale)),
            spawn_nonce: crate::threads::test_spawn_nonce(),
            status: ThreadLiveness::Failed,
            spawned_at: std::time::SystemTime::UNIX_EPOCH,
            spawned_by: SessionSlot::orchestrator("Default", "forge"),
            needs_tag: false,
            is_git_repo_at_spawn: false,
            cwd: None,
            diagnostic: Some("the failed start's reason".to_owned()),
            kick: None,
        },
    );
    assert_eq!(workspace.count_live_threads(&project_key), 0, "the tombstone is not live");
    forge_agent::set_test_sdk_binary(Some(id_preserving_mock(dir.path())));
    let mut updates = workspace.subscribe_mirror();

    let sent = workspace.dispatch_from_view(Command::Prompt {
        key: slot.clone(),
        text: format!("/resume {named}"),
        attachments: Vec::new(),
    });
    assert!(sent.is_ok(), "the resume is taken rather than refused: {sent:?}");

    let connected = tokio::time::timeout(Duration::from_secs(30), async {
        while let Some(seat) = updates.recv().await {
            if let SessionUpdate::Connected { key: seen, session_id, .. } = &*seat.update
                && *seen == slot
            {
                return session_id.to_string();
            }
            if let SessionUpdate::ConnectionFailed { key: seen, message, .. } = &*seat.update
                && *seen == slot
            {
                panic!("the restore's start failed: {message}");
            }
        }
        panic!("the update stream closed before the restored thread connected");
    })
    .await
    .expect("the restore reaches Connected");
    assert_eq!(connected, named, "the restored thread runs under the named id");

    let entries = {
        let threads = workspace.live_threads.lock();
        threads.get(&project_key).cloned().unwrap_or_default()
    };
    assert_eq!(entries.len(), 1, "the tombstone is replaced, not doubled: {entries:?}");
    assert!(entries[0].is_live(), "and the entry left is the live one, not the tombstone");
    assert_eq!(
        entries[0].session_id.as_ref().map(std::string::ToString::to_string),
        Some(named.to_owned()),
        "carrying the resumed id",
    );
    assert_eq!(workspace.count_live_threads(&project_key), 1, "and one cap slot");
    forge_agent::set_test_sdk_binary(None);
}

/// **A refused task-less resume keeps the Failed tombstone it set out to
/// replace.** The spawn fails synchronously at the account walk, before any
/// session task exists; the tombstone's diagnostic and session id must come
/// back unchanged rather than being dropped by a pre-clear before the
/// attempt is even admitted.
#[tokio::test]
async fn a_refused_taskless_resume_keeps_the_failed_tombstone() {
    use forge_primitives::ThreadLiveness;

    let dir = tempdir().expect("tempdir");
    let project = tempdir().expect("project");
    let workspace = resume_workspace(dir.path(), project.path());
    workspace.seed_test_account_state("Stargate", forge_gateway::LoadingState::Loading);
    let project_key = workspace.project_key_for_name("forge").expect("project");
    let named = "22222222-3333-4444-5555-666666666666";
    workspace
        .record_thread_row(
            &project_key,
            "labourer",
            named,
            "the stored charter",
            None,
            None,
            false,
            crate::threads::ThreadTree { is_git_repo: false, cwd: None },
            None,
        )
        .expect("seed the thread row");
    let slot = SessionSlot::thread("Default", "forge", "labourer");
    workspace.insert_live_thread(
        &project_key,
        crate::threads::ThreadEntry {
            label: "labourer".to_owned(),
            charter: "the stored charter".to_owned(),
            slot: slot.clone(),
            session_id: Some(forge_primitives::SessionId::new(named)),
            spawn_nonce: crate::threads::test_spawn_nonce(),
            status: ThreadLiveness::Failed,
            spawned_at: std::time::SystemTime::UNIX_EPOCH,
            spawned_by: SessionSlot::orchestrator("Default", "forge"),
            needs_tag: false,
            is_git_repo_at_spawn: false,
            cwd: None,
            diagnostic: Some("earlier start failed".to_owned()),
            kick: None,
        },
    );
    let mut updates = workspace.subscribe_mirror();

    let sent = workspace.dispatch_from_view(Command::Prompt {
        key: slot.clone(),
        text: format!("/resume {named}"),
        attachments: Vec::new(),
    });
    assert!(sent.is_ok(), "the resume is taken rather than refused: {sent:?}");

    tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(seat) = updates.recv().await {
            if let SessionUpdate::Notice { key: seen, text, .. } = &*seat.update
                && *seen == slot
            {
                assert!(
                    text.contains("the resume was refused"),
                    "the refusal is announced: {text}"
                );
                return;
            }
        }
        panic!("the update stream closed before the refusal was announced");
    })
    .await
    .expect("the refusal is announced");

    let entries = workspace.list_live_threads(&project_key);
    assert_eq!(entries.len(), 1, "the original Failed entry stays, not the refused spawn");
    assert_eq!(entries[0].status, ThreadLiveness::Failed);
    assert_eq!(entries[0].diagnostic.as_deref(), Some("earlier start failed"));
    assert_eq!(
        entries[0].session_id.as_ref().map(forge_primitives::SessionId::as_str),
        Some(named),
        "with its session id unchanged",
    );
}

/// **A refused restore says so.** The spawn handler answers a refusal
/// with its reason; the route surfaces that as a Notice rather than
/// echoing the `/resume` as accepted.
#[tokio::test]
async fn a_refused_thread_restore_says_so() {
    use forge_primitives::ThreadLiveness;

    let dir = tempdir().expect("tempdir");
    let project = tempdir().expect("project");
    let workspace = resume_workspace(dir.path(), project.path());
    let project_key = workspace.project_key_for_name("forge").expect("project");
    let named = "22222222-3333-4444-5555-666666666666";
    workspace
        .record_thread_row(
            &project_key,
            "labourer",
            "33333333-4444-5555-6666-777777777777",
            "the stored charter",
            None,
            None,
            false,
            crate::threads::ThreadTree { is_git_repo: false, cwd: None },
            None,
        )
        .expect("seed the thread row");
    let slot = SessionSlot::thread("Default", "forge", "labourer");
    workspace.insert_live_thread(
        &project_key,
        crate::threads::ThreadEntry {
            label: "labourer".to_owned(),
            charter: "the stored charter".to_owned(),
            slot: slot.clone(),
            session_id: Some(forge_primitives::SessionId::new(named)),
            spawn_nonce: crate::threads::test_spawn_nonce(),
            status: ThreadLiveness::Running,
            spawned_at: std::time::SystemTime::UNIX_EPOCH,
            spawned_by: SessionSlot::orchestrator("Default", "forge"),
            needs_tag: false,
            is_git_repo_at_spawn: false,
            cwd: None,
            diagnostic: None,
            kick: None,
        },
    );
    let mut updates = workspace.subscribe_mirror();

    let sent = workspace.dispatch_from_view(Command::Prompt {
        key: slot.clone(),
        text: format!("/resume {named}"),
        attachments: Vec::new(),
    });
    assert!(sent.is_ok(), "the route takes the request: {sent:?}");

    let said = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(seat) = updates.recv().await {
            if let SessionUpdate::Notice { key: seen, severity, text, .. } = &*seat.update
                && *seen == slot
            {
                return (*severity, text.clone());
            }
        }
        panic!("the update stream closed before the refusal was announced");
    })
    .await
    .expect("the refusal is announced");
    assert_eq!(said.0, NoticeSeverity::Error, "as a failure the reader can act on");
    assert!(said.1.contains("the resume was refused"), "and it says what happened: {}", said.1);
    assert!(said.1.contains("already live"), "with the handler's own reason: {}", said.1);

    // **The refused start closes the window it opened.** The settle path
    // that gives its holds back is pinned by
    // `a_settled_window_is_closed_by_its_own_attempt`.
    assert!(!workspace.window_in_progress(&slot), "the refusal closes the window");
}

/// **A failure settles only the window its own attempt opened.** The
/// first attempt's settle closes its window, gives its claim back and
/// ends its press under the resume's own reason; running again after a
/// later replacement opened the seat's next window leaves that window and
/// its holds alone (#3225).
#[tokio::test]
async fn a_settled_window_is_closed_by_its_own_attempt() {
    let dir = tempdir().expect("tempdir");
    let (workspace, mut updates) =
        Workspace::testing_stub_with_config_dir(dir.path().to_path_buf());
    workspace.seed_test_project("forge", "/tmp/settle-attempt");
    let slot = SessionSlot::thread("TestOrg", "forge", "labourer");
    let message = slack_message_for("hello");
    let (claimed, _) =
        workspace.slack.slack_delivery_claim("forge", Some("labourer"), vec![message.clone()]);
    // A task-less start's window: opened here and unadopted until a spawn
    // adopts it, so the start-failed settle is the one that closes it.
    let first = workspace
        .open_replacement(&slot, crate::handoff::WindowKind::Respawn)
        .expect("the seat is free");
    assert!(workspace.set_successor(&slot, first, "first-id"));
    workspace
        .dispatch_workspace_prompt_claiming(
            &slot,
            "a slack delivery".to_owned(),
            crate::protocol::PromptSource::Slack,
            "slack-1",
            Some(crate::handoff::SlackHeldDelivery {
                project: "forge".to_owned(),
                team_role: Some("labourer".to_owned()),
                messages: claimed,
                thread_stamp: crate::handoff::ThreadStamp::recording(),
            }),
        )
        .expect("the window holds it");

    // Nothing started for the first attempt: its settle closes its own
    // window, gives the claim back, and ends the press unsent.
    workspace.settle_unstarted_window(
        &slot,
        first,
        "the resume failed before this prompt could run",
    );
    assert!(!workspace.attempt_is_current(&slot, first), "the failed attempt's window closed");
    let (pending, held) =
        workspace.slack.slack_delivery_claim("forge", Some("labourer"), vec![message]);
    assert_eq!(pending.len(), 1, "the delivery's claim is free for the next sweep");
    assert!(held.is_empty(), "and it is not left in flight");
    let mut settled_reason = None;
    while let Ok(seat) = updates.try_recv() {
        if let SessionUpdate::PromptLifecycle {
            state: crate::protocol::PromptState::NotSent { reason },
            ..
        } = &*seat.update
        {
            settled_reason = Some(reason.clone());
        }
    }
    assert_eq!(
        settled_reason.as_deref(),
        Some("the resume failed before this prompt could run"),
        "and the press ends with the resume's reason",
    );

    // A later replacement opens the seat's next window and a delivery
    // lands in it; the first attempt's settle running late leaves the
    // window AND its hold untouched.
    let second = workspace
        .open_replacement(&slot, crate::handoff::WindowKind::Respawn)
        .expect("the seat is free");
    assert!(workspace.set_successor(&slot, second, "second-id"));
    let second_message = slack_message_for("a second delivery");
    let (second_claim, _) = workspace.slack.slack_delivery_claim(
        "forge",
        Some("labourer"),
        vec![second_message.clone()],
    );
    workspace
        .dispatch_workspace_prompt_claiming(
            &slot,
            "a second slack delivery".to_owned(),
            crate::protocol::PromptSource::Slack,
            "slack-2",
            Some(crate::handoff::SlackHeldDelivery {
                project: "forge".to_owned(),
                team_role: Some("labourer".to_owned()),
                messages: second_claim,
                thread_stamp: crate::handoff::ThreadStamp::recording(),
            }),
        )
        .expect("the second window holds it");
    workspace.settle_unstarted_window(
        &slot,
        first,
        "the resume failed before this prompt could run",
    );
    assert!(
        workspace.attempt_is_current(&slot, second),
        "the later window survives the stale settle",
    );
    let closed = workspace.close_window(&slot, second, "test").expect("the window");
    assert!(
        closed.held.iter().any(|prompt| prompt.uuid == "slack-2"),
        "and its delivery is still held: {:?}",
        closed.held.iter().map(|prompt| prompt.uuid.as_str()).collect::<Vec<_>>(),
    );
    let (pending, held) =
        workspace.slack.slack_delivery_claim("forge", Some("labourer"), vec![second_message]);
    assert!(pending.is_empty(), "the stale settle did not release the second window's claim");
    assert_eq!(held.len(), 1, "and it is still in flight for its successor");
    // The connect half - one dispatch and the claim committed at the
    // CLI's started - is `session_task`'s
    // a_held_deliverys_claim_is_committed_when_the_successor_starts_it.
}

/// The thread door refuses, by name, what it cannot restore: a project
/// the config does not declare, a label with no row, and a row the store
/// cannot read.
#[tokio::test]
async fn a_resume_with_no_task_refuses_a_thread_it_cannot_restore() {
    let dir = tempdir().expect("tempdir");
    let project = tempdir().expect("project");
    let workspace = resume_workspace(dir.path(), project.path());

    let unknown = SessionSlot::thread("Default", "gone", "labourer");
    let sent = workspace.dispatch_from_view(Command::Prompt {
        key: unknown.clone(),
        text: "/resume 22222222-3333-4444-5555-666666666666".to_owned(),
        attachments: Vec::new(),
    });
    assert!(
        matches!(sent, Err(DispatchError::UnknownSession(_))),
        "an undeclared project is refused: {sent:?}",
    );

    let absent = SessionSlot::thread("Default", "forge", "absent");
    let sent = workspace.dispatch_from_view(Command::Prompt {
        key: absent.clone(),
        text: "/resume 22222222-3333-4444-5555-666666666666".to_owned(),
        attachments: Vec::new(),
    });
    assert!(
        matches!(sent, Err(DispatchError::UnknownSession(_))),
        "a label with no row is refused: {sent:?}",
    );

    // No store at all: the row cannot be read, which is a refusal rather
    // than a spawn composed from defaults.
    *workspace.db.lock() = None;
    let unreadable = SessionSlot::thread("Default", "forge", "labourer");
    let sent = workspace.dispatch_from_view(Command::Prompt {
        key: unreadable.clone(),
        text: "/resume 22222222-3333-4444-5555-666666666666".to_owned(),
        attachments: Vec::new(),
    });
    assert!(
        matches!(sent, Err(DispatchError::UnknownSession(_))),
        "an unreadable row is refused: {sent:?}",
    );
}

/// An update merges only the supplied fields onto the stored row and
/// survives the redb round-trip. It must never create a row: a row
/// means the thread should be alive, so an absent one reports "not
/// updated" rather than bringing a thread into existence at the next
/// orchestrator connect.
#[test]
fn update_thread_row_merges_only_supplied_fields() {
    let (ws, _rx) = Workspace::testing_stub();
    let dir = tempdir().expect("tempdir");
    ws.install_db_for_test(crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"));
    ws.seed_test_project("forge", "/tmp/update-thread-row");
    let project = ws.project_key_for_name("forge").expect("seeded project");
    ws.record_thread_row(
        &project,
        "steward",
        "steward-test-id",
        "original charter",
        Some("original kick"),
        Some("original resume"),
        false,
        crate::threads::ThreadTree { is_git_repo: false, cwd: None },
        Some(forge_agent::client::Engine::Forge),
    )
    .expect("seed the row this test then updates");
    let stored = |ws: &Arc<Workspace>| {
        ws.thread_rows_for_project(&project)
            .into_iter()
            .find(|w| w.label == "steward")
            .expect("row present")
    };

    assert!(
        ws.update_thread_row(&project, "steward", Some("new charter".to_owned()), None, None)
            .expect("update succeeds"),
        "an existing row reports updated",
    );
    let row = stored(&ws);
    assert_eq!(row.charter.as_deref(), Some("new charter"), "the supplied field changed");
    assert_eq!(row.kick.as_deref(), Some("original kick"), "an absent field is untouched");
    assert_eq!(row.resume_kick.as_deref(), Some("original resume"), "an absent field is untouched");

    // The other two fields update independently, and the charter set
    // above persists across a second call.
    assert!(
        ws.update_thread_row(
            &project,
            "steward",
            None,
            Some("new kick".to_owned()),
            Some("new resume".to_owned()),
        )
        .expect("second update succeeds"),
    );
    let row = stored(&ws);
    assert_eq!(row.charter.as_deref(), Some("new charter"), "the earlier update survived");
    assert_eq!(row.kick.as_deref(), Some("new kick"));
    assert_eq!(row.resume_kick.as_deref(), Some("new resume"));
    assert_eq!(
        stored(&ws).engine,
        Some(forge_agent::client::Engine::Forge),
        "an update never revises the engine a spawn recorded",
    );

    assert!(
        !ws.update_thread_row(&project, "ghost", Some("c".to_owned()), None, None)
            .expect("absent row is not an error"),
        "no row means not updated",
    );
    assert!(
        ws.thread_rows_for_project(&project).iter().all(|w| w.label != "ghost"),
        "a failed update must not create the row",
    );
}

fn live_thread_entry(label: &str, key: &str) -> crate::threads::ThreadEntry {
    crate::threads::ThreadEntry {
        label: label.to_owned(),
        charter: "c".to_owned(),
        slot: SessionSlot::from_str_for_test(key),
        session_id: None,
        spawn_nonce: crate::threads::test_spawn_nonce(),
        status: forge_primitives::ThreadLiveness::Running,
        spawned_at: std::time::SystemTime::UNIX_EPOCH,
        spawned_by: SessionSlot::from_str_for_test("orchestrator-uuid"),
        needs_tag: false,
        is_git_repo_at_spawn: false,
        cwd: None,
        diagnostic: None,
        kick: None,
    }
}

/// The Projects-pane close (`handle_close_thread` -> `teardown_thread`)
/// deletes the persisted dynamic-thread row so it never re-spawns,
/// scoped to the closed label - siblings survive.
#[tokio::test]
async fn projects_pane_close_deletes_persisted_dynamic_thread_row() {
    let (ws, _rx) = Workspace::testing_stub();
    let dir = tempdir().expect("tempdir");
    ws.install_db_for_test(crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"));
    ws.seed_test_project("forge", "/tmp/pane-close-forge");
    let project = ws.project_key_for_name("forge").expect("seeded project");

    seed_thread_row(&ws, &project, "reviewer");
    seed_thread_row(&ws, &project, "tester");
    ws.insert_live_thread(&project, live_thread_entry("reviewer", "thread-1"));
    ws.insert_live_thread(&project, live_thread_entry("tester", "thread-2"));

    crate::spawn::handle_close_thread(&ws, &project, "reviewer");

    let rows = {
        let guard = ws.db.lock();
        crate::store::sessions::list_for_project(
            guard.as_ref().expect("db installed"),
            "TestOrg",
            "forge",
        )
        .expect("list")
    };
    let labels: Vec<&str> = rows.iter().map(|w| w.label.as_str()).collect();
    assert_eq!(labels, vec!["tester"], "close deletes only the closed thread's row");
}

/// The `agents__despawn` path (`handle_despawn_thread` ->
/// `teardown_thread`) deletes the persisted dynamic-thread row too.
#[tokio::test]
async fn mcp_despawn_deletes_persisted_dynamic_thread_row() {
    let (ws, _rx) = Workspace::testing_stub();
    let dir = tempdir().expect("tempdir");
    ws.install_db_for_test(crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"));
    ws.seed_test_project("forge", "/tmp/despawn-forge");
    let project = ws.project_key_for_name("forge").expect("seeded project");

    seed_thread_row(&ws, &project, "reviewer");
    ws.insert_live_thread(&project, live_thread_entry("reviewer", "thread-1"));

    let (tx, rx) = tokio::sync::oneshot::channel();
    crate::spawn::handle_despawn_thread(&ws, &project, "reviewer", false, tx);
    assert!(matches!(rx.await, Ok(crate::protocol::DespawnResult::Despawned { .. })));

    let rows = {
        let guard = ws.db.lock();
        crate::store::sessions::list_for_project(
            guard.as_ref().expect("db installed"),
            "TestOrg",
            "forge",
        )
        .expect("list")
    };
    assert!(rows.is_empty(), "despawn deletes the persisted dynamic-thread row");
}

fn thread_cron(id: &str, project: &str, team_role: Option<&str>) -> forge_primitives::CronEntry {
    forge_primitives::CronEntry {
        id: forge_primitives::CronId::from(id),
        project_name: project.to_owned(),
        kind: forge_primitives::CronKind::Recurring("0 9 * * *".to_owned()),
        prompt: "p".to_owned(),
        created_at: std::time::SystemTime::UNIX_EPOCH,
        description: None,
        last_fire: None,
        next_fire: std::time::SystemTime::UNIX_EPOCH,
        team_role: team_role.map(str::to_owned),
        wake: true,
    }
}

#[tokio::test]
async fn teardown_thread_drops_its_crons_and_subs_keeps_others() {
    let (ws, _rx) = Workspace::testing_stub();
    let dir = tempdir().expect("tempdir");
    ws.install_db_for_test(crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"));
    ws.seed_test_project("forge", "/tmp/cron-teardown-dyn");
    let view_key = ws
        .list_projects()
        .into_iter()
        .find(|v| v.name == "forge")
        .map(|v| v.key)
        .expect("seeded project view");
    ws.insert_live_thread(&view_key, live_thread_entry("scratch", "thread-1"));

    let scratch_cron = thread_cron("scratch-cron", "forge", Some("scratch"));
    let orchestrator_cron = thread_cron("orchestrator-cron", "forge", None);
    let sibling_cron = thread_cron("sibling-cron", "forge", Some("reviewer"));
    ws.push_cron(scratch_cron.clone());
    ws.push_cron(orchestrator_cron.clone());
    ws.push_cron(sibling_cron.clone());
    let mut scratch_sub = gotify_sub("forge", &[], None);
    scratch_sub.team_role = Some("scratch".to_owned());
    let orchestrator_sub = gotify_sub("forge", &[], None);
    ws.add_gotify_subscription(scratch_sub.clone(), true);
    ws.add_gotify_subscription(orchestrator_sub.clone(), true);

    crate::spawn::handle_close_thread(&ws, &view_key, "scratch");

    let crons = ws.crons_for_project("forge");
    assert!(crons.iter().all(|c| c.id != scratch_cron.id), "the dynamic thread's cron is dropped");
    assert!(crons.iter().any(|c| c.id == orchestrator_cron.id), "the orchestrator cron survives");
    assert!(crons.iter().any(|c| c.id == sibling_cron.id), "a sibling thread's cron survives");
    let persisted_crons = {
        let guard = ws.db.lock();
        crate::store::cron::list(guard.as_ref().expect("db installed")).expect("list")
    };
    assert!(
        persisted_crons.iter().all(|c| c.id != scratch_cron.id),
        "the cron is dropped from the store too",
    );
    assert!(
        persisted_crons.iter().any(|c| c.id == orchestrator_cron.id),
        "the orchestrator cron is still stored"
    );

    let subs = ws.gotify_subscriptions_for_project("forge");
    assert!(subs.iter().all(|s| s.id != scratch_sub.id), "the dynamic thread's sub is dropped");
    assert!(subs.iter().any(|s| s.id == orchestrator_sub.id), "the orchestrator sub survives");
}

/// #3: persisting reports failure (rather than swallowing it) when
/// the store is unavailable, so the host-native spawn path can warn the orchestrator
/// that the thread won't survive a restart.
#[test]
fn record_thread_row_errors_when_store_unavailable() {
    let (ws, _rx) = Workspace::testing_stub();
    // The project resolves, so the only thing left to fail on is the
    // store: without this seed an unresolvable key would error too and
    // the assertion would hold for the wrong reason.
    ws.seed_test_project("forge", "/tmp/row-no-store");
    let project = ws.project_key_for_name("forge").expect("seeded project");
    // No install_db_for_test: the store is closed for this session.
    let error = ws
        .record_thread_row(
            &project,
            "reviewer",
            "id",
            "charter",
            None,
            None,
            false,
            crate::threads::ThreadTree { is_git_repo: false, cwd: None },
            None,
        )
        .expect_err("a closed store must surface a durability failure, not a silent no-op");
    assert!(
        error.to_string().contains("store is unavailable"),
        "and it names the store as the reason, got: {error}",
    );
}

fn gotify_sub(
    project: &str,
    applications: &[&str],
    min_priority: Option<u8>,
) -> forge_primitives::GotifySubscription {
    forge_primitives::GotifySubscription {
        id: uuid::Uuid::new_v4(),
        project: project.to_owned(),
        team_role: None,
        applications: applications.iter().map(|s| (*s).to_owned()).collect(),
        min_priority,
        created_at: std::time::SystemTime::UNIX_EPOCH,
    }
}

fn gotify_notif(app: &str, title: &str, message: &str, priority: u8) -> crate::GotifyNotification {
    crate::GotifyNotification {
        app: app.to_owned(),
        title: title.to_owned(),
        message: message.to_owned(),
        priority,
    }
}

/// Drain every currently-queued `SessionUpdate` from the test rx.
fn drain_updates(
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<SeatUpdate>,
) -> Vec<crate::protocol::SessionUpdate> {
    let mut out = Vec::new();
    while let Ok(frame) = rx.try_recv() {
        out.push(std::sync::Arc::unwrap_or_clone(frame.update));
    }
    out
}

/// Each caller of `subscribe()` gets a stream of its own, so a second
/// view attaches beside the first instead of being refused the one
/// receiver. Catches a revert to the single-take slot, where the
/// second caller receives nothing.
#[tokio::test]
async fn subscribe_hands_every_caller_its_own_stream() {
    let dir = make_workspace_dir();
    let workspace = Workspace::new_for_test(dir.path().to_owned()).expect("new");
    let mut first = workspace.subscribe_answerer();
    let mut second = workspace.subscribe_answerer();

    assert!(
        workspace.update_tx().send(SessionUpdate::CatalogLoaded),
        "a subscribed workspace delivers",
    );

    assert!(
        matches!(
            first.try_recv(),
            Ok(frame) if matches!(&*frame.update, SessionUpdate::CatalogLoaded)
        ),
        "the first subscriber receives the update",
    );
    assert!(
        matches!(
            second.try_recv(),
            Ok(frame) if matches!(&*frame.update, SessionUpdate::CatalogLoaded)
        ),
        "the second subscriber receives the same update",
    );
}

/// A prompt forge wrote itself and no view drew - a thread kick, an
/// auto-continue - draws as the words the model received: the CLI does
/// not echo a prompt back, and nothing else carries them. The delivery
/// path is the other half of the pair: a delivery's words draw at the
/// CLI's `started`, so a bare frame here would draw the same turn twice.
#[test]
fn a_forged_prompt_draws_its_words_where_a_delivery_prompt_forges_none() {
    let dir = tempdir().expect("tempdir");
    let (ws, mut rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
    ws.seed_test_project("fkey", "/tmp/f-forged-prompt");
    let cwd = project_expanded_path(&ws, "fkey");
    ws.record_connected_session(&cwd, "f-uuid", None);
    let key = SessionSlot::from_str_for_test("f-uuid");
    let (handle, _agent_rx) = Workspace::testing_stub_handle();
    ws.pool.lock().insert(
        key.clone(),
        PooledAgent {
            handle: Arc::new(handle),
            account: AccountKey("test".to_owned()),
            permission_mode: None,
            registration: None,
            session_id: "pooled-session".to_owned(),
        },
    );
    ws.mark_session_connected_for_test(&key, "f-uuid");
    ws.enable_test_dispatch_intercept();

    ws.dispatch_forged_prompt(&key, "get on with it".to_owned()).expect("forged dispatch");
    let drawn = drain_updates(&mut rx);
    let frame = drawn.iter().find_map(|u| match u {
        SessionUpdate::ChatAppended { msg, source, .. } => Some((msg, source)),
        _ => None,
    });
    let Some((msg, source)) = frame else {
        panic!("a forged prompt draws its words; got {drawn:?}")
    };
    // **And the source is forge's own**, which is what keeps a parked
    // reader off the foot: the frame is the same one a person's send
    // forges, so a reader's follow has only this to tell the two apart
    // (#2198).
    assert!(
        matches!(source, Some(PromptSource::Forge)),
        "a forged machinery turn is nobody's send, and the frame says whose it is: {source:?}",
    );
    let Message::User { message, uuid, .. } = msg else {
        panic!("a forged prompt draws as the user turn the model received, got {msg:?}")
    };
    assert!(
        matches!(
            message.content.first(),
            Some(forge_primitives::ContentBlock::Text { text, .. }) if text == "get on with it"
        ),
        "the frame carries the prose the model received: {message:?}",
    );
    // **The id says whose words they are**: it is the one fact about the
    // sender the CLI carries into the transcript, so a view draws a
    // reloaded row as the machinery's own - never the reader's - by its
    // prefix alone.
    assert!(
        uuid.as_deref().is_some_and(|id| id.starts_with("forge_nudge_")),
        "a forged dispatch mints the machinery's own id: {uuid:?}",
    );

    ws.dispatch_workspace_prompt(&key, "[Cron]\n\nrun the summary".to_owned())
        .expect("workspace dispatch");
    assert!(
        !drain_updates(&mut rx).iter().any(|u| matches!(u, SessionUpdate::ChatAppended { .. })),
        "this path forges no frame: the row draws at the CLI's `started` from the queue's words",
    );
    // Both dispatches wire one prompt each, and both are the machinery's
    // own words: the source `Forge` is what the prefix follows.
    let ids: Vec<String> = ws
        .drain_test_dispatch_buffer()
        .iter()
        .filter_map(|command| match command {
            Command::PromptUnder { uuid, .. } => Some(uuid.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(ids.len(), 2, "both dispatches wired one prompt: {ids:?}");
    assert!(
        ids.iter().all(|id| id.starts_with("forge_nudge_")),
        "a machinery dispatch carries the marker whatever door it took: {ids:?}",
    );
}

/// **A cooldown and its thaw each announce the roster.** A project row's
/// `would_bind` is derived from the selection walk, so a home subscriber
/// that hears nothing keeps drawing an account's old bindability. The
/// cooling start is a write the gateway publishes; the thaw is only a
/// clock, so the announcer sleeps to it.
///
/// **The arrival instants are the evidence that the second frame is the
/// thaw and not a repeat.** A watcher announcing on every wake, or a
/// second watcher the duplicate-start guard failed to stop, delivers its
/// second frame before the reset; only the clock-driven wake lands after.
#[tokio::test]
async fn a_rotation_cool_and_its_thaw_each_announce_the_accounts() {
    let dir = tempdir().expect("tempdir");
    let (ws, mut rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
    assert!(!ws.test_rotation_announcer_started(), "premise: no announcer before the boot call");
    ws.start_rotation_announcer();
    ws.start_rotation_announcer();
    assert!(
        ws.test_rotation_announcer_started(),
        "the boot call starts the one watcher, and a second call is a no-op",
    );

    let reset_at =
        SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("after the epoch").as_secs()
            + 6;
    let thaw = forge_gateway::rotation::reset_instant(reset_at);
    ws.gateway.report_probe_limit(&AccountKey("Cooling".to_owned()), Some(reset_at));

    let mut arrivals = Vec::new();
    // A ~5 s window for the cool's frame, so a loaded machine does not
    // red code that is right; the bound covers the thaw behind it.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
    while arrivals.len() < 2 {
        let frame = tokio::time::timeout_at(deadline, rx.recv())
            .await
            .expect("the cool and the thaw both announce inside the bound")
            .expect("the update channel stays open");
        if matches!(&*frame.update, SessionUpdate::AccountsChanged { .. }) {
            arrivals.push(SystemTime::now());
        }
    }
    assert!(
        arrivals[0] < thaw,
        "the cool is announced when the write lands, before the thaw: {:?}",
        arrivals[0],
    );
    assert!(
        arrivals[1] >= thaw,
        "the second frame is the thaw the clock drives, not a repeat: {:?} vs {thaw:?}",
        arrivals[1],
    );
}

/// **The row forge's machinery forges carries the stamp a clock is read
/// from.** The CLI never echoes a prompt, so these rows are the only
/// opening rows a turn has, and a page attaching mid-turn anchors its
/// running clock on the first row carrying a stamp. A view's own send is
/// stamped by the session task that draws it now; that half is pinned
/// beside the frame-order test in `session_task`.
#[test]
fn a_forged_prompt_row_carries_the_stamp_a_clock_starts_from() {
    let dir = tempdir().expect("tempdir");
    let (ws, mut rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
    ws.seed_test_project("skey", "/tmp/f-stamped-prompt");
    let cwd = project_expanded_path(&ws, "skey");
    ws.record_connected_session(&cwd, "s-uuid", None);
    let key = SessionSlot::from_str_for_test("s-uuid");
    let (handle, _agent_rx) = Workspace::testing_stub_handle();
    ws.pool.lock().insert(
        key.clone(),
        PooledAgent {
            handle: Arc::new(handle),
            account: AccountKey("test".to_owned()),
            permission_mode: None,
            registration: None,
            session_id: "pooled-session".to_owned(),
        },
    );
    ws.mark_session_connected_for_test(&key, "s-uuid");
    ws.enable_test_dispatch_intercept();

    let before = time::OffsetDateTime::now_utc();
    ws.dispatch_forged_prompt(&key, "get on with it".to_owned()).expect("forged dispatch");
    let after = time::OffsetDateTime::now_utc();

    let stamps: Vec<Option<String>> = drain_updates(&mut rx)
        .into_iter()
        .filter_map(|update| match update {
            SessionUpdate::ChatAppended { msg, .. } => Some(msg),
            _ => None,
        })
        .map(|msg| {
            serde_json::to_value(&msg).expect("encode")["timestamp"].as_str().map(str::to_owned)
        })
        .collect();
    assert_eq!(stamps.len(), 1, "the machinery's prompt forges a row: {stamps:?}");
    let forged = stamps[0].as_deref().expect("the row forge's machinery forges carries a stamp");

    // **The code's own clock, not merely a parseable string.** A constant
    // stamp would draw every forged row a clock years old while a
    // parse-only pin stayed green, so it has to land where the two
    // `now_utc`s bracket the dispatch.
    let slack = time::Duration::seconds(5);
    let at = time::OffsetDateTime::parse(forged, &time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|error| {
            panic!("the machinery stamped a time no client can read: {forged} ({error})")
        });
    assert!(
        at >= before - slack && at <= after + slack,
        "the row the machinery forges carries the forge's own clock, not a constant: \
             {forged} sits outside {before}..{after}",
    );
}

/// A forged prompt that never landed draws nothing: the words did not
/// reach a model, so a frame for them would show a turn nothing answers.
#[test]
fn a_refused_forged_prompt_draws_nothing() {
    let dir = tempdir().expect("tempdir");
    let (ws, mut rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
    let gone = SessionSlot::from_str_for_test("no-such-seat");

    let refused = ws.dispatch_forged_prompt(&gone, "get on with it".to_owned());

    assert!(refused.is_err(), "a seat nothing holds refuses the dispatch");
    assert!(
        !drain_updates(&mut rx).iter().any(|u| matches!(u, SessionUpdate::ChatAppended { .. })),
        "a refused prompt never reached a model, so nothing draws its words",
    );
}

/// **Only the reader's own send is a reader looking.** A standing death
/// is spent by a prompt the person typed - they have moved the seat on -
/// and is NOT spent by a cron's, a peer's or forge's own prompt, which
/// are the machinery talking rather than anyone having seen it.
#[test]
fn a_readers_prompt_spends_a_death_and_another_sources_does_not() {
    let dir = tempdir().expect("tempdir");
    let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
    let key = SessionSlot::from_str_for_test("prompt-spend");
    // The routed path is what spends, so a command sender has to exist:
    // without one the dispatch falls to the bare stub below.
    let (tx, mut sent) = mpsc::unbounded_channel();
    ws.command_senders.lock().insert(key.clone(), tx);
    ws.record_death_for_test(
        &key,
        "dead-occupant",
        "the claude subprocess closed its output stream",
    );

    let prompt = |uuid: &str, source: crate::protocol::PromptSource| Command::PromptUnder {
        key: key.clone(),
        text: "hello".to_owned(),
        attachments: Vec::new(),
        uuid: uuid.to_owned(),
        source,
        dispatch_id: None,
    };

    ws.dispatch(prompt("cron-1", crate::protocol::PromptSource::Cron)).expect("routed");
    assert!(ws.death_stands(&key), "a cron's prompt is not a reader looking");

    ws.dispatch(prompt("peer-1", crate::protocol::PromptSource::Peer)).expect("routed");
    assert!(ws.death_stands(&key), "a peer's prompt is not a reader looking");

    ws.dispatch(prompt("you-1", crate::protocol::PromptSource::You)).expect("routed");
    assert!(!ws.death_stands(&key), "the reader's own send spends the death");
    assert!(!ws.spend_death(&key), "and there is nothing left to spend");

    let delivered: Vec<Command> = std::iter::from_fn(|| sent.try_recv().ok()).collect();
    assert_eq!(delivered.len(), 3, "all three prompts still reached the seat");
}

/// **A `/new` is a replacement, not a sweep.** The slot stays and the
/// previous occupant's tabs close; a sweep would ask about every seat
/// that is not live, which is the wrong question for a respawn.
#[tokio::test]
async fn a_new_session_replaces_the_seats_tabs_in_the_fleet() {
    let (ws, _rx) = Workspace::testing_stub();
    let (calls, mut heard) = tokio::sync::mpsc::unbounded_channel();
    ws.install_browser_host(std::sync::Arc::new(crate::browser::testing::StubHost { calls }));
    let seat = SessionSlot::orchestrator("TestOrg", "proj");

    let _ = ws.run_forge_prompt(&seat, &crate::prompt::ForgePrompt::NewSession);

    assert_eq!(
        heard.recv().await,
        Some(("replace_seat".to_owned(), serde_json::json!(seat))),
        "the fleet is told whose tabs the respawn replaces",
    );
}

/// A seat with a live domain session whose dispatch is captured rather
/// than routed, plus the workspace's update stream. The caller folds the
/// failure it wants - the arming under test - then calls
/// [`Workspace::fire_auto_continue`], the way the session task does the
/// moment that failure lands.
fn nudge_seat(
    dir: &tempfile::TempDir,
    label: &str,
) -> (Arc<Workspace>, SessionSlot, tokio::sync::mpsc::UnboundedReceiver<SeatUpdate>) {
    let (ws, rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
    let key = SessionSlot::from_str_for_test(label);
    ws.mark_session_connected_for_test(&key, label);
    ws.enable_test_dispatch_intercept();
    (ws, key, rx)
}

/// Fold one agent event into `key`'s domain the way a session task
/// would, so these tests drive the real arming rather than hand-set it.
fn fold_event(ws: &Arc<Workspace>, key: &SessionSlot, event: &forge_agent::client::AgentEvent) {
    let domain = ws.domain_session_for(key).expect("the seat's session");
    let mut guard = domain.lock();
    crate::session_task::apply_event_to_domain(&mut guard, event);
}

/// An errored `Result` carrying the CLI's own errors.
fn failed_result(errors: &[&str]) -> forge_agent::client::AgentEvent {
    forge_agent::client::AgentEvent::SdkMessage {
        session_id: "nudge".to_owned(),
        msg: serde_json::from_value(serde_json::json!({
            "type": "result",
            "subtype": "error_during_execution",
            "duration_ms": 1,
            "duration_api_ms": 1,
            "is_error": true,
            "num_turns": 1,
            "session_id": "nudge",
            "errors": errors,
        }))
        .expect("parse result message"),
    }
}

/// The prompts `ws` captured, in order.
fn dispatched_prompts(ws: &Arc<Workspace>) -> Vec<String> {
    ws.drain_test_dispatch_buffer()
        .into_iter()
        .filter_map(|cmd| match cmd {
            Command::PromptUnder { text, .. } => Some(text),
            _ => None,
        })
        .collect()
}

/// The words the continuation carries for `reason`.
fn expected_prompt(reason: &str) -> String {
    format!(
        "forge continued this session automatically after the previous turn failed: {reason}. \
Pick up exactly where you stopped - everything completed before the failure is in the history \
above, so do not restart the task, and do not repeat any step, tool call or side effect that \
already completed."
    )
}

/// The want #1841 is about: a failed turn gets one prompt of forge's own
/// through the dispatched-prompt path, and the frame draws in every view
/// as the turn the model received.
#[test]
fn a_failed_turn_is_continued_in_forges_own_words() {
    let dir = tempdir().expect("tempdir");
    let (ws, key, mut rx) = nudge_seat(&dir, "nudge");
    fold_event(&ws, &key, &failed_result(&["API Error: 400 ..."]));

    ws.fire_auto_continue(&key);

    assert_eq!(
        dispatched_prompts(&ws),
        [expected_prompt("API Error: 400 ...")],
        "one prompt, naming who continued the session and the failure it answers",
    );
    let drawn = drain_updates(&mut rx);
    assert!(
        drawn
            .iter()
            .any(|u| matches!(u, SessionUpdate::ChatAppended { msg: Message::User { .. }, .. })),
        "the continuation draws as the turn the model received: {drawn:?}",
    );
}

/// Condition (a): a turn the reader cancelled is the reader's own act.
/// It arms nothing, so the fire sends nothing.
#[test]
fn a_cancelled_turn_never_fires() {
    let dir = tempdir().expect("tempdir");
    let (ws, key, _rx) = nudge_seat(&dir, "cancelled");
    ws.domain_session_for(&key).expect("session").lock().pending_cancel = true;

    fold_event(&ws, &key, &failed_result(&["aborted_streaming"]));
    assert!(
        ws.domain_session_for(&key).expect("session").lock().auto_continue.is_none(),
        "the fold refuses to arm a cancelled turn",
    );
    ws.domain_session_for(&key).expect("session").lock().failed_turn_at =
        Some(SystemTime::now() - Duration::from_secs(60));
    ws.fire_auto_continue(&key);

    assert!(dispatched_prompts(&ws).is_empty(), "a failure that armed nothing is nothing to send");
}

/// The sighting #2146 is about: the person was reading the seat when its
/// turn failed, and nothing was continued until they typed. A seat a
/// view is showing is continued like any other.
#[tokio::test]
async fn a_seat_a_view_is_holding_is_still_continued() {
    let dir = tempdir().expect("tempdir");
    let (ws, key, _rx) = nudge_seat(&dir, "watching");
    ws.hold_seat(&key);

    fold_event(&ws, &key, &failed_result(&["API Error: 400 ..."]));
    ws.fire_auto_continue(&key);

    assert_eq!(
        dispatched_prompts(&ws),
        [expected_prompt("API Error: 400 ...")],
        "the seat under the reader's eyes is resumed the same way",
    );
}

/// The repeat case, settled: once per failure episode. The
/// continuation's own turn failing must not become a prompt loop.
#[test]
fn a_second_failure_after_a_fire_does_not_fire_again() {
    let dir = tempdir().expect("tempdir");
    let (ws, key, _rx) = nudge_seat(&dir, "repeat");
    fold_event(&ws, &key, &failed_result(&["API Error: 400 ..."]));
    ws.fire_auto_continue(&key);
    assert_eq!(dispatched_prompts(&ws).len(), 1, "precondition: the failure was nudged");

    fold_event(&ws, &key, &failed_result(&["API Error: 400 ..."]));
    assert!(
        ws.domain_session_for(&key).expect("session").lock().auto_continue.is_none(),
        "the episode has had its continuation; a second failure arms nothing",
    );
    ws.fire_auto_continue(&key);

    assert!(dispatched_prompts(&ws).is_empty(), "and nothing more goes out for the same episode");
}

/// The episode ends when the reader looks: a later failure is a new one
/// and gets its own continuation.
#[tokio::test]
async fn an_opened_seat_reopens_the_nudge_for_a_later_failure() {
    let dir = tempdir().expect("tempdir");
    let (ws, key, _rx) = nudge_seat(&dir, "reopened");
    fold_event(&ws, &key, &failed_result(&["API Error: 400 ..."]));
    ws.fire_auto_continue(&key);
    assert_eq!(dispatched_prompts(&ws).len(), 1, "precondition: the first failure was nudged");

    ws.hold_seat(&key);
    ws.release_seat(&key);
    fold_event(&ws, &key, &failed_result(&["API Error: 400 ..."]));
    ws.fire_auto_continue(&key);

    assert_eq!(
        dispatched_prompts(&ws).len(),
        1,
        "the reader looked, so the next failure is a new episode and is nudged",
    );
}

/// The gotify running-orchestrator delivery rides the helper too - a second
/// family (after cron) through a different entry path, and its echo
/// draws idle or mid-turn.
#[test]
fn a_gotify_delivery_into_a_orchestrator_draws_its_echo() {
    let dir = tempdir().expect("tempdir");
    let (ws, mut rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
    ws.seed_test_project("orcproj", "/tmp/gotify-orchestrator-queued");
    let cwd = project_expanded_path(&ws, "orcproj");
    ws.record_connected_session(&cwd, "orchestrator-uuid", None);
    let orchestrator_key = SessionSlot::orchestrator("TestOrg", "orcproj");
    let (handle, _agent_rx) = Workspace::testing_stub_handle();
    ws.pool.lock().insert(
        orchestrator_key.clone(),
        PooledAgent {
            handle: Arc::new(handle),
            account: AccountKey("test".to_owned()),
            permission_mode: None,
            registration: None,
            session_id: "pooled-session".to_owned(),
        },
    );
    ws.mark_session_connected_for_test(&orchestrator_key, "orchestrator-uuid");
    ws.enable_test_dispatch_intercept();
    let notif = gotify_notif("Backups", "Nightly backup", "done", 5);

    crate::spawn::deliver_gotify_message(&ws, "orcproj", None, notif.clone());
    assert!(
        drain_updates(&mut rx)
            .iter()
            .any(|u| matches!(u, SessionUpdate::GotifyNotificationAppended { .. })),
        "an idle gotify fire draws its echo",
    );

    ws.domain_session_for(&orchestrator_key).expect("domain").lock().turn_pending = true;
    crate::spawn::deliver_gotify_message(&ws, "orcproj", None, notif);
    assert!(
        drain_updates(&mut rx)
            .iter()
            .any(|u| matches!(u, SessionUpdate::GotifyNotificationAppended { .. })),
        "and so does one delivered mid-turn",
    );
}

fn slack_message_for(text: &str) -> forge_primitives::slack::SlackMessage {
    forge_primitives::slack::SlackMessage {
        workspace: "acme".to_owned(),
        conversation: "D1".to_owned(),
        conversation_label: "U9".to_owned(),
        ts: "100.000001".to_owned(),
        thread_ts: None,
        user: Some("U9".to_owned()),
        author: None,
        text: text.to_owned(),
        parent_user_id: None,
        latest_reply: None,
        edited: None,
        files: Vec::new(),
        deleted: false,
        reaction: None,
    }
}

/// The orchestrator-owned subscription's running orchestrator receives the message as
/// a prompt, and the asleep path never fires.
#[test]
fn slack_delivery_to_a_running_orchestrator_dispatches_a_prompt() {
    let dir = tempdir().expect("tempdir");
    let (ws, mut update_rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
    ws.seed_test_project("orcproj", "/tmp/slack-orchestrator-running");
    let cwd = project_expanded_path(&ws, "orcproj");
    ws.record_connected_session(&cwd, "orchestrator-uuid", None);
    let orchestrator_key = SessionSlot::orchestrator("TestOrg", "orcproj");
    let (handle, _agent_rx) = Workspace::testing_stub_handle();
    ws.pool.lock().insert(
        orchestrator_key.clone(),
        PooledAgent {
            handle: Arc::new(handle),
            account: AccountKey("test".to_owned()),
            permission_mode: None,
            registration: None,
            session_id: "pooled-session".to_owned(),
        },
    );
    ws.mark_session_connected_for_test(&orchestrator_key, "orchestrator-uuid");
    ws.enable_test_dispatch_intercept();

    crate::spawn::deliver_slack_message(&ws, "orcproj", None, vec![slack_message_for("ping")]);

    let dispatched = ws.drain_test_dispatch_buffer();
    assert!(
        dispatched.iter().any(|cmd| matches!(
            cmd,
            crate::protocol::Command::Prompt { key, .. }
                | crate::protocol::Command::PromptUnder { key, .. }
                if *key == orchestrator_key
        )),
        "the running orchestrator receives the message as a prompt: {dispatched:?}",
    );
    assert!(
        dispatched.iter().all(|cmd| !matches!(cmd, crate::protocol::Command::SpawnProject { .. })),
        "a running orchestrator must not fire the asleep spawn path",
    );
    assert_eq!(
        ws.parked_by_slot
            .lock()
            .get(&crate::SessionSlot::orchestrator("TestOrg", "orcproj"))
            .map_or(0, |parked| parked.slack.len()),
        0,
        "a running orchestrator's delivery is dispatched, not parked",
    );

    // The delivery ALSO echoes the block into the orchestrator's chat: the CLI
    // never echoes a stdin-injected prompt, so without it the user sees
    // nothing.
    let echoed = drain_updates(&mut update_rx).into_iter().any(|u| {
        matches!(
            u,
            crate::protocol::SessionUpdate::SlackMessageAppended { key, prose, .. }
                if key == orchestrator_key
                    && prose.starts_with("[Slack")
                    && prose.contains("ping")
        )
    });
    assert!(
        echoed,
        "a running-orchestrator delivery emits a SlackMessageAppended echo with the body"
    );
}

/// The orchestrator arm carries the stricter rule - a failed dispatch returns false
/// so the sweep re-runs the message - and must not have echoed before it.
/// The pooled orchestrator stays in place so the delivery reaches the orchestrator arm; the
/// failure is a task channel whose receiver is gone, the teardown window a
/// session close leaves behind.
#[test]
fn a_failed_orchestrator_dispatch_leaves_no_echo_for_the_sweep_to_duplicate() {
    let dir = tempdir().expect("tempdir");
    let (ws, mut update_rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
    ws.seed_test_project("orcproj", "/tmp/slack-orchestrator-doomed");
    let orchestrator_key = SessionSlot::orchestrator("TestOrg", "orcproj");
    let (handle, _agent_rx) = Workspace::testing_stub_handle();
    ws.pool.lock().insert(
        orchestrator_key.clone(),
        PooledAgent {
            handle: Arc::new(handle),
            account: AccountKey("test".to_owned()),
            permission_mode: None,
            registration: None,
            session_id: "pooled-session".to_owned(),
        },
    );
    ws.mark_session_connected_for_test(&orchestrator_key, "orchestrator-uuid");
    // A sender whose receiver is dropped: `dispatch` takes the production
    // routing path and returns `SessionClosed`, instead of falling through
    // to the test-only path that would run it against the stub handle.
    let (tx, rx) = mpsc::unbounded_channel::<crate::protocol::Command>();
    drop(rx);
    ws.command_senders.lock().insert(orchestrator_key.clone(), tx);

    let delivered =
        crate::spawn::deliver_slack_message(&ws, "orcproj", None, vec![slack_message_for("ping")]);

    assert!(!delivered, "a failed dispatch tells the sweep to re-run the message");
    let echoed = drain_updates(&mut update_rx)
        .into_iter()
        .any(|u| matches!(u, crate::protocol::SessionUpdate::SlackMessageAppended { .. }));
    assert!(!echoed, "a failed orchestrator dispatch must not echo a SlackMessageAppended");

    // **The failure released the claim, so the sweep's re-run lands.**
    // The dead sender goes away, the dispatch takes the test path, and
    // the same message is delivered rather than read as a duplicate.
    ws.command_senders.lock().remove(&orchestrator_key);
    ws.enable_test_dispatch_intercept();
    // A routed delivery answers Held by design; the dispatch buffer below
    // proves the retry was not deduped.
    let _ =
        crate::spawn::deliver_slack_message(&ws, "orcproj", None, vec![slack_message_for("ping")]);
    let dispatched = ws.drain_test_dispatch_buffer();
    assert!(
        dispatched.iter().any(|cmd| matches!(
            cmd,
            crate::protocol::Command::Prompt { key, text, .. }
                | crate::protocol::Command::PromptUnder { key, text, .. }
                if *key == orchestrator_key && text.contains("ping")
        )),
        "and reaches the running orchestrator as a prompt: {dispatched:?}",
    );
}

/// **A delivery to a project that is not configured is retried, not
/// dropped.** The missing-project arm returns false after releasing its
/// claim, so a project that returns (or a subscription that moves) can
/// deliver the held message.
#[test]
fn a_delivery_to_an_unconfigured_project_is_retried_after_it_returns() {
    let dir = tempdir().expect("tempdir");
    let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
    ws.enable_test_dispatch_intercept();

    let message = slack_message_for("held for the project");
    assert!(
        !crate::spawn::deliver_slack_message(&ws, "ghost", None, vec![message.clone()],),
        "a project missing from forge.toml reports a failed delivery",
    );

    ws.seed_test_project("ghost", "/tmp/slack-ghost-returns");
    assert!(
        crate::spawn::deliver_slack_message(&ws, "ghost", None, vec![message]),
        "the retry lands once the project exists, so the failed claim was released",
    );
    assert_eq!(parked_slack_count(&ws, "ghost", None), 1);
}

/// With no running session, the message parks for the project
/// orchestrator's slot and the project's spawn is fired to pick it up.
#[test]
fn slack_delivery_to_an_asleep_orchestrator_buffers_and_spawns_the_project() {
    let dir = tempdir().expect("tempdir");
    let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
    ws.seed_test_project("orcproj", "/tmp/slack-orchestrator-asleep");
    ws.enable_test_dispatch_intercept();

    crate::spawn::deliver_slack_message(&ws, "orcproj", None, vec![slack_message_for("wake up")]);

    let dispatched = ws.drain_test_dispatch_buffer();
    assert!(
        dispatched.iter().any(|cmd| matches!(
            cmd,
            crate::protocol::Command::SpawnProject { project_name, .. }
                if project_name == "orcproj"
        )),
        "the asleep project is spawned: {dispatched:?}",
    );
    assert!(
        dispatched.iter().all(|cmd| !matches!(
            cmd,
            crate::protocol::Command::Prompt { .. } | crate::protocol::Command::PromptUnder { .. }
        )),
        "no session is prompted directly",
    );
    assert_eq!(
        parked_slack_count(&ws, "orcproj", None),
        1,
        "the message waits for the spawned session to drain",
    );
}

/// A sweep re-run of the same message must not double-prompt: the
/// dedupe drops the second hand-off to the same destination, which is
/// what makes a post-failure re-sweep idempotent.
#[test]
fn a_second_delivery_of_the_same_message_to_the_same_owner_is_dropped() {
    let dir = tempdir().expect("tempdir");
    let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
    ws.seed_test_project("orcproj", "/tmp/slack-double");
    ws.enable_test_dispatch_intercept();

    let message = slack_message_for("hello");
    assert!(
        crate::spawn::deliver_slack_message(&ws, "orcproj", None, vec![message.clone()]),
        "the first delivery lands",
    );
    assert!(
        crate::spawn::deliver_slack_message(&ws, "orcproj", None, vec![message]),
        "the re-run reads as already delivered, not as a failure",
    );

    let dispatched = ws.drain_test_dispatch_buffer();
    assert!(
        dispatched.iter().all(|cmd| !matches!(
            cmd,
            crate::protocol::Command::Prompt { .. } | crate::protocol::Command::PromptUnder { .. }
        )),
        "the asleep path buffers; the second delivery added no prompt",
    );
    assert_eq!(parked_slack_count(&ws, "orcproj", None), 1, "one buffered message, not two");
}

/// How many Slack messages are parked for `(project, label)`, under the
/// org the seeded project belongs to.
fn parked_slack_count(ws: &Workspace, project: &str, label: Option<&str>) -> usize {
    let org =
        ws.list_projects().into_iter().find(|v| v.name == project).expect("seeded project").org;
    ws.parked_by_slot
        .lock()
        .get(&crate::SessionSlot::for_label(&org, project, label))
        .map_or(0, |parked| parked.slack.len())
}

fn make_workspace_dir() -> tempfile::TempDir {
    let dir = tempdir().expect("tempdir");
    write_forge_toml(
        dir.path(),
        "Default",
        &["Stargate"],
        "",
        &[("forge", "~/Projects/forge", Some("claude-sonnet-5"))],
        &[("Stargate", "t", &["claude-sonnet-5"], "anthropic", None)],
    );
    dir
}

/// The project declares a model, so a respawn has a canonical name
/// to stamp over the caller's pin.
fn make_workspace_dir_declaring_model() -> tempfile::TempDir {
    let dir = tempdir().expect("tempdir");
    write_forge_toml(
        dir.path(),
        "Default",
        &["Personal", "OpenRouter-TM"],
        "",
        &[("forge", "~/Projects/forge", Some("deepseek-v4.1-flash"))],
        &[
            ("Personal", "t", &["claude-opus-5"], "anthropic", None),
            (
                "OpenRouter-TM",
                "t",
                &["deepseek-v4.1-flash"],
                "openrouter",
                Some("https://openrouter.ai/api"),
            ),
        ],
    );
    dir
}

/// An unrelated reload keeps the live vault session and its unlocked keys:
/// a settings save must not lock a vault and make the next tool call ask
/// for the password. A `[vault]` reload rebuilds the session, so its
/// approval cache starts empty; an unrelated reload keeps both the session
/// and its cache.
#[tokio::test]
async fn a_vault_reload_clears_cached_approvals_and_an_unrelated_reload_keeps_them() {
    let dir = make_workspace_dir_declaring_model();
    let path = forge_toml_path(dir.path());
    let raw = fs::read_to_string(&path).expect("read fixture");
    let raw = format!(
        "{raw}\n[vault]\nurl = \"https://vault.example.com\"\nemail = \"vault@example.com\"\n"
    );
    fs::write(&path, &raw).expect("write vault section");
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let seat = SessionSlot::orchestrator("Default", "forge");
    let before =
        Arc::clone(workspace.vault.read().as_ref().expect("the fixture configures a vault"));
    before.test_seed_item_approval(&seat, "item-1", Some("password"), "rev-1");
    assert!(before.test_has_seat_approvals(&seat), "precondition: the seat is cached");

    let unrelated = raw.replace(
        "model = \"deepseek-v4.1-flash\"",
        "model = \"deepseek-v4.1-flash\"\nmax_threads = 2",
    );
    fs::write(&path, unrelated).expect("write the unrelated edit");
    workspace.reload_config().expect("the file still loads");

    let kept = Arc::clone(workspace.vault.read().as_ref().expect("still configured"));
    assert!(
        Arc::ptr_eq(&before, &kept),
        "an unrelated reload keeps the live vault session and its unlocked keys",
    );
    assert!(
        kept.test_has_seat_approvals(&seat),
        "and with it the approvals the session had cached",
    );

    let vault_changed = raw
        .replace(
            "model = \"deepseek-v4.1-flash\"",
            "model = \"deepseek-v4.1-flash\"\nmax_threads = 2",
        )
        .replace("email = \"vault@example.com\"", "email = \"other@example.com\"");
    fs::write(&path, vault_changed).expect("write the changed vault section");
    workspace.reload_config().expect("the changed vault section loads");

    let rebuilt = Arc::clone(workspace.vault.read().as_ref().expect("still configured"));
    assert!(!Arc::ptr_eq(&before, &rebuilt), "a changed [vault] section rebuilds the session");
    assert!(
        !rebuilt.test_has_seat_approvals(&seat),
        "and the rebuilt session's approval cache starts empty",
    );
}

/// A valid reload replaces the whole config, and the live value equals
/// what a boot on the same file would load.
#[tokio::test]
async fn a_valid_reload_applies_the_file_and_equals_a_fresh_load() {
    let dir = make_workspace_dir_declaring_model();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    assert_eq!(
        workspace.config_arc().projects[0].model.as_deref(),
        Some("deepseek-v4.1-flash"),
        "the fixture starts on its own model, or this test proves nothing",
    );

    fs::write(
        forge_toml_path(dir.path()),
        r#"
[[orgs]]
name = "Default"
accounts = ["Personal"]

[[orgs.projects]]
name = "forge"
path = "~/Projects/forge"
model = "claude-opus-5"
env = { RELOADED = "yes" }

[[accounts]]
display_name = "Personal"
token = "t2"
models = ["claude-opus-5"]
provider = "anthropic"
"#,
    )
    .expect("write the new config");

    let reload = workspace.reload_config().expect("the new file is valid");
    assert!(
        reload.changed.iter().any(|key| key.starts_with("accounts.")),
        "the account set moved: {reload:?}",
    );
    assert!(
        reload.changed.iter().any(|key| key.starts_with("orgs.")),
        "the project set moved: {reload:?}",
    );

    let live = workspace.config_arc();
    assert_eq!(live.projects[0].model.as_deref(), Some("claude-opus-5"));
    assert_eq!(
        live.projects[0].env.get("RELOADED").map(String::as_str),
        Some("yes"),
        "the project's env is live for the next spawn",
    );
    assert_eq!(live.accounts[0].display_name, "Personal");

    let fresh = crate::config::load_from_dir(dir.path()).expect("a fresh boot load");
    assert_eq!(live.projects.len(), fresh.projects.len());
    assert_eq!(live.projects[0].name, fresh.projects[0].name);
    assert_eq!(live.projects[0].model, fresh.projects[0].model);
    assert_eq!(live.projects[0].env, fresh.projects[0].env);
    assert_eq!(live.accounts.len(), fresh.accounts.len());
    assert_eq!(live.accounts[0].display_name, fresh.accounts[0].display_name);
    assert_eq!(
        live.accounts[0].env, fresh.accounts[0].env,
        "the live config equals what a restart on the same file loads",
    );
}

/// The routing map reaches the gateway at boot and again on a reload.
/// The forward leg reads only the published map, so a block that
/// never arrived would silently never be sent.
#[tokio::test]
async fn the_provider_routing_map_reaches_the_gateway_on_boot_and_reload() {
    let dir = make_workspace_dir_declaring_model();
    let path = forge_toml_path(dir.path());
    let raw = fs::read_to_string(&path).expect("read fixture");
    fs::write(
        &path,
        format!("{raw}\n[models.\"deepseek-v4.1-flash\".provider]\nquantizations = [\"fp8\"]\n"),
    )
    .expect("write the block");
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));

    let routing = workspace.gateway.provider_map_for_test();
    let block = routing.get("deepseek-v4.1-flash").expect("boot published the block");
    assert_eq!(
        block.quantizations,
        Some(vec!["fp8".to_owned()]),
        "the boot handed the gateway the block keyed by its table name",
    );

    let raw = fs::read_to_string(&path).expect("read");
    fs::write(&path, raw.replace("[\"fp8\"]", "[\"fp4\"]")).expect("write the edit");
    workspace.reload_config().expect("the edit loads");

    let routing = workspace.gateway.provider_map_for_test();
    let block = routing.get("deepseek-v4.1-flash").expect("the reload kept the block");
    assert_eq!(
        block.quantizations,
        Some(vec!["fp4".to_owned()]),
        "a reload replaces the published map whole",
    );

    // A reload that removes the block publishes a map without it: a
    // merge-style publication would keep the old entry forever.
    let raw = fs::read_to_string(&path).expect("read");
    let without_block =
        raw.replace("\n[models.\"deepseek-v4.1-flash\".provider]\nquantizations = [\"fp4\"]\n", "");
    assert_ne!(raw, without_block, "premise: the block text was in the file");
    fs::write(&path, without_block).expect("write the removal");
    workspace.reload_config().expect("the removal loads");
    let routing = workspace.gateway.provider_map_for_test();
    assert!(
        !routing.contains_key("deepseek-v4.1-flash"),
        "a removed block leaves the published map: {routing:?}",
    );
}

/// An invalid file is rejected whole; the last good config stays live.
#[tokio::test]
async fn an_invalid_reload_keeps_the_last_good_config() {
    let dir = make_workspace_dir();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    fs::write(forge_toml_path(dir.path()), "this is not toml = [").expect("write invalid");

    let error = workspace.reload_config().expect_err("an invalid file is rejected");

    assert!(
        matches!(error, WorkspaceError::ConfigParse { .. }),
        "the parse failure is reported: {error}",
    );
    assert_eq!(
        workspace.config_arc().projects[0].name,
        "forge",
        "the previous config is still live after a rejected file",
    );
}

fn settings_key(workspace: &Workspace, path: &str) -> (String, String, String) {
    let document = crate::settings::document(&workspace.config_arc());
    let key = document
        .areas
        .iter()
        .flat_map(|area| &area.keys)
        .find(|key| key.path == path)
        .unwrap_or_else(|| panic!("{path} has no row"));
    let area = document
        .areas
        .iter()
        .find(|area| area.keys.iter().any(|key| key.path == path))
        .map(|area| area.id.clone())
        .expect("the key has an area");
    (area, key.pattern.clone(), key.path.clone())
}

fn settings_fingerprint(workspace: &Workspace) -> String {
    let raw = fs::read_to_string(workspace.config_path()).expect("read the config");
    crate::config::fingerprint_of(&raw)
}

fn set_edit(workspace: &Workspace, path: &str, value: serde_json::Value) -> SettingsEditRequest {
    let (area, pattern, key_path) = settings_key(workspace, path);
    SettingsEditRequest { area, key_path, pattern, op: SettingsEditOp::Set, value: Some(value) }
}

fn remove_edit(path: &str) -> SettingsEditRequest {
    SettingsEditRequest {
        area: "accounts".to_owned(),
        key_path: path.to_owned(),
        pattern: String::new(),
        op: SettingsEditOp::Remove,
        value: None,
    }
}

/// **A project's path is checked on a set too, and the refusal names the
/// key.** The loader accepts any string, so a row pointing at nothing is
/// a project that can never start.
#[tokio::test]
async fn a_project_path_set_that_is_not_a_directory_is_refused_at_its_key() {
    let dir = make_workspace_dir();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let fingerprint = settings_fingerprint(&workspace);
    let edit = set_edit(
        &workspace,
        "orgs.Default.projects.forge.path",
        serde_json::json!("/nonexistent/forge"),
    );
    let error = workspace.save_settings(&fingerprint, &[edit]).expect_err("a missing directory");
    match error {
        SettingsSaveError::Refused { message, key_path } => {
            assert!(message.contains("directory"), "{message}");
            assert_eq!(key_path.as_deref(), Some("orgs.Default.projects.forge.path"));
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
    let after = fs::read_to_string(workspace.config_path()).expect("read");
    assert!(after.contains("path = \"~/Projects/forge\""), "the file did not move: {after}");
}

/// A save writes the candidate, keeps the file's comments, and the next
/// load reads the new value.
#[tokio::test]
async fn a_settings_save_writes_the_file_and_keeps_its_comments() {
    let dir = make_workspace_dir();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let path = workspace.config_path();
    let raw = fs::read_to_string(&path).expect("read");
    fs::write(&path, format!("# hand-written note\n{raw}")).expect("write the comment");
    workspace.reload_config().expect("the commented file loads");
    let fingerprint = settings_fingerprint(&workspace);
    let edit =
        set_edit(&workspace, "orgs.Default.projects.forge.max_threads", serde_json::json!(4));

    workspace.save_settings(&fingerprint, &[edit]).expect("the save lands");

    let saved = fs::read_to_string(&path).expect("read the saved file");
    assert!(saved.contains("# hand-written note"), "the comment stayed: {saved}");
    assert!(saved.contains("max_threads = 4"), "the value landed: {saved}");
    workspace.reload_config().expect("the saved file loads");
    assert_eq!(workspace.config_arc().projects[0].max_threads, Some(4));
}

/// A fingerprint that is not the file's refuses the save and writes
/// nothing.
#[tokio::test]
async fn a_stale_settings_save_writes_nothing() {
    let dir = make_workspace_dir();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let path = workspace.config_path();
    let before = fs::read_to_string(&path).expect("read");
    let edit =
        set_edit(&workspace, "orgs.Default.projects.forge.max_threads", serde_json::json!(4));
    let error =
        workspace.save_settings("0000000000000000", &[edit]).expect_err("a stale save is refused");
    assert_eq!(error, SettingsSaveError::Stale);
    assert_eq!(fs::read_to_string(&path).expect("read"), before, "the file did not move");
}

/// Replace `path` the way a sync daemon applies an incoming change: write
/// a temp file beside it and rename it over the path, swapping the inode.
fn rename_over(path: &std::path::Path, edit: impl FnOnce(&str) -> String) {
    let raw = fs::read_to_string(path).expect("read the config");
    let tmp = path.with_extension("toml.tmp");
    fs::write(&tmp, edit(&raw)).expect("write the temp file");
    fs::rename(&tmp, path).expect("rename over the config");
}

/// **The write path cannot depend on the watch.** A watch that never
/// armed or has gone deaf leaves `raw_fingerprint` behind the file, and
/// every settings write is refused as stale with no recovery. The adopt
/// reloads the file through the boot loader, so the document and the
/// write follow it.
#[tokio::test]
async fn an_adopt_follows_a_renamed_over_file() {
    let dir = make_workspace_dir();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    assert!(!workspace.adopt_config_change().expect("the boot load is current"));
    let generation = workspace.reload_generation.load(std::sync::atomic::Ordering::Acquire);
    rename_over(&workspace.config_path(), |raw| {
        raw.replace("model = \"claude-sonnet-5\"", "model = \"claude-sonnet-5\"\nmax_threads = 4")
    });

    assert!(workspace.adopt_config_change().expect("the moved file is adoptable"));

    assert_eq!(
        workspace.config_arc().raw_fingerprint,
        settings_fingerprint(&workspace),
        "the loaded config follows the file",
    );
    assert_eq!(workspace.config_arc().projects[0].max_threads, Some(4));
    assert!(
        workspace.reload_generation.load(std::sync::atomic::Ordering::Acquire) > generation,
        "the adopt went through the loader, not a fingerprint swap",
    );
}

/// A file the loader already reflects is not reloaded: the adopt is a
/// check, not a reload on every write, and a watch-driven reload is not
/// duplicated by the write that follows it.
#[tokio::test]
async fn an_adopt_does_not_reload_a_file_already_loaded() {
    let dir = make_workspace_dir();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let generation = workspace.reload_generation.load(std::sync::atomic::Ordering::Acquire);
    assert!(!workspace.adopt_config_change().expect("the boot load is current"));
    assert_eq!(
        workspace.reload_generation.load(std::sync::atomic::Ordering::Acquire),
        generation,
        "the boot state was not reloaded",
    );

    rename_over(&workspace.config_path(), |raw| {
        raw.replace("model = \"claude-sonnet-5\"", "model = \"claude-sonnet-5\"\nmax_threads = 4")
    });
    workspace.reload_config().expect("the watcher's reload lands");
    let generation = workspace.reload_generation.load(std::sync::atomic::Ordering::Acquire);

    assert!(!workspace.adopt_config_change().expect("the watcher's load is current"));

    assert_eq!(
        workspace.reload_generation.load(std::sync::atomic::Ordering::Acquire),
        generation,
        "one file change is one reload, not two",
    );
}

/// An unloadable file is refused with the loader's own error and the last
/// good config stays live, so a half-written save never loses a config.
#[tokio::test]
async fn an_unloadable_file_is_an_adopt_error_and_keeps_the_last_good_config() {
    let dir = make_workspace_dir();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let before = workspace.config_arc().raw_fingerprint.clone();
    rename_over(&workspace.config_path(), |_| "this is not toml = [".to_owned());

    let error = workspace.adopt_config_change().expect_err("the file cannot be loaded");

    assert!(
        matches!(error, WorkspaceError::ConfigParse { .. }),
        "the loader's own refusal is carried: {error:?}",
    );
    assert_eq!(workspace.config_arc().raw_fingerprint, before, "the last good config stays live");
}

/// **One reload at a time.** The watch's own reload and a write path's
/// adopt both load and apply a whole config; interleaved, one load's
/// subsystem state could pair with another's. The adopt waits for a
/// reload already in flight instead of starting a second one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_watcher_reload_holds_an_adopt_until_it_settles() {
    let dir = make_workspace_dir();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    rename_over(&workspace.config_path(), |raw| {
        raw.replace("model = \"claude-sonnet-5\"", "model = \"claude-sonnet-5\"\nmax_threads = 4")
    });
    let (reached, release) = workspace.pause_next_reload();
    let watcher = {
        let workspace = Arc::clone(&workspace);
        std::thread::spawn(move || workspace.reload_config())
    };
    reached.recv_timeout(Duration::from_secs(5)).expect("the watcher reload is in flight");
    let (started, adopt_started) = std::sync::mpsc::channel::<()>();
    let adopt = {
        let workspace = Arc::clone(&workspace);
        std::thread::spawn(move || {
            let _ = started.send(());
            workspace.adopt_config_change()
        })
    };
    adopt_started.recv_timeout(Duration::from_secs(5)).expect("the adopt thread started");
    // The thread is inside the adopt now; it must still be blocked on the
    // reload in flight rather than finishing under its own steam.
    std::thread::sleep(Duration::from_millis(250));
    assert!(!adopt.is_finished(), "the adopt waited for the reload already in flight");

    release.send(()).expect("release the watcher reload");
    watcher.join().expect("the watcher reload finished").expect("the file loads");
    assert!(
        !adopt.join().expect("the adopt finished").expect("the file is adoptable"),
        "the adopt found the file already loaded",
    );
    assert_eq!(workspace.config_arc().raw_fingerprint, settings_fingerprint(&workspace));
}

/// The reported symptom at the host-tool entry: after a rename-replace the
/// facade returned "call again" forever. It adopts first, so the write is
/// validated and applied against the file now on disk, and the
/// out-of-band change survives the save.
#[tokio::test]
async fn a_settings_set_after_a_renamed_over_file_lands() {
    use crate::mcp_host::settings::ProdSettingsFacade;
    use forge_tools::settings::facade::{SettingsSetItem, SettingsWriteOutcome};

    let dir = make_workspace_dir();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let path = workspace.config_path();
    rename_over(&path, |raw| {
        raw.replace(
            "model = \"claude-sonnet-5\"",
            "model = \"claude-sonnet-5\"\npermission_mode = \"auto\"",
        )
    });
    let facade = ProdSettingsFacade::from_arc(&workspace);
    let caller = SessionSlot::orchestrator("Default", "forge");
    let mut answers = workspace.subscribe_answerer();
    let write = {
        let facade = Arc::clone(&facade);
        let caller = caller.clone();
        tokio::spawn(async move {
            facade
                .set(
                    &caller,
                    vec![SettingsSetItem {
                        key: "orgs.Default.projects.forge.max_threads".to_owned(),
                        value: serde_json::json!(7),
                    }],
                )
                .await
        })
    };
    let ask = loop {
        let frame = tokio::time::timeout(Duration::from_secs(5), answers.recv())
            .await
            .expect("the ask arrives")
            .expect("a frame");
        if let SessionUpdate::SettingsWritePending { ask, .. } = &*frame.update {
            break ask.clone();
        }
    };
    assert!(
        workspace.resolve_settings_write(ask.id, &caller, true),
        "the approval reaches the ask"
    );

    let outcome = write.await.expect("the write task finished");

    assert_eq!(
        outcome,
        Ok(SettingsWriteOutcome::Applied {
            effects: vec![forge_primitives::EffectClass::NextSession],
            removed: false,
        }),
        "the write landed against the file on disk",
    );
    let saved = fs::read_to_string(&path).expect("read the saved file");
    assert!(saved.contains("max_threads = 7"), "the edit landed: {saved}");
    assert!(
        saved.contains("permission_mode = \"auto\""),
        "the out-of-band change survived the save: {saved}",
    );
}

/// The save keeps its own guard: a caller that loaded the older file
/// is refused once, but the save adopts first and pushes the fresh
/// document, so the caller's retry lands without a restart.
#[tokio::test]
async fn a_save_after_a_renamed_over_file_refuses_once_then_lands() {
    let dir = make_workspace_dir();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let path = workspace.config_path();
    let mut settings = workspace.subscribe_settings();
    let fingerprint = workspace.settings_snapshot().fingerprint.clone();
    rename_over(&path, |raw| {
        raw.replace(
            "model = \"claude-sonnet-5\"",
            "model = \"claude-sonnet-5\"\npermission_mode = \"auto\"",
        )
    });
    let edit =
        set_edit(&workspace, "orgs.Default.projects.forge.max_threads", serde_json::json!(7));

    let refused = workspace
        .save_settings(&fingerprint, std::slice::from_ref(&edit))
        .expect_err("a caller that loaded the older file is refused");

    assert_eq!(refused, SettingsSaveError::Stale);
    let pushed =
        settings.borrow_and_update().clone().expect("the adopt published the file it loaded");
    assert_eq!(
        pushed.fingerprint,
        settings_fingerprint(&workspace),
        "the caller now holds the file's document",
    );
    workspace.save_settings(&pushed.fingerprint, &[edit]).expect("the caller's retry lands");
    let saved = fs::read_to_string(&path).expect("read the saved file");
    assert!(saved.contains("max_threads = 7"), "the retry landed: {saved}");
    assert!(
        saved.contains("permission_mode = \"auto\""),
        "the out-of-band change survived: {saved}",
    );
}

/// **The guard is not weakened by the adopt.** A file that moves after
/// the adopt and before the write is still refused, and the second change
/// is left exactly as it was.
#[tokio::test]
async fn a_save_after_the_adopt_and_another_change_is_still_stale() {
    let dir = make_workspace_dir();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let path = workspace.config_path();
    rename_over(&path, |raw| {
        raw.replace("model = \"claude-sonnet-5\"", "model = \"claude-sonnet-5\"\nmax_threads = 4")
    });
    assert!(workspace.adopt_config_change().expect("the moved file is adoptable"));
    let adopted = workspace.settings_snapshot().fingerprint.clone();
    rename_over(&path, |raw| raw.replace("max_threads = 4", "max_threads = 5"));
    let before = fs::read_to_string(&path).expect("read the config");
    let edit =
        set_edit(&workspace, "orgs.Default.projects.forge.max_threads", serde_json::json!(7));

    let refused =
        workspace.save_settings(&adopted, &[edit]).expect_err("a file that moved again is refused");

    assert_eq!(refused, SettingsSaveError::Stale);
    assert_eq!(
        fs::read_to_string(&path).expect("read the config"),
        before,
        "the write did not touch the concurrent change",
    );
}

/// **A file the loader refuses is named as itself, on both written
/// surfaces.** The message carries the loader's own words and names a
/// recovery that exists; it never claims a retry alone will help.
#[tokio::test]
async fn an_unloadable_on_disk_file_is_named_with_its_loader_error() {
    use crate::mcp_host::settings::ProdSettingsFacade;
    use forge_tools::settings::facade::SettingsSetItem;

    let dir = make_workspace_dir();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let unloadable = "this is not toml = [";
    rename_over(&workspace.config_path(), |_| unloadable.to_owned());
    let fingerprint = workspace.settings_snapshot().fingerprint.clone();
    let edit =
        set_edit(&workspace, "orgs.Default.projects.forge.max_threads", serde_json::json!(7));

    let refused = workspace
        .save_settings(&fingerprint, &[edit])
        .expect_err("the file on disk cannot be loaded");
    let SettingsSaveError::Invalid { message, key_path } = refused else {
        panic!("expected the file's own refusal, got {refused:?}");
    };
    assert!(message.contains("cannot be applied"), "{message}");
    assert!(message.contains("failed to parse"), "the loader's words are carried: {message}");
    assert!(
        message.contains("fix the file and try again"),
        "the retry recovery is named: {message}",
    );
    assert!(message.contains("restart"), "a recovery that exists is named: {message}");
    assert_eq!(key_path, None, "no key in the save is at fault");

    let facade = ProdSettingsFacade::from_arc(&workspace);
    let error = tokio::time::timeout(
        Duration::from_secs(10),
        facade.set(
            &SessionSlot::orchestrator("Default", "forge"),
            vec![SettingsSetItem {
                key: "orgs.Default.projects.forge.max_threads".to_owned(),
                value: serde_json::json!(7),
            }],
        ),
    )
    .await
    .expect("the refusal precedes the ask, so nothing waits on an approval")
    .expect_err("the file on disk cannot be loaded");
    assert!(workspace.settings_writes.lock().is_empty(), "no ask was minted");
    let said = error.message();
    assert!(
        said.contains("cannot be applied")
            && said.contains("failed to parse")
            && said.contains("fix the file and try again")
            && said.contains("restart"),
        "the facade names the same situation and both recoveries in the same words: {said}",
    );
    assert_eq!(
        fs::read_to_string(workspace.config_path()).expect("read the config"),
        unloadable,
        "nothing was written",
    );
}

/// **A spawn refused before the pool gives back what it wrote.** The id
/// it recorded returns to the store's own and a domain handle it created
/// goes, or the project reads live for ever and a boot resumes a
/// transcript that never existed.
#[tokio::test]
async fn a_refused_spawn_rolls_back_its_id_and_domain() {
    let dir = make_workspace_dir();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let slot = SessionSlot::orchestrator("Default", "forge");
    let previous = workspace
        .stored_session_id(slot.org(), slot.project(), slot.label())
        .expect("the store reads");
    let minted = workspace.record_spawn_id(&slot, previous.clone(), true);
    assert_ne!(previous.as_deref(), Some(minted.as_str()), "the spawn pinned a new id");
    workspace
        .domain_handles
        .lock()
        .insert(slot.clone(), Arc::new(Mutex::new(DomainSession::new(slot.clone(), None))));
    {
        let _rollback = SpawnRollback {
            workspace: Arc::clone(&workspace),
            slot: slot.clone(),
            stored: previous.clone(),
            prior_seat_state: None,
            domain_created: true,
            armed: true,
        };
    }
    assert_eq!(
        workspace.stored_session_id(slot.org(), slot.project(), slot.label()).expect("read"),
        previous,
        "the pinned id went back to the store's own",
    );
    assert!(
        !workspace.domain_handles.lock().contains_key(&slot),
        "the domain handle the spawn created went",
    );
}

/// **A real spawn refused by the loader between its id record and the
/// pool rolls all of it back.** The live config stays the valid one it
/// loaded; the file moves under it and no longer parses, so the bind's
/// own re-read refuses - the guarded return, not a hand-built guard.
/// The seat state goes back too: a refusal must not turn a cut-off turn
/// into a parked seat, or reopen one the reader shut.
#[tokio::test]
async fn a_spawn_refused_by_a_changed_config_rolls_back_its_id_and_domain() {
    use crate::store::sessions::SeatState;

    let dir = make_workspace_dir();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    workspace.seed_test_ready_account("Stargate");
    let slot = SessionSlot::orchestrator("Default", "forge");
    workspace.record_session_id(slot.org(), slot.project(), slot.label(), "previous-id");
    workspace.record_seat_state(&slot, SeatState::Working);
    let previous = workspace
        .stored_session_id(slot.org(), slot.project(), slot.label())
        .expect("the store reads");
    fs::write(forge_toml_path(dir.path()), "this is not toml [").expect("write the bad file");
    let Err(error) = workspace.get_agent_handle(
        SessionTarget::Default,
        SessionLaunchSettings::default(),
        &crate::protocol::SpawnRole::Orchestrator,
    ) else {
        panic!("the bind's re-read refuses an unparseable file")
    };
    assert!(error.to_string().contains("failed to parse"), "the loader's words: {error}");
    assert_eq!(
        workspace.stored_session_id(slot.org(), slot.project(), slot.label()).expect("read"),
        previous,
        "the pinned id went back to the store's own",
    );
    assert_eq!(
        workspace.stored_seat_state(&slot),
        Some(SeatState::Working),
        "the interrupted turn is still what the next boot reads",
    );
    assert!(
        !workspace.domain_handles.lock().contains_key(&slot),
        "the domain handle the spawn created went",
    );
    assert_eq!(
        workspace.gateway.bindings.binding_for("Default", "forge", "previous-id"),
        None,
        "the refused spawn leaves no gateway binding",
    );
    assert!(
        workspace.gateway.bindings.bind(
            "Default",
            "forge",
            "previous-id",
            AccountKey("Stargate".to_owned()),
        ),
        "the refused spawn leaves no closed tombstone: a later bind is accepted",
    );
    workspace.gateway.bindings.unbind("Default", "forge", "previous-id");
}

/// **A close that lands after the spawn's own write is not undone by
/// the rollback.** The restore only reverses the state the spawn wrote;
/// a newer decision - the reader closing the project mid-spawn - stands,
/// or the next heal attempt would reopen the project the reader shut.
#[test]
fn a_refused_spawn_does_not_undo_a_close_that_landed_after_its_write() {
    use crate::store::sessions::SeatState;

    let dir = tempdir().expect("tempdir");
    let (workspace, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_path_buf());
    workspace
        .install_db_for_test(crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"));
    let key = SessionSlot::orchestrator("TestOrg", "forge");
    workspace.record_session_id("TestOrg", "forge", "orchestrator", "id-1");
    workspace.record_seat_state(&key, SeatState::Working);

    {
        let _refused = SpawnRollback {
            workspace: Arc::clone(&workspace),
            slot: key.clone(),
            stored: Some("id-1".to_owned()),
            prior_seat_state: workspace.stored_seat_state(&key),
            domain_created: false,
            armed: true,
        };
        // The spawn's own write, then the reader's close landing while
        // the spawn is still building.
        workspace.write_seat_state(&key, SPAWNED_SEAT_STATE, true);
        workspace.record_seat_state(&key, SeatState::Closed);
    }

    assert_eq!(
        workspace.stored_seat_state(&key),
        Some(SeatState::Closed),
        "the close is newer than the spawn's write, so the rollback leaves it",
    );
}

/// **A rollback from another attempt never clears a committed root.**
/// The remembered documents root is written at launch commit, so an
/// armed `SpawnRollback` dropped for a refused or raced attempt leaves a
/// root another attempt committed for the same slot untouched.
#[test]
fn an_armed_spawn_rollback_does_not_clear_a_committed_documents_root() {
    let dir = tempdir().expect("tempdir");
    let (workspace, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_path_buf());
    let slot = SessionSlot::orchestrator("TestOrg", "rolled-back");
    workspace.remember_documents_root(&slot, Some("/committed/documents"));
    {
        let _rollback = SpawnRollback {
            workspace: Arc::clone(&workspace),
            slot: slot.clone(),
            stored: None,
            prior_seat_state: None,
            domain_created: false,
            armed: true,
        };
    }
    assert_eq!(
        workspace.remembered_documents_root(&slot),
        Some(PathBuf::from("/committed/documents")),
        "dropping an armed rollback leaves the committed remembered root in place",
    );
}

/// **A spawn refused before the pool-insert commit point leaves a
/// remembered documents root untouched.** The root is remembered only at
/// the commit, so the non-opening spawn refused on a `Closed` seat never
/// overwrites the root that seat already carries.
#[tokio::test]
async fn a_refused_spawn_leaves_the_remembered_documents_root_unchanged() {
    use crate::store::sessions::SeatState;

    let dir = tempdir().expect("tempdir");
    let project = tempdir().expect("project");
    let workspace = resume_workspace(dir.path(), project.path());
    let key = SessionSlot::orchestrator("Default", "forge");
    workspace.record_session_id("Default", "forge", "orchestrator", "existing-id");
    workspace.record_seat_state(&key, SeatState::Closed);
    workspace.remember_documents_root(&key, Some("/existing/documents"));
    let existing = Some(PathBuf::from("/existing/documents"));
    assert_eq!(
        workspace.remembered_documents_root(&key),
        existing,
        "the control: the seat carries a remembered root",
    );
    let (handle, _agent_rx) = Workspace::testing_stub_handle();
    workspace.install_test_spawn_handle(handle);

    let outcome = workspace.get_agent_handle_at_key(
        SessionTarget::Session(key.clone()),
        SessionLaunchSettings::default(),
        None,
        &crate::protocol::SpawnRole::Orchestrator,
        false,
        SpawnFreshness::Resume,
    );
    let Err(error) = outcome else {
        panic!("the non-opening spawn on a closed seat is refused");
    };
    assert!(
        matches!(
            error.downcast_ref::<WorkspaceError>(),
            Some(WorkspaceError::SeatClosedDuringSpawn { .. })
        ),
        "the refusal is the closed-seat one: {error:#}",
    );
    assert_eq!(
        workspace.remembered_documents_root(&key),
        existing,
        "a spawn refused before the commit point leaves the existing root alone",
    );
}

/// **A spawn refused before the launch commit sends its child no launch
/// command.** The binding is published and the child is launched only inside
/// the pool commit block, so a closed-seat refusal hands the child nothing.
#[tokio::test]
async fn a_refused_spawn_hands_its_child_no_launch_command() {
    use crate::store::sessions::SeatState;

    let dir = tempdir().expect("tempdir");
    let project = tempdir().expect("project");
    let workspace = resume_workspace(dir.path(), project.path());
    let key = SessionSlot::orchestrator("Default", "forge");
    workspace.record_session_id("Default", "forge", "orchestrator", "existing-id");
    workspace.record_seat_state(&key, SeatState::Closed);
    let (handle, mut agent_rx) = Workspace::testing_stub_handle();
    workspace.install_test_spawn_handle(handle);

    let outcome = workspace.get_agent_handle_at_key(
        SessionTarget::Session(key.clone()),
        SessionLaunchSettings::default(),
        None,
        &crate::protocol::SpawnRole::Orchestrator,
        false,
        SpawnFreshness::Resume,
    );
    let Err(error) = outcome else {
        panic!("the non-opening spawn on a closed seat is refused");
    };
    assert!(
        matches!(
            error.downcast_ref::<WorkspaceError>(),
            Some(WorkspaceError::SeatClosedDuringSpawn { .. })
        ),
        "the refusal is the closed-seat one: {error:#}",
    );
    assert!(agent_rx.try_recv().is_err(), "a refused spawn hands its child no launch command");
}

/// **A launch that fails reverts the gateway binding and answers the
/// minted teardown.** The binding is published before the child is
/// launched, so a launch error must undo exactly that publication - a
/// closed tombstone stays one - and mark the slot's teardown answered so
/// the slot does not read as still spawning.
#[tokio::test]
async fn a_failed_launch_reverts_the_binding_and_answers_the_teardown() {
    use crate::store::sessions::SeatState;

    let dir = tempdir().expect("tempdir");
    let project = tempdir().expect("project");
    let workspace = resume_workspace(dir.path(), project.path());
    let key = SessionSlot::orchestrator("Default", "forge");
    workspace.record_session_id("Default", "forge", "orchestrator", "dead-id");
    let (handle, agent_rx) = Workspace::testing_stub_handle();
    drop(agent_rx);
    workspace.install_test_spawn_handle(handle);
    workspace.gateway.seed_session_client_for_test("Default", "forge", "dead-id");

    let outcome = workspace.get_agent_handle_at_key(
        SessionTarget::Session(key.clone()),
        SessionLaunchSettings::default(),
        None,
        &crate::protocol::SpawnRole::Orchestrator,
        false,
        SpawnFreshness::Resume,
    );
    let Err(error) = outcome else {
        panic!("a launch whose dispatcher is gone fails the spawn");
    };
    assert!(
        error.to_string().contains("dispatcher shut down"),
        "the launch error names the dead dispatcher: {error}",
    );
    assert!(
        !workspace.gateway.has_session_client_for_test("Default", "forge", "dead-id"),
        "the failed launch forgets the session client",
    );
    assert_eq!(
        workspace.gateway.bindings.binding_for("Default", "forge", "dead-id"),
        None,
        "the published binding is reverted",
    );
    assert!(
        !workspace.gateway.bindings.is_closed("Default", "forge", "dead-id"),
        "an open triple stays open",
    );
    assert!(
        workspace.gateway.bindings.bind(
            "Default",
            "forge",
            "dead-id",
            AccountKey("Stargate".to_owned()),
        ),
        "a failed launch leaves no closed tombstone: a later bind is accepted",
    );
    workspace.gateway.bindings.unbind("Default", "forge", "dead-id");
    assert!(
        workspace.session_teardown(&key).is_none(),
        "the minted teardown signal is answered, so the slot does not read as still spawning",
    );
    assert!(workspace.pool.lock().get(&key).is_none(), "no pooled entry");
    assert!(
        !workspace.domain_handles.lock().contains_key(&key),
        "the domain handle the spawn created went",
    );
    assert_eq!(
        workspace
            .stored_session_id("Default", "forge", "orchestrator")
            .expect("store readable")
            .as_deref(),
        Some("dead-id"),
        "the recorded id is back to the store's own",
    );

    workspace.record_session_id("Default", "forge", "orchestrator", "reopened-id");
    workspace.record_seat_state(&key, SeatState::Closed);
    workspace.gateway.bindings.close("Default", "forge", "reopened-id");
    assert!(
        workspace.gateway.bindings.is_closed("Default", "forge", "reopened-id"),
        "precondition: the reopened id carries a closed tombstone",
    );
    workspace.gateway.seed_session_client_for_test("Default", "forge", "reopened-id");
    let (handle, agent_rx) = Workspace::testing_stub_handle();
    drop(agent_rx);
    workspace.install_test_spawn_handle(handle);

    let outcome = workspace.get_agent_handle_at_key(
        SessionTarget::Session(key.clone()),
        SessionLaunchSettings::default(),
        None,
        &crate::protocol::SpawnRole::Orchestrator,
        true,
        SpawnFreshness::Resume,
    );
    let Err(error) = outcome else {
        panic!("the reopening launch against a dead dispatcher fails the spawn");
    };
    assert!(
        error.to_string().contains("dispatcher shut down"),
        "the launch error names the dead dispatcher: {error}",
    );
    assert!(
        !workspace.gateway.has_session_client_for_test("Default", "forge", "reopened-id"),
        "the failed reopen launch forgets the session client",
    );
    assert!(
        workspace.gateway.bindings.is_closed("Default", "forge", "reopened-id"),
        "a failed reopen launch keeps the closed tombstone",
    );
    assert_eq!(
        workspace.gateway.bindings.binding_for("Default", "forge", "reopened-id"),
        None,
        "the reopened binding is reverted",
    );
    assert!(
        !workspace.gateway.bindings.bind(
            "Default",
            "forge",
            "reopened-id",
            AccountKey("Stargate".to_owned()),
        ),
        "the tombstone still refuses a late bind",
    );
    assert!(
        workspace.session_teardown(&key).is_none(),
        "the second minted teardown is answered too",
    );
    assert!(workspace.pool.lock().get(&key).is_none(), "no pooled entry");
    assert_eq!(
        workspace.stored_seat_state(&key),
        Some(SeatState::Closed),
        "the rollback restored the closed seat state",
    );
}

/// A candidate the loader refuses writes nothing and carries the loader's
/// own words, anchored at the key the save named.
#[tokio::test]
async fn an_invalid_settings_save_writes_nothing_and_names_the_key() {
    let dir = make_workspace_dir();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let path = workspace.config_path();
    let before = fs::read_to_string(&path).expect("read");
    let fingerprint = settings_fingerprint(&workspace);
    let edit = set_edit(
        &workspace,
        "orgs.Default.projects.forge.model",
        serde_json::json!("no-such-model"),
    );
    let error =
        workspace.save_settings(&fingerprint, &[edit]).expect_err("an unserved model is refused");
    match error {
        SettingsSaveError::Invalid { message, key_path } => {
            assert!(message.contains("no-such-model"), "the loader named the model: {message}");
            assert_eq!(
                key_path.as_deref(),
                Some("orgs.Default.projects.forge.model"),
                "the refusal is anchored at the edit",
            );
        }
        other => panic!("expected an invalid save, got {other:?}"),
    }
    assert_eq!(fs::read_to_string(&path).expect("read"), before, "the file did not move");
}

/// Renaming a project that has a live session is refused, and the
/// refusal names the session.
#[tokio::test]
async fn a_project_departure_with_a_live_session_is_refused() {
    let dir = make_workspace_dir();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    workspace.register_domain_session(SessionSlot::orchestrator("Default", "forge"), None);
    let fingerprint = settings_fingerprint(&workspace);
    let edit =
        set_edit(&workspace, "orgs.Default.projects.forge.name", serde_json::json!("elsewhere"));
    let error =
        workspace.save_settings(&fingerprint, &[edit]).expect_err("a live project is refused");
    match error {
        SettingsSaveError::Refused { message, .. } => {
            assert!(
                message.contains("Default/forge/orchestrator"),
                "the refusal named it: {message}"
            );
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
}

/// Renaming an account whose usage probe has not settled is refused
/// (#2681), and the refusal names the account. The org must keep
/// referencing a declared account, or the loader refuses the candidate
/// before the guard is reached.
#[tokio::test]
async fn an_account_departure_while_loading_is_refused() {
    let dir = make_workspace_dir();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let path = workspace.config_path();
    let before = fs::read_to_string(&path).expect("read");
    let fingerprint = settings_fingerprint(&workspace);
    let edit =
        set_edit(&workspace, "accounts.Stargate.display_name", serde_json::json!("Elsewhere"));
    let error =
        workspace.save_settings(&fingerprint, &[edit]).expect_err("a loading account is refused");
    match error {
        SettingsSaveError::Refused { message, .. } => {
            assert!(message.contains("Stargate"), "the refusal named it: {message}");
            assert!(message.contains("loading"), "the refusal said why: {message}");
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
    assert_eq!(fs::read_to_string(&path).expect("read"), before, "the file did not move");

    let rename =
        set_edit(&workspace, "accounts.Stargate.display_name", serde_json::json!("Stargate2"));
    let reference = set_edit(&workspace, "orgs.Default.accounts", serde_json::json!(["Stargate2"]));
    let error = workspace
        .save_settings(&fingerprint, &[reference, rename])
        .expect_err("a loading rename is refused");
    match error {
        SettingsSaveError::Refused { message, .. } => {
            assert!(message.contains("Stargate"), "the rename refusal named it: {message}");
            assert!(message.contains("loading"), "the rename refusal said why: {message}");
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
    assert_eq!(fs::read_to_string(&path).expect("read"), before, "the rename did not move it");
}

/// Removing an account whose usage probe has not settled is refused, and
/// the refusal names the account; the file is unchanged.
#[tokio::test]
async fn an_account_removal_departs_its_account() {
    let dir = make_workspace_dir();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let path = workspace.config_path();
    let before = fs::read_to_string(&path).expect("read");
    let fingerprint = settings_fingerprint(&workspace);

    let error = workspace
        .save_settings(&fingerprint, &[remove_edit("accounts.Stargate")])
        .expect_err("a loading account is refused");

    match error {
        SettingsSaveError::Refused { message, .. } => {
            assert!(message.contains("Stargate"), "the refusal named it: {message}");
            assert!(message.contains("loading"), "the refusal said why: {message}");
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
    assert_eq!(fs::read_to_string(&path).expect("read"), before, "the file did not move");
}

/// **The save retires the removed account in the pool at once.** The
/// watcher's reload is debounced, so a `/model` rebind or an unbound
/// request landing in that window must not select the account the save
/// just removed; a bound session still resolves its provider and env, and
/// the reload keeps the retirement.
#[tokio::test]
async fn a_model_rebind_after_an_account_removal_save_does_not_bind_the_removed_account() {
    let dir = tempdir().expect("tempdir");
    let project = tempdir().expect("project");
    let project_path = project.path().display().to_string();
    write_forge_toml(
        dir.path(),
        "Default",
        &["Stargate", "Qwen4"],
        "",
        &[("forge", &project_path, Some("claude-sonnet-5"))],
        &[
            ("Stargate", "t", &["claude-sonnet-5"], "anthropic", None),
            ("Qwen4", "t2", &["claude-sonnet-5", "claude-opus-5"], "anthropic", None),
        ],
    );
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("workspace"));
    workspace.seed_test_ready_account("Stargate");
    workspace.seed_test_ready_account("Qwen4");
    workspace.seed_test_gateway_ready(true);
    assert!(
        workspace.gateway.bindings.bind(
            "Default",
            "forge",
            "seg",
            AccountKey("Stargate".to_owned()),
        ),
        "the fixture binds the segment to Stargate",
    );
    let stargate = AccountKey("Stargate".to_owned());
    let qwen = AccountKey("Qwen4".to_owned());

    let fingerprint = settings_fingerprint(&workspace);
    let edits = [
        remove_edit("accounts.Qwen4"),
        set_edit(&workspace, "orgs.Default.accounts", serde_json::json!(["Stargate"])),
    ];
    workspace.save_settings(&fingerprint, &edits).expect("the removal save lands");

    assert!(
        !workspace.accounts.ordered_account_keys().contains(&qwen),
        "the removed account leaves the declared order as soon as the save lands",
    );
    assert!(
        workspace.accounts.provider_and_env(&qwen).is_some(),
        "a bound session still resolves the removed account's provider and env",
    );
    assert!(
        workspace.accounts.provider_and_env(&stargate).is_some(),
        "the surviving account still resolves",
    );
    assert_eq!(
        workspace.gateway.rebind_session_for_model("Default", "forge", "seg", "claude-opus-5"),
        forge_gateway::forward::ModelRebind::NoDeclarer,
        "without the fix the bound segment would rebound to the removed account",
    );
    assert_eq!(
        workspace.gateway.rebind_session_for_model("Default", "forge", "unbound", "claude-opus-5"),
        forge_gateway::forward::ModelRebind::NoDeclarer,
        "an unbound segment is not bound to the removed account either",
    );
    assert!(
        matches!(
            workspace.gateway.select_for("Default", "claude-opus-5"),
            Err(forge_gateway::forward::SelectFailure::NoEligibleAccount { .. })
        ),
        "a selection in the save-to-reload window does not pick the removed account",
    );

    workspace.reload_config().expect("the reload carries the retirement");

    assert!(
        !workspace.accounts.ordered_account_keys().contains(&qwen),
        "the reload keeps the removed account out of the declared order",
    );
    assert!(
        workspace.accounts.provider_and_env(&qwen).is_some(),
        "the bound session still resolves the removed account after the reload",
    );
    assert!(
        matches!(
            workspace.gateway.select_for("Default", "claude-opus-5"),
            Err(forge_gateway::forward::SelectFailure::NoEligibleAccount { .. })
        ),
        "selection after the reload does not pick the removed account",
    );
    assert_eq!(
        workspace.gateway.rebind_session_for_model("Default", "forge", "seg", "claude-opus-5"),
        forge_gateway::forward::ModelRebind::NoDeclarer,
        "a rebind after the reload does not bind the removed account",
    );
}

/// **A save keeps the file's mode.** `forge.toml` holds every account,
/// Slack, Gotify and System One token, and the temp file must not land
/// its own 0644 over the operator's 0600.
#[cfg(unix)]
#[test]
fn a_settings_write_keeps_the_files_mode() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("forge.toml");
    std::fs::write(&path, "a = 1\n").expect("write");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    write_atomically(&path, "a = 2\n", None).expect("write atomically");
    let mode = std::fs::metadata(&path).expect("metadata").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "the config keeps the mode the operator gave it");
    assert_eq!(std::fs::read_to_string(&path).expect("read"), "a = 2\n");
}

/// **The file is re-read after the temp exists and before the rename.**
/// A fingerprint that no longer matches refuses, and the file is
/// untouched.
#[test]
fn a_write_refuses_a_file_that_moved_before_the_rename() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("forge.toml");
    std::fs::write(&path, "a = 1\n").expect("write");
    let refusal = write_atomically(&path, "a = 2\n", Some("not-the-file"));
    assert!(matches!(refusal, Err(WriteRefusal::Stale)), "{refusal:?}");
    assert_eq!(std::fs::read_to_string(&path).expect("read"), "a = 1\n", "the file did not move");
}

/// **A symlinked config stays a link.** The write goes through to the
/// target rather than replacing the link with a regular file.
#[cfg(unix)]
#[test]
fn a_settings_write_follows_a_symlinked_config() {
    let dir = tempfile::tempdir().expect("tempdir");
    let target = dir.path().join("real.toml");
    let link = dir.path().join("forge.toml");
    std::fs::write(&target, "a = 1\n").expect("write");
    std::os::unix::fs::symlink(&target, &link).expect("symlink");
    write_atomically(&link, "a = 2\n", None).expect("write atomically");
    assert!(
        std::fs::symlink_metadata(&link).expect("metadata").file_type().is_symlink(),
        "the config is still a symlink",
    );
    assert_eq!(std::fs::read_to_string(&target).expect("read"), "a = 2\n");
}

/// **The account guard refuses only an entry the save drops.** A save
/// that keeps the loading account is the positive control the guard's
/// own test needs: a guard that refused everything would pass that test
/// and fail this one.
#[tokio::test]
async fn an_unrelated_save_while_an_account_loads_is_written() {
    let dir = make_workspace_dir();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let fingerprint = settings_fingerprint(&workspace);
    let edit = set_edit(&workspace, "usage.poll_seconds", serde_json::json!(120));
    workspace.save_settings(&fingerprint, &[edit]).expect("a save that keeps the account writes");
    let saved = fs::read_to_string(workspace.config_path()).expect("read");
    assert!(saved.contains("poll_seconds = 120"), "the value landed: {saved}");
}

/// A bound port is stored but named restart-only; the socket is never
/// rebound on a reload.
#[tokio::test]
async fn a_changed_port_is_reported_restart_only_and_stored() {
    let dir = make_workspace_dir();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let mut raw = fs::read_to_string(forge_toml_path(dir.path())).expect("read");
    raw.push_str("\n[server]\nport = 49321\n");
    fs::write(forge_toml_path(dir.path()), raw).expect("write with the new port");

    let reload = workspace.reload_config().expect("the new file is valid");

    assert!(
        reload.restart_only.iter().any(|key| key == "server.port"),
        "the new port needs a restart: {reload:?}",
    );
    assert!(
        !reload.changed.iter().any(|key| key.starts_with("server.")),
        "a port change is not a live server change: {reload:?}",
    );
    assert_eq!(
        workspace.server_config().port,
        49321,
        "the value is stored even though the bound socket keeps the old one",
    );
}

/// A snapshot a reader took before the reload keeps the values it read;
/// the next reader sees the new config.
#[tokio::test]
async fn a_config_snapshot_taken_before_a_reload_keeps_its_values() {
    let dir = make_workspace_dir_declaring_model();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let before = workspace.config_arc();

    write_forge_toml(
        dir.path(),
        "Default",
        &["Personal"],
        "",
        &[("forge", "~/Projects/forge", Some("claude-opus-5"))],
        &[("Personal", "t", &["claude-opus-5"], "anthropic", None)],
    );

    workspace.reload_config().expect("the new file is valid");

    assert_eq!(
        before.projects[0].model.as_deref(),
        Some("deepseek-v4.1-flash"),
        "a spawn already reading the old config keeps what it read",
    );
    assert_eq!(
        workspace.config_arc().projects[0].model.as_deref(),
        Some("claude-opus-5"),
        "the next reader gets the new value",
    );
}

/// `[dictate]`'s derived state is built once at boot, so an edit is
/// stored and named restart-only rather than reported as live.
#[tokio::test]
async fn a_dictate_change_is_restart_only() {
    let dir = make_workspace_dir();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let mut raw = fs::read_to_string(forge_toml_path(dir.path())).expect("read");
    raw.push_str("\n[dictate]\nenabled = true\n");
    fs::write(forge_toml_path(dir.path()), raw).expect("write");

    let reload = workspace.reload_config().expect("the new file is valid");

    assert!(reload.restart_only.iter().any(|key| key.starts_with("dictate.")), "{reload:?}");
    assert!(!reload.changed.iter().any(|key| key.starts_with("dictate.")), "{reload:?}");
}

/// A reload that did not move the gateway's rotation numbers must not
/// rebuild the rotation state: an unrelated edit cannot make a cooling
/// account eligible again.
#[tokio::test]
async fn an_unrelated_reload_keeps_the_live_rotation_state() {
    let dir = make_workspace_dir();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let account = forge_gateway::AccountKey("Stargate".to_owned());
    let registration = forge_gateway::binding::Registration {
        org: "Default".to_owned(),
        project: "forge".to_owned(),
        session: "s".to_owned(),
        account: account.clone(),
        provider: forge_primitives::account::Provider::Anthropic,
    };
    workspace.gateway.bindings.register(
        &registration,
        "http://127.0.0.1:1",
        &std::collections::HashMap::new(),
    );
    let reset = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs()
        + 3_600;
    workspace.gateway.report_rate_limit("Default", "forge", "s", Some(reset));
    assert!(workspace.gateway.is_cooling(&account), "the fixture cools the account");

    let mut raw = fs::read_to_string(forge_toml_path(dir.path())).expect("read");
    raw.push_str("\n[documents]\nmax_size_mib = 11\n");
    fs::write(forge_toml_path(dir.path()), raw).expect("write");
    workspace.reload_config().expect("the new file is valid");
    assert!(
        workspace.gateway.is_cooling(&account),
        "a reload outside [gateway] leaves the live cooldown alone",
    );

    let mut raw = fs::read_to_string(forge_toml_path(dir.path())).expect("read");
    raw.push_str("\n[gateway]\nport = 49322\n");
    fs::write(forge_toml_path(dir.path()), raw).expect("write");
    workspace.reload_config().expect("the new file is valid");
    assert!(
        workspace.gateway.is_cooling(&account),
        "a restart-only gateway port is not a move of the rotation numbers",
    );

    let mut raw = fs::read_to_string(forge_toml_path(dir.path())).expect("read");
    raw = raw.replace("port = 49322", "port = 49322\nstreak_count = 7");
    fs::write(forge_toml_path(dir.path()), raw).expect("write");
    workspace.reload_config().expect("the new file is valid");
    assert!(
        !workspace.gateway.is_cooling(&account),
        "a reload that moved the numbers replaces the rotation state",
    );
}

/// The parity check is what stops a spawn accepting a resolution that
/// straddled a reload: an odd generation is a swap in progress, so an
/// equal-but-odd pair is not a settled read.
#[test]
fn a_resolution_must_start_and_end_on_a_settled_generation() {
    assert!(Workspace::resolution_held(4, 4), "an even, unchanged pair held");
    assert!(!Workspace::resolution_held(4, 6), "a completed reload invalidates it");
    assert!(
        !Workspace::resolution_held(5, 5),
        "an odd generation is a swap in progress, not a settled read",
    );
    assert!(!Workspace::resolution_held(5, 6), "a start mid-swap is never settled");
}

#[tokio::test]
async fn new_for_test_keeps_the_store_and_lock_under_the_tempdir() {
    let dir = make_workspace_dir();
    let _workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    // The test constructor redirects redb into the config dir's own
    // tempdir, so no test ever opens the real machine store (#392).
    let base = dir.path().join("app-support");
    let redirected = store_path(&base, dir.path());
    assert!(redirected.exists(), "new_for_test opens redb under the tempdir app-support base");
    // Everything under the app-support base follows the same
    // redirect as redb, so a test run leaves the real directory
    // untouched.
    assert!(
        base.join("locks").is_dir(),
        "new_for_test takes the single-instance lock under the tempdir base",
    );
}

#[tokio::test]
async fn distinct_targets_pool_distinct_entries() {
    let dir = tempdir().expect("tempdir");
    write_forge_toml(
        dir.path(),
        "Default",
        &["Stargate"],
        "",
        &[
            ("forge", "~/Projects/forge", Some("claude-sonnet-5")),
            ("dotfiles", "~/Projects/dotfiles", Some("claude-sonnet-5")),
        ],
        &[("Stargate", "t", &["claude-sonnet-5"], "anthropic", None)],
    );
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    workspace.seed_test_ready_account("Stargate");
    let settings = SessionLaunchSettings::default();

    let handle1 = workspace
        .get_agent_handle(
            SessionTarget::Default,
            settings.clone(),
            &crate::protocol::SpawnRole::Orchestrator,
        )
        .expect("default");
    let handle2 = workspace
        .get_agent_handle(
            SessionTarget::Default,
            settings.clone(),
            &crate::protocol::SpawnRole::Orchestrator,
        )
        .expect("default again");
    assert!(Arc::ptr_eq(&handle1, &handle2), "expected pool hit for repeated Default target");
    assert_eq!(workspace.pool.lock().len(), 1, "Default is idempotent");

    // `Default` is the alphabetically-first project, which is
    // `dotfiles`; this names the other one so the targets stay
    // distinct.
    let _ = workspace
        .get_agent_handle(
            SessionTarget::Named("forge".to_owned()),
            settings,
            &crate::protocol::SpawnRole::Orchestrator,
        )
        .expect("named");
    assert_eq!(workspace.pool.lock().len(), 2, "a distinct target adds a pool entry");
}

#[tokio::test]
async fn shutdown_drains_pool() {
    let dir = make_workspace_dir();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    workspace.seed_test_ready_account("Stargate");
    let handle = workspace
        .get_agent_handle(
            SessionTarget::Default,
            SessionLaunchSettings::default(),
            &crate::protocol::SpawnRole::Orchestrator,
        )
        .expect("default");

    // Pool has one entry going in.
    assert_eq!(workspace.pool.lock().len(), 1);

    // Shutdown consumes self and must return. Drops `command_senders`,
    // which closes each `SessionTask`'s command channel; the spawned
    // task then exits and drops its `handle` clone.
    workspace.shutdown().await;

    // The spawned `SessionTask` exits asynchronously after its
    // command channel closes; yield to let it run to completion
    // so the final `handle` drop is observable in `strong_count`.
    for _ in 0..16 {
        tokio::task::yield_now().await;
        if Arc::strong_count(&handle) == 1 {
            break;
        }
    }
    assert_eq!(Arc::strong_count(&handle), 1);
}

/// The wait reads every slot's own answer: one that fired counts as
/// done however late in the budget it did, and only the slot that
/// never answered is named - which is what makes a non-empty answer
/// mean "a tree may be left", never "this one was slow".
#[tokio::test]
async fn shutdown_names_only_the_sessions_that_did_not_answer() {
    let dir = make_workspace_dir();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let answered = SessionSlot::new("org", "proj", "answered");
    let silent = SessionSlot::new("org", "proj", "silent");
    let firing = workspace.mint_session_teardown(&answered).expect("a mint before shutdown");
    let _held = workspace.mint_session_teardown(&silent).expect("a second mint");
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        let _ = firing.send_replace(true);
    });

    let unready = workspace.shutdown_within(std::time::Duration::from_millis(400)).await;

    assert_eq!(unready, vec![silent], "only the slot that never answered is named");
}

/// A released session's entry survives the release: the task it
/// belongs to is still exiting, and a shutdown that started after the
/// gesture must still wait for that exit.
#[tokio::test]
async fn a_released_session_is_still_awaited_by_a_shutdown() {
    let dir = make_workspace_dir();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let slot = SessionSlot::new("org", "proj", "released");
    let _held = workspace.mint_session_teardown(&slot).expect("a mint before shutdown");
    workspace.release_session(&slot);

    let unready = workspace.shutdown_within(std::time::Duration::from_millis(200)).await;

    assert_eq!(unready, vec![slot], "the released slot is still one the exit waits on");
}

/// **Every ask a session was holding ends when the session does.** The
/// blocked tool handlers are detached control tasks, so their own drop
/// guards never fire on a session stop; without this sweep the entries
/// stay in the registries, `pending_asks` keeps drawing them, and a
/// reused label inherits what the previous occupant raised.
#[tokio::test]
async fn a_session_stop_ends_every_tool_ask_it_was_holding() {
    let dir = make_workspace_dir();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let slot = SessionSlot::new("org", "proj", "stops");

    let ask = forge_primitives::settings::SettingsWriteAsk {
        id: uuid::Uuid::new_v4(),
        edits: vec![forge_primitives::settings::SettingsWriteChange {
            key: "sessions.heal_attempts".to_owned(),
            current: serde_json::json!(2),
            proposed: serde_json::json!(4),
            unset: false,
            removed: false,
        }],
    };
    let (settings_id, mut settings) = workspace.register_settings_write(&slot, ask);
    let (vault_id, mut vault) = workspace.vault_asks.register(
        &slot,
        forge_primitives::vault::VaultDraft::new(
            forge_primitives::vault::VaultTool::Search,
            "search for 'bank'",
        ),
        false,
    );
    let (_draft_id, mut slack) = workspace.slack.register_slack_draft(
        &slot,
        forge_primitives::slack::SlackDraft {
            id: uuid::Uuid::new_v4(),
            workspace: "acme".to_owned(),
            conversation: "C1".to_owned(),
            conversation_label: "#acme".to_owned(),
            thread_ts: None,
            text: "hello".to_owned(),
            operation: forge_primitives::slack::SlackDraftOperation::Post,
            thread: None,
            tagged: Vec::new(),
        },
    );
    let (document_id, mut document) = workspace.register_document_hand_off(
        &slot,
        "/proj/docs/plan.md",
        true,
        "approve the plan before I cut it",
    );
    assert_eq!(workspace.pending_asks(&slot).len(), 4, "the control: four asks are parked");

    workspace.release_session(&slot);

    assert!(workspace.pending_asks(&slot).is_empty(), "the seat holds nothing after the stop");
    assert!(!workspace.settings_write_waiting(settings_id, &slot), "the write is gone");
    assert!(!workspace.vault_asks.is_waiting(vault_id, &slot), "the vault call is gone");
    assert_eq!(workspace.slack.held_drafts().len(), 0, "the draft is gone");
    assert!(!workspace.document_handoff_waiting(document_id, &slot), "the hand-off is gone");
    for (ended, name) in [
        (
            matches!(settings.try_recv(), Err(tokio::sync::oneshot::error::TryRecvError::Closed)),
            "settings write",
        ),
        (
            matches!(vault.try_recv(), Err(tokio::sync::oneshot::error::TryRecvError::Closed)),
            "vault call",
        ),
        (
            matches!(slack.try_recv(), Err(tokio::sync::oneshot::error::TryRecvError::Closed)),
            "Slack draft",
        ),
        (
            matches!(
                document.try_recv(),
                Ok(forge_primitives::document::DocumentHandOffEnding::Abandoned)
            ),
            "document hand-off",
        ),
    ] {
        assert!(ended, "the blocked {name} handler is released, not left waiting");
    }
}

/// One deadline for the whole drain, not one per session: two silent
/// sessions come back together inside a single budget. A fresh timeout
/// per receiver would spend the budget twice and red the elapsed bound.
#[tokio::test]
async fn a_shutdown_spends_one_budget_across_every_session() {
    let dir = make_workspace_dir();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let first = SessionSlot::new("org", "proj", "first");
    let second = SessionSlot::new("org", "proj", "second");
    let _first = workspace.mint_session_teardown(&first).expect("a mint before shutdown");
    let _second = workspace.mint_session_teardown(&second).expect("a second mint");

    let started = tokio::time::Instant::now();
    let unready = workspace.shutdown_within(std::time::Duration::from_millis(300)).await;
    let elapsed = started.elapsed();

    assert_eq!(unready.len(), 2, "both silent sessions are named: {unready:?}");
    assert!(
        elapsed < std::time::Duration::from_millis(450),
        "one budget for the drain, not one per session: it took {elapsed:?}"
    );
}

/// Once a shutdown has begun, no session can mint its teardown signal -
/// which is the door a spawn would have to get through to sit outside
/// the drain.
#[tokio::test]
async fn no_session_can_mint_once_a_shutdown_began() {
    let dir = make_workspace_dir();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    assert!(workspace.shutdown_within(std::time::Duration::from_millis(50)).await.is_empty());

    let after = workspace.mint_session_teardown(&SessionSlot::new("org", "proj", "late"));

    assert!(after.is_none(), "a mint after the gate went up is refused");
    assert!(workspace.is_shutting_down(), "and the gate is what refuses it");
}

#[tokio::test]
async fn get_agent_handle_named_unknown_errors() {
    let dir = tempdir().expect("tempdir");
    write_forge_toml(
        dir.path(),
        "Default",
        &["Stargate"],
        "",
        &[("forge", "~/Projects/forge", None)],
        &[("Stargate", "t", &["claude-sonnet-5"], "anthropic", None)],
    );

    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let result = workspace.get_agent_handle(
        SessionTarget::Named("nonexistent".to_owned()),
        SessionLaunchSettings::default(),
        &crate::protocol::SpawnRole::Orchestrator,
    );
    let Err(err) = result else { panic!("unknown project name should error") };
    let err_string = format!("{err}");
    assert!(
        err_string.contains("nonexistent"),
        "error should mention the project name; got: {err_string}"
    );
}

fn make_workspace_dir_with_two_accounts() -> tempfile::TempDir {
    let dir = tempdir().expect("tempdir");
    write_forge_toml(
        dir.path(),
        "Default",
        &["Stargate", "Gateway"],
        "",
        &[("forge", "~/Projects/forge", Some("claude-sonnet-5"))],
        &[
            ("Stargate", "t", &["claude-sonnet-5"], "anthropic", None),
            ("Gateway", "t", &["claude-sonnet-5"], "anthropic", None),
        ],
    );
    dir
}

/// **The retired tables are dropped on the store's next open, with no
/// copy into `sessions` and no grace window.** `dynamic_workers`
/// (threads, before they moved onto `sessions`), `model_catalog` (the
/// OpenRouter catalog cache) and `settings` (the one-row override a
/// spinner that left the core wrote) have no live owner, and a
/// pre-retirement store is unsupported, so every row one still holds is
/// deliberately lost. A synthetic pre-retirement store (both migrations
/// stamped, all three retired tables seeded) opens cleanly, comes up
/// without the three tables, and keeps its live rows; a keyable thread
/// row is deleted rather than copied onto `sessions`, its same-label
/// occupant row keeps its id and gains no args, and a thread row the old
/// sweep could not key because its project left the config does not
/// hold the table around. The boot records the drop with its row counts
/// and thread keys, and a second boot neither drops nor compacts again.
#[tokio::test]
async fn booting_drops_the_retired_store_tables() {
    let dir = make_workspace_dir_with_two_accounts();
    let app_support = dir.path().join("app-support");
    fs::create_dir_all(&app_support).expect("app-support dir");
    let db_path = store_path(&app_support, dir.path());
    fs::create_dir_all(db_path.parent().expect("the stores dir")).expect("stores dir");
    let config = crate::config::load_from_dir(dir.path()).expect("load config");
    let project_key = forge_userdata::catalog::scan::project_key_for_directory(Some(
        &config.projects[0].path.to_string_lossy(),
    ));
    let db = crate::store::Db::open(&db_path).expect("open db");
    {
        let txn = db.database().begin_write().expect("begin");
        {
            // Both reserved-label migrations are stamped, so the drop
            // is the boot's only retired-table work; the live rows
            // carry a seat state, so the seat-state seed skips them.
            let mut versions = txn.open_table(crate::store::MIGRATION_VERSIONS).expect("versions");
            versions
                .insert(
                    crate::store::reserved_label::RESERVED_LABEL_MIGRATION,
                    "2026-12-08T17:27:51Z",
                )
                .expect("stamp v1");
            versions
                .insert(crate::store::reserved_label::LEAD_FORMS_MIGRATION, "2026-12-09T17:27:51Z")
                .expect("stamp v2");
        }
        {
            let mut dynamic = txn
                .open_table(redb::TableDefinition::<(&str, &str), &[u8]>::new("dynamic_workers"))
                .expect("open the retired thread table");
            // A decodable thread row for a configured project: the old
            // copy would have copied it onto `sessions`, and this
            // build must delete it instead.
            let keyable = serde_json::to_vec(&serde_json::json!({
                "project_key": project_key,
                "label": "keyable",
                "charter": "mind the queues",
                "kick": null,
                "resume_kick": null,
                "interactive": false,
            }))
            .expect("keyable thread bytes");
            dynamic
                .insert((project_key.as_str(), "keyable"), keyable.as_slice())
                .expect("plant a keyable thread row");
            // A second keyable row under a label no session occupies: a
            // copy that only writes where the label is vacant must
            // still leave no trace.
            let vacant = serde_json::to_vec(&serde_json::json!({
                "project_key": project_key,
                "label": "vacant",
                "charter": "mind the queues",
                "kick": null,
                "resume_kick": null,
                "interactive": false,
            }))
            .expect("vacant thread bytes");
            dynamic
                .insert((project_key.as_str(), "vacant"), vacant.as_slice())
                .expect("plant a keyable thread row with no session twin");
            // A decodable row whose project no configured identity can
            // key: the old sweep read it and left it, and with it the
            // table, in place.
            let unkeyable = serde_json::to_vec(&serde_json::json!({
                "project_key": "a-project-the-config-no-longer-names",
                "label": "steward",
                "charter": "mind the queues",
                "kick": null,
                "resume_kick": null,
                "interactive": false,
            }))
            .expect("unkeyable thread bytes");
            dynamic
                .insert(("a-project-the-config-no-longer-names", "steward"), unkeyable.as_slice())
                .expect("plant an unkeyable thread row");
        }
        {
            let mut catalog = txn
                .open_table(redb::TableDefinition::<&str, &[u8]>::new("model_catalog"))
                .expect("open the retired catalog table");
            catalog
                .insert("https://openrouter.ai/api/v1", b"cached".as_slice())
                .expect("plant a cached catalog row");
        }
        {
            let mut settings = txn
                .open_table(redb::TableDefinition::<&str, &[u8]>::new("settings"))
                .expect("open the retired settings table");
            settings.insert("spinner", b"braille".as_slice()).expect("plant the setting row");
        }
        txn.commit().expect("commit the retired tables");
    }
    crate::store::sessions::put(
        &db,
        &crate::store::sessions::SessionRecord {
            org: "Default".to_owned(),
            project: "forge".to_owned(),
            label: "survivor".to_owned(),
            session_id: Some("survivor-id".to_owned()),
            charter: None,
            kick: None,
            resume_kick: None,
            interactive: None,
            seat_state: Some(crate::store::sessions::SeatState::Idle),
            is_git_repo: None,
            cwd: None,
            engine: None,
        },
    )
    .expect("seed a live row the drop must not touch");
    crate::store::sessions::put(
        &db,
        &crate::store::sessions::SessionRecord {
            org: "Default".to_owned(),
            project: "forge".to_owned(),
            label: "keyable".to_owned(),
            session_id: Some("keyable-id".to_owned()),
            charter: None,
            kick: None,
            resume_kick: None,
            interactive: None,
            seat_state: Some(crate::store::sessions::SeatState::Idle),
            is_git_repo: None,
            cwd: None,
            engine: None,
        },
    )
    .expect("seed the released build's same-label occupant row");
    drop(db);

    let (workspace, logged) = boot_capturing(dir.path());
    assert!(logged.contains("retired_tables_dropped"), "the boot records the irreversible drop");
    let fields = logged.fields_for("retired_tables_dropped").expect("the drop's fields");
    assert!(
        fields.contains("(\"dynamic_workers\", Some(3))")
            && fields.contains("(\"model_catalog\", Some(1))")
            && fields.contains("(\"settings\", Some(1))"),
        "the record names every dropped table with the rows it held: {fields}",
    );
    assert!(
        fields.contains("a-project-the-config-no-longer-names")
            && fields.contains("keyable")
            && fields.contains("vacant"),
        "the record names every thread key it destroyed: {fields}",
    );
    let guard = workspace.db.lock();
    let db = guard.as_ref().expect("the boot's own store");
    let surviving = crate::store::sessions::get(db, "Default", "forge", "survivor")
        .expect("read the live row")
        .expect("a live row survives the drop");
    assert_eq!(surviving.session_id.as_deref(), Some("survivor-id"), "with its occupant untouched");
    let twin = crate::store::sessions::get(db, "Default", "forge", "keyable")
        .expect("read the same-label occupant row")
        .expect("the occupant row survives its thread table's drop");
    assert_eq!(
        twin.session_id.as_deref(),
        Some("keyable-id"),
        "the occupant id is not blanked by the drop",
    );
    assert_eq!(
        twin.charter, None,
        "and the retired args are not merged onto it: nothing is copied out of the table",
    );
    assert!(
        crate::store::sessions::get(db, "Default", "forge", "vacant")
            .expect("read the vacant-label thread's row")
            .is_none(),
        "a keyable thread row with no session twin is deleted, not copied onto `sessions`",
    );
    let txn = db.database().begin_read().expect("read");
    for (name, opened) in [
        (
            "dynamic_workers",
            txn.open_table(redb::TableDefinition::<(&str, &str), &[u8]>::new("dynamic_workers"))
                .err(),
        ),
        (
            "model_catalog",
            txn.open_table(redb::TableDefinition::<&str, &[u8]>::new("model_catalog")).err(),
        ),
        ("settings", txn.open_table(redb::TableDefinition::<&str, &[u8]>::new("settings")).err()),
    ] {
        assert!(
            matches!(opened, Some(redb::TableError::TableDoesNotExist(_))),
            "the boot drops the retired `{name}` table: {opened:?}",
        );
    }
    drop(txn);
    assert!(
        matches!(
            crate::store::drop_retired_tables(db).expect("read the marker"),
            crate::store::RetiredTables::Settled
        ),
        "the first boot itself compacted and recorded the reclaim",
    );
    drop(guard);
    drop(workspace);

    let (workspace, logged) = boot_capturing(dir.path());
    assert!(
        !logged.contains("retired_tables_dropped"),
        "a settled store does not drop the tables again",
    );
    let guard = workspace.db.lock();
    let db = guard.as_ref().expect("the second boot's store");
    assert!(
        matches!(
            crate::store::drop_retired_tables(db).expect("read the marker"),
            crate::store::RetiredTables::Settled
        ),
        "the boot recorded the compaction, so the marker reads settled",
    );
    drop(guard);
    drop(workspace);
}

/// **A fresh store's first boot drops the empty thread table the
/// reserved-label postcondition creates, and settles.** The zero count
/// is what separates that no-op from a real pre-retirement loss in the
/// boot's record, and the marker must end settled so no later boot
/// probes again.
#[test]
fn booting_a_fresh_store_drops_the_empty_thread_table_once() {
    let dir = make_workspace_dir_with_two_accounts();
    let (workspace, logged) = boot_capturing(dir.path());
    assert!(logged.contains("retired_tables_dropped"), "the empty table is dropped");
    let fields = logged.fields_for("retired_tables_dropped").expect("the drop's fields");
    assert!(
        fields.contains("dynamic_workers") && fields.contains("Some(0)"),
        "the record carries the zero-row thread table: {fields}",
    );
    let guard = workspace.db.lock();
    let db = guard.as_ref().expect("the boot's own store");
    let txn = db.database().begin_read().expect("read");
    assert!(
        matches!(
            txn.open_table(redb::TableDefinition::<(&str, &str), &[u8]>::new("dynamic_workers",))
                .err(),
            Some(redb::TableError::TableDoesNotExist(_))
        ),
        "the empty table does not linger behind the marker",
    );
    drop(txn);
    assert!(
        matches!(
            crate::store::drop_retired_tables(db).expect("read the marker"),
            crate::store::RetiredTables::Settled
        ),
        "the boot recorded the compaction, so the marker reads settled",
    );
    drop(guard);
    drop(workspace);
}

/// **A boot that finds the retirement awaiting compaction settles it.**
/// An earlier boot dropped the tables and died before recording the
/// reclaim; the next boot compacts and records it, and logs no second
/// drop.
#[test]
fn booting_settles_an_owed_compaction() {
    let dir = make_workspace_dir_with_two_accounts();
    let app_support = dir.path().join("app-support");
    fs::create_dir_all(app_support.join("stores")).expect("stores dir");
    let db_path = store_path(&app_support, dir.path());
    let db = crate::store::Db::open(&db_path).expect("open db");
    {
        // The owed marker can only exist on a store whose reserved-label
        // passes already ran, so they are stamped alongside it.
        let txn = db.database().begin_write().expect("begin");
        {
            let mut versions = txn.open_table(crate::store::MIGRATION_VERSIONS).expect("versions");
            versions
                .insert(
                    crate::store::reserved_label::RESERVED_LABEL_MIGRATION,
                    "2026-12-08T17:27:51Z",
                )
                .expect("stamp v1");
            versions
                .insert(crate::store::reserved_label::LEAD_FORMS_MIGRATION, "2026-12-09T17:27:51Z")
                .expect("stamp v2");
            versions
                .insert(
                    crate::store::RETIRED_TABLES_MIGRATION,
                    crate::store::RETIRED_TABLES_AWAITING_COMPACTION,
                )
                .expect("plant the owed marker");
        }
        txn.commit().expect("commit");
    }
    drop(db);

    let (workspace, logged) = boot_capturing(dir.path());
    assert!(!logged.contains("retired_tables_dropped"), "nothing was dropped on this boot");
    assert!(!logged.contains("retired_tables_compact_failed"), "the owed compaction succeeds");
    let guard = workspace.db.lock();
    let db = guard.as_ref().expect("the boot's own store");
    assert!(
        matches!(
            crate::store::drop_retired_tables(db).expect("read the marker"),
            crate::store::RetiredTables::Settled
        ),
        "the boot compacted and recorded the reclaim",
    );
    drop(guard);
    drop(workspace);
}

/// **The retired model-lifecycle tables are dropped on the store's next
/// open and the marker settles.** `dictate_active` (the runtime pick),
/// `bench_results` and `speaking_bench_results` (the server-side benches)
/// have no live owner and their own migration key, so a boot that carries
/// them drops them with their row counts, compacts and records the
/// reclaim.
#[tokio::test]
async fn booting_drops_the_retired_dictate_tables() {
    let dir = make_workspace_dir_with_two_accounts();
    let app_support = dir.path().join("app-support");
    fs::create_dir_all(app_support.join("stores")).expect("stores dir");
    let db_path = store_path(&app_support, dir.path());
    let db = crate::store::Db::open(&db_path).expect("open db");
    {
        let txn = db.database().begin_write().expect("begin");
        {
            let mut versions = txn.open_table(crate::store::MIGRATION_VERSIONS).expect("versions");
            versions
                .insert(
                    crate::store::reserved_label::RESERVED_LABEL_MIGRATION,
                    "2026-12-08T17:27:51Z",
                )
                .expect("stamp v1");
            versions
                .insert(crate::store::reserved_label::LEAD_FORMS_MIGRATION, "2026-12-09T17:27:51Z")
                .expect("stamp v2");
        }
        {
            let mut active = txn
                .open_table(redb::TableDefinition::<&str, &[u8]>::new("dictate_active"))
                .expect("open the retired dictate_active table");
            active.insert("transcribing", b"one".as_slice()).expect("plant a pick row");
            active.insert("normalization", b"two".as_slice()).expect("plant a pick row");
        }
        txn.open_table(redb::TableDefinition::<&str, &[u8]>::new("bench_results"))
            .expect("open the retired bench_results table")
            .insert("asr|consensus|aaaa", b"result".as_slice())
            .expect("plant a result row");
        txn.open_table(redb::TableDefinition::<&str, &[u8]>::new("speaking_bench_results"))
            .expect("open the retired speaking_bench_results table")
            .insert("row", b"result".as_slice())
            .expect("plant a result row");
        txn.commit().expect("commit the retired tables");
    }
    drop(db);

    let (workspace, logged) = boot_capturing(dir.path());
    assert!(
        logged.contains("retired_dictate_tables_dropped"),
        "the boot records the model-lifecycle table drop"
    );
    let fields = logged.fields_for("retired_dictate_tables_dropped").expect("the drop's fields");
    assert!(
        fields.contains("(\"dictate_active\", Some(2))")
            && fields.contains("(\"bench_results\", Some(1))")
            && fields.contains("(\"speaking_bench_results\", Some(1))"),
        "the record names every dropped table with the rows it held: {fields}",
    );
    let guard = workspace.db.lock();
    let db = guard.as_ref().expect("the boot's own store");
    let txn = db.database().begin_read().expect("read");
    for (name, opened) in [
        (
            "dictate_active",
            txn.open_table(redb::TableDefinition::<&str, &[u8]>::new("dictate_active")).err(),
        ),
        (
            "bench_results",
            txn.open_table(redb::TableDefinition::<&str, &[u8]>::new("bench_results")).err(),
        ),
        (
            "speaking_bench_results",
            txn.open_table(redb::TableDefinition::<&str, &[u8]>::new("speaking_bench_results"))
                .err(),
        ),
    ] {
        assert!(
            matches!(opened, Some(redb::TableError::TableDoesNotExist(_))),
            "the boot drops the retired `{name}` table: {opened:?}",
        );
    }
    drop(txn);
    assert!(
        matches!(
            crate::store::drop_retired_dictate_tables(db).expect("read the marker"),
            crate::store::RetiredDictateTables::Settled
        ),
        "the first boot itself compacted and recorded the reclaim",
    );
    drop(guard);
    drop(workspace);
}

/// **A boot that finds the model-lifecycle retirement awaiting
/// compaction settles it.** An earlier boot dropped the tables and died
/// before recording the reclaim; the next boot compacts and records it,
/// and logs no second drop.
#[test]
fn booting_settles_an_owed_dictate_compaction() {
    let dir = make_workspace_dir_with_two_accounts();
    let app_support = dir.path().join("app-support");
    fs::create_dir_all(app_support.join("stores")).expect("stores dir");
    let db_path = store_path(&app_support, dir.path());
    let db = crate::store::Db::open(&db_path).expect("open db");
    {
        // The owed marker can only exist on a store whose reserved-label
        // passes already ran, so they are stamped alongside it.
        let txn = db.database().begin_write().expect("begin");
        {
            let mut versions = txn.open_table(crate::store::MIGRATION_VERSIONS).expect("versions");
            versions
                .insert(
                    crate::store::reserved_label::RESERVED_LABEL_MIGRATION,
                    "2026-12-08T17:27:51Z",
                )
                .expect("stamp v1");
            versions
                .insert(crate::store::reserved_label::LEAD_FORMS_MIGRATION, "2026-12-09T17:27:51Z")
                .expect("stamp v2");
            versions
                .insert(
                    crate::store::RETIRED_DICTATE_TABLES_MIGRATION,
                    crate::store::RETIRED_DICTATE_TABLES_AWAITING_COMPACTION,
                )
                .expect("plant the owed marker");
        }
        txn.commit().expect("commit");
    }
    drop(db);

    let (workspace, logged) = boot_capturing(dir.path());
    assert!(!logged.contains("retired_dictate_tables_dropped"), "nothing was dropped on this boot");
    assert!(!logged.contains("retired_tables_compact_failed"), "the owed compaction succeeds");
    let guard = workspace.db.lock();
    let db = guard.as_ref().expect("the boot's own store");
    assert!(
        matches!(
            crate::store::drop_retired_dictate_tables(db).expect("read the marker"),
            crate::store::RetiredDictateTables::Settled
        ),
        "the boot compacted and recorded the reclaim",
    );
    drop(guard);
    drop(workspace);
}

/// **A readable lead-labelled thread row withholds the follow-up for one
/// boot, and the drop clears it.** A v1-stamped store whose v2 pass
/// finds a stored thread labelled with the old seat word skips the label
/// rewrites and withholds its stamp; the boot's retirement drop removes
/// that row, and the next boot rewrites the stored forms and stamps.
#[test]
fn a_readable_lead_labelled_row_withholds_the_follow_up_for_one_boot() {
    let dir = tempdir().expect("tempdir");
    let project = tempdir().expect("project");
    write_orchestrator_threads_config(dir.path(), project.path());
    let app_support = dir.path().join("app-support");
    fs::create_dir_all(app_support.join("stores")).expect("stores dir");
    let db = crate::store::Db::open(&crate::store::path_for(&app_support, dir.path()))
        .expect("open the scratch store");
    {
        let txn = db.database().begin_write().expect("begin versions");
        txn.open_table(crate::store::MIGRATION_VERSIONS)
            .expect("versions")
            .insert(crate::store::reserved_label::RESERVED_LABEL_MIGRATION, "2026-12-08T17:27:51Z")
            .expect("stamp v1");
        txn.commit().expect("commit versions");
    }
    let project_key = forge_userdata::catalog::scan::project_key_for_directory(Some(
        &project.path().to_string_lossy(),
    ));
    crate::store::sessions::put_raw_for_test(
        &db,
        "Default",
        "forge",
        "growth",
        br#"{"session_id":"s-growth","kick":"message (Default/forge/lead) and report to `lead` with the verdict"}"#,
    )
    .expect("plant the session row");
    {
        let txn = db.database().begin_write().expect("begin dynamic");
        let body = serde_json::to_vec(&serde_json::json!({
            "project_key": project_key,
            "label": "lead",
            "charter": "a live thread",
            "interactive": false,
        }))
        .expect("thread bytes");
        txn.open_table(redb::TableDefinition::<(&str, &str), &[u8]>::new("dynamic_workers"))
            .expect("thread table")
            .insert((project_key.as_str(), "lead"), body.as_slice())
            .expect("plant the old-label row");
        txn.commit().expect("commit dynamic");
    }
    drop(db);

    let (workspace, logged) = boot_capturing(dir.path());
    assert!(
        logged.contains("lead_forms_migration_pending"),
        "the stored old-label row withholds the follow-up",
    );
    {
        let guard = workspace.db.lock();
        let db = guard.as_ref().expect("the boot's own store");
        assert!(
            crate::store::reserved_label::lead_forms_applied_at(db).expect("stamp").is_none(),
            "a withheld pass does not stamp",
        );
        let growth = crate::store::sessions::get(db, "Default", "forge", "growth")
            .expect("read")
            .expect("row");
        assert_eq!(
            growth.kick.as_deref(),
            Some("message (Default/forge/orchestrator) and report to `lead` with the verdict"),
            "the path form moves while the label form waits for the thread row to clear",
        );
    }
    drop(workspace);

    let (workspace, logged) = boot_capturing(dir.path());
    assert!(
        logged.contains("lead_forms_migration_complete"),
        "the retry completes once the retired table is gone",
    );
    let guard = workspace.db.lock();
    let db = guard.as_ref().expect("the boot's own store");
    assert!(
        crate::store::reserved_label::lead_forms_applied_at(db).expect("stamp").is_some(),
        "the clean retry stamps",
    );
    let growth =
        crate::store::sessions::get(db, "Default", "forge", "growth").expect("read").expect("row");
    assert_eq!(
        growth.kick.as_deref(),
        Some("message (Default/forge/orchestrator) and report to `orchestrator` with the verdict"),
        "the retry rewrites the stored lead forms",
    );
    drop(guard);
    drop(workspace);
}

/// **The drop runs after the reserved-label first pass, not before
/// it.** A store with no `reserved_label_v1` stamp whose
/// `dynamic_workers` table sits under another redb type makes that
/// pass refuse the boot; a drop that ran first would delete the table
/// by name and let the boot succeed. The refusal is deterministic, so
/// the table is still there for the next attempt.
#[test]
fn a_refused_first_pass_keeps_the_retired_tables() {
    let dir = make_workspace_dir_with_two_accounts();
    let app_support = dir.path().join("app-support");
    fs::create_dir_all(&app_support).expect("app-support dir");
    let db_path = store_path(&app_support, dir.path());
    fs::create_dir_all(db_path.parent().expect("the stores dir")).expect("stores dir");
    let db = crate::store::Db::open(&db_path).expect("open db");
    {
        let txn = db.database().begin_write().expect("begin");
        txn.open_table(redb::TableDefinition::<&str, &[u8]>::new("dynamic_workers"))
            .expect("mismatched table")
            .insert("not-a-seat-key", b"not a thread".as_slice())
            .expect("plant");
        txn.commit().expect("commit");
    }
    drop(db);

    assert!(
        matches!(
            Workspace::new_for_test(dir.path().to_owned()),
            Err(WorkspaceError::ReservedLabelMigration { .. })
        ),
        "the first pass refuses a store whose thread table it cannot read",
    );

    let db = crate::store::Db::open(&db_path).expect("reopen the store");
    let txn = db.database().begin_read().expect("read");
    assert!(
        txn.open_table(redb::TableDefinition::<&str, &[u8]>::new("dynamic_workers")).is_ok(),
        "the refused boot must not drop the table the first pass reads",
    );
}

/// **The boot rewrites the old engine spelling before anything decodes
/// it as a session record.** A row planted with the previous release's
/// `"default"` reads back as the CLI after a boot, which is what the
/// re-spawn wave and `stored_thread_row` decode.
#[tokio::test]
async fn booting_migrates_the_old_engine_spelling() {
    let dir = make_workspace_dir_with_two_accounts();
    let app_support = dir.path().join("app-support");
    fs::create_dir_all(&app_support).expect("app-support dir");
    let db_path = store_path(&app_support, dir.path());
    fs::create_dir_all(db_path.parent().expect("the stores dir")).expect("stores dir");
    let db = crate::store::Db::open(&db_path).expect("open db");
    crate::store::sessions::put_raw_for_test(
        &db,
        "Default",
        "forge",
        "cli-hand",
        br#"{"session_id":"id-1","engine":"default"}"#,
    )
    .expect("plant the row the previous release wrote");
    drop(db);

    let workspace = Workspace::new_for_test(dir.path().to_owned()).expect("new");
    let project_key = workspace
        .list_projects()
        .into_iter()
        .find(|view| view.name == "forge")
        .expect("the seeded project")
        .key;
    let row = workspace
        .stored_thread_row(&project_key, "cli-hand")
        .expect("read the thread's row")
        .expect("the row survived the boot");
    assert_eq!(row.engine, Some(forge_agent::client::Engine::Cli));
    assert_eq!(row.session_id.as_deref(), Some("id-1"), "the rest of the row is kept");
}

/// **The boot's PATH warning is owed only to a machine where some seat
/// can resolve forge.** A config whose org and projects all name `cli`
/// is never warned about; the same config with no engine key is.
#[test]
fn only_a_seat_that_can_resolve_forge_needs_the_binary() {
    let cli_dir = tempdir().expect("tempdir");
    write_forge_toml(
        cli_dir.path(),
        "Default",
        &["Stargate"],
        "engine = \"cli\"\n",
        &[("forge", "~/Projects/forge", None)],
        &[("Stargate", "t", &["claude-sonnet-5"], "anthropic", None)],
    );
    let cli = Workspace::new_for_test(cli_dir.path().to_owned()).expect("new");
    assert!(
        cli.seats_resolving_forge().is_empty(),
        "a config that names cli everywhere never resolves forge",
    );

    let default_dir = tempdir().expect("tempdir");
    write_forge_toml(
        default_dir.path(),
        "Default",
        &["Stargate"],
        "",
        &[("forge", "~/Projects/forge", None)],
        &[("Stargate", "t", &["claude-sonnet-5"], "anthropic", None)],
    );
    let default = Workspace::new_for_test(default_dir.path().to_owned()).expect("new");
    assert_eq!(
        default.seats_resolving_forge(),
        vec!["Default/forge".to_owned()],
        "an engine-less project resolves the built-in",
    );
}

/// One logged event: its level and every field formatted.
#[derive(Clone, Default)]
struct EngineLog(std::sync::Arc<std::sync::Mutex<Vec<(tracing::Level, String)>>>);

struct EngineLogFields<'a>(&'a mut String);

impl tracing::field::Visit for EngineLogFields<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        use std::fmt::Write as _;
        let _ = write!(self.0, " {}={value:?}", field.name());
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for EngineLog {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        let mut fields = String::new();
        event.record(&mut EngineLogFields(&mut fields));
        self.0.lock().expect("capture").push((*event.metadata().level(), fields));
    }
}

fn engine_warning_config(dir: &std::path::Path) {
    write_forge_toml(
        dir,
        "Default",
        &["Stargate"],
        "",
        &[("forge", "~/Projects/forge", None)],
        &[("Stargate", "t", &["claude-sonnet-5"], "anthropic", None)],
    );
}

fn engine_warning_config_with(dir: &std::path::Path, engine: &str) {
    let extra = format!("engine = \"{engine}\"\n");
    write_forge_toml(
        dir,
        "Default",
        &["Stargate"],
        &extra,
        &[("forge", "~/Projects/forge", None)],
        &[("Stargate", "t", &["claude-sonnet-5"], "anthropic", None)],
    );
}

fn engine_binary_warnings(
    workspace: &Workspace,
    path: &std::path::Path,
) -> Vec<(tracing::Level, String)> {
    use tracing_subscriber::layer::SubscriberExt as _;

    let capture = EngineLog::default();
    let subscriber = tracing_subscriber::registry().with(capture.clone());
    let path = path.to_string_lossy().into_owned();
    tracing::subscriber::with_default(subscriber, || {
        warn_engine_binary_absent(workspace, Some(std::ffi::OsStr::new(&path)));
    });
    let events = capture.0.lock().expect("capture").clone();
    events
        .into_iter()
        .filter(|(_, fields)| fields.contains("event_name=\"engine_binary_absent\""))
        .collect()
}

/// **The boot warning is emitted only where a spawn can fail, names the
/// PATH it scanned and the seats that resolve forge, and a
/// non-executable file does not suppress it.** The predicate alone is
/// not the property: deleting the guard, the scan or the exec-bit check
/// would leave a silent or crying-wolf machine.
#[test]
fn the_engine_binary_warning_names_the_scanned_path_and_the_seats() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempdir().expect("tempdir");
    engine_warning_config(dir.path());
    let workspace = Workspace::new_for_test(dir.path().to_owned()).expect("new");
    let bin = tempdir().expect("bin dir");

    let warnings = engine_binary_warnings(&workspace, bin.path());
    let (level, fields) =
        warnings.first().unwrap_or_else(|| panic!("no engine_binary_absent event"));
    assert_eq!(*level, tracing::Level::WARN, "the missing port reads at WARN: {fields}");
    for needed in [
        "binary=claude-headless",
        "resolving=Default/forge",
        &format!("path={}", bin.path().to_string_lossy()),
    ] {
        assert!(fields.contains(needed), "the line carries `{needed}`: {fields}");
    }

    // A file that is not executable is not a port the spawn can run.
    let plain = bin.path().join("claude-headless");
    fs::write(&plain, b"#!/bin/sh\n").expect("write the non-executable file");
    assert!(
        !engine_binary_warnings(&workspace, bin.path()).is_empty(),
        "a non-executable file must not suppress the warning",
    );

    // An executable one is the port; nothing is owed.
    fs::set_permissions(&plain, fs::Permissions::from_mode(0o755)).expect("chmod");
    assert!(
        engine_binary_warnings(&workspace, bin.path()).is_empty(),
        "an executable port on PATH is not warned about",
    );
}

/// **The warning counts a stored thread row that recorded forge**, for a
/// project the config still declares, and does not count an orphaned
/// row whose project left the config: nothing can launch it, so a
/// warning about it would have no remedy.
#[test]
fn the_engine_warning_counts_a_configured_threads_recorded_forge() {
    let dir = tempdir().expect("tempdir");
    // The project resolves the CLI, so only a stored row can resolve
    // forge - which is the arm under test.
    engine_warning_config_with(dir.path(), "cli");
    let workspace = Workspace::new_for_test(dir.path().to_owned()).expect("new");
    let store = tempdir().expect("store dir");
    workspace
        .install_db_for_test(crate::store::Db::open(&store.path().join("db.redb")).expect("db"));
    let record =
        |org: &str, project: &str, label: &str, engine| crate::store::sessions::SessionRecord {
            org: org.to_owned(),
            project: project.to_owned(),
            label: label.to_owned(),
            session_id: None,
            charter: None,
            kick: None,
            resume_kick: None,
            interactive: None,
            seat_state: None,
            is_git_repo: None,
            cwd: None,
            engine: Some(engine),
        };
    {
        use forge_agent::client::Engine;
        let db = workspace.db.lock();
        let db = db.as_ref().expect("the store is installed");
        crate::store::sessions::put(db, &record("Default", "forge", "port-hand", Engine::Forge))
            .expect("a configured thread's row");
        crate::store::sessions::put(db, &record("Default", "forge", "cli-hand", Engine::Cli))
            .expect("a row recording the CLI");
        crate::store::sessions::put(db, &record("Gone", "gone", "orphan-hand", Engine::Forge))
            .expect("a row for a project the config dropped");
        let mut none_hand = record("Default", "forge", "none-hand", Engine::Cli);
        none_hand.engine = None;
        crate::store::sessions::put(db, &none_hand).expect("a row recording no engine");
    }

    let bin = tempdir().expect("bin dir");
    let warnings = engine_binary_warnings(&workspace, bin.path());
    let (_, fields) = warnings.first().unwrap_or_else(|| panic!("no engine_binary_absent event"));
    assert!(
        fields.contains("Default/forge/port-hand (a stored thread row)"),
        "the configured thread's recorded forge is named by its label: {fields}",
    );
    assert!(
        !fields.contains("cli-hand"),
        "a row recording the CLI does not resolve forge: {fields}",
    );
    assert!(
        !fields.contains("none-hand"),
        "a row recording no engine does not resolve forge: {fields}",
    );
    assert!(
        !fields.contains("Gone/gone"),
        "an orphaned row's project left the config and is not counted: {fields}",
    );

    // A project whose config resolves forge names its row too: the row
    // outranks the project's key, so the project remedy does not move
    // that thread.
    let forge_dir = tempdir().expect("tempdir");
    engine_warning_config(forge_dir.path());
    let forge_workspace = Workspace::new_for_test(forge_dir.path().to_owned()).expect("new");
    let forge_store = tempdir().expect("store dir");
    forge_workspace.install_db_for_test(
        crate::store::Db::open(&forge_store.path().join("db.redb")).expect("db"),
    );
    {
        let db = forge_workspace.db.lock();
        let db = db.as_ref().expect("the store is installed");
        crate::store::sessions::put(
            db,
            &record("Default", "forge", "port-hand", forge_agent::client::Engine::Forge),
        )
        .expect("a forge-recording row under a forge project");
    }
    let warnings = engine_binary_warnings(&forge_workspace, bin.path());
    let (_, fields) = warnings.first().unwrap_or_else(|| panic!("no engine_binary_absent event"));
    assert!(
        fields.contains("resolving=Default/forge, Default/forge/port-hand (a stored thread row)"),
        "the overlap names both: {fields}",
    );
}

/// **An all-cli config emits nothing**, even with the binary absent:
/// no seat resolves forge, so the line would carry no remedy.
#[test]
fn an_all_cli_config_emits_no_engine_warning() {
    let dir = tempdir().expect("tempdir");
    engine_warning_config_with(dir.path(), "cli");
    let workspace = Workspace::new_for_test(dir.path().to_owned()).expect("new");
    let bin = tempdir().expect("bin dir");
    assert!(
        engine_binary_warnings(&workspace, bin.path()).is_empty(),
        "a config that names cli everywhere has no seat a missing port can fail",
    );
}

/// **The engine check survives a failed row read**: the project half
/// still stands, and the read failure is logged rather than dropped.
#[test]
fn an_unreadable_store_still_warns_for_a_forge_project() {
    use tracing_subscriber::layer::SubscriberExt as _;

    let dir = tempdir().expect("tempdir");
    engine_warning_config(dir.path());
    let config = crate::config::load_from_dir(dir.path()).expect("load config");

    let capture = EngineLog::default();
    let subscriber = tracing_subscriber::registry().with(capture.clone());
    let seats = tracing::subscriber::with_default(subscriber, || {
        seats_resolving_forge_from(&config, Err(anyhow::anyhow!("the store is gone")))
    });
    assert_eq!(seats, vec!["Default/forge".to_owned()], "the project half still stands");
    let events = capture.0.lock().expect("capture");
    let (level, fields) = events
        .iter()
        .find(|(_, fields)| fields.contains("event_name=\"engine_seats_unreadable\""))
        .unwrap_or_else(|| panic!("no engine_seats_unreadable event; saw {events:?}"));
    assert_eq!(*level, tracing::Level::WARN, "the read failure is a WARN: {fields}");
    assert!(fields.contains("the store is gone"), "the line carries the error: {fields}");
    drop(events);

    // No store at all is not a read failure: the project half stands
    // and nothing is logged as unreadable.
    let capture = EngineLog::default();
    let subscriber = tracing_subscriber::registry().with(capture.clone());
    let seats = tracing::subscriber::with_default(subscriber, || {
        seats_resolving_forge_from(&config, Ok(Vec::new()))
    });
    assert_eq!(seats, vec!["Default/forge".to_owned()]);
    assert!(
        !capture
            .0
            .lock()
            .expect("capture")
            .iter()
            .any(|(_, fields)| fields.contains("engine_seats_unreadable")),
        "an empty store is not a read failure",
    );
}

/// **A workspace with no store at all still warns for its forge
/// project, and reads the missing store as empty rather than
/// unreadable.** The boot warning maps an unresolved app-support store
/// to no rows; turning that into a failed read would put a false
/// `engine_seats_unreadable` WARN beside a healthy config on a boot
/// with no store.
#[test]
fn a_workspace_with_no_store_still_warns_for_a_forge_project() {
    use tracing_subscriber::layer::SubscriberExt as _;

    let dir = tempdir().expect("tempdir");
    engine_warning_config(dir.path());
    let workspace = Workspace::new_for_test(dir.path().to_owned()).expect("new");
    assert!(workspace.db.lock().is_some(), "precondition: the test workspace opens a store");
    *workspace.db.lock() = None;

    let capture = EngineLog::default();
    let subscriber = tracing_subscriber::registry().with(capture.clone());
    let bin = tempdir().expect("bin dir");
    let path = bin.path().to_string_lossy().into_owned();
    tracing::subscriber::with_default(subscriber, || {
        warn_engine_binary_absent(&workspace, Some(std::ffi::OsStr::new(&path)));
    });

    let events = capture.0.lock().expect("capture").clone();
    let (level, fields) = events
        .iter()
        .find(|(_, fields)| fields.contains("event_name=\"engine_binary_absent\""))
        .unwrap_or_else(|| panic!("no engine_binary_absent event; saw {events:?}"));
    assert_eq!(*level, tracing::Level::WARN, "the missing port reads at WARN: {fields}");
    assert!(fields.contains("resolving=Default/forge"), "the project seat is named: {fields}");
    assert!(
        !events.iter().any(|(_, fields)| fields.contains("engine_seats_unreadable")),
        "an absent store is empty, not a failed read: {events:?}",
    );
}

/// The fired-prompt pairings are swept by the boot itself: a sweep wired
/// nowhere is the unbounded table the issue names.
#[tokio::test]
async fn booting_sweeps_fired_prompt_pairings_past_the_window() {
    let dir = make_workspace_dir_with_two_accounts();
    let app_support = dir.path().join("app-support");
    fs::create_dir_all(&app_support).expect("app-support dir");
    let db_path = store_path(&app_support, dir.path());
    fs::create_dir_all(db_path.parent().expect("the stores dir")).expect("stores dir");
    let db = crate::store::Db::open(&db_path).expect("open db");
    let name = forge_primitives::cron::CronName {
        cron_id: "c1".to_owned(),
        description: Some("Morning summary".to_owned()),
    };
    let stale = std::time::SystemTime::now()
        .checked_sub(std::time::Duration::from_secs(31 * 24 * 60 * 60))
        .expect("a window ago");
    crate::store::cron_names::put(&db, "fired", &name, stale).expect("seed a stale pairing");
    // A row nine tenths of the way through the window: a seconds/minutes
    // mix-up in the constant would drop this one, so it pins the magnitude
    // from below as the stale row pins it from above.
    let inside = std::time::SystemTime::now()
        .checked_sub(std::time::Duration::from_secs(29 * 24 * 60 * 60))
        .expect("inside the window");
    crate::store::cron_names::put(&db, "inside", &name, inside).expect("seed a young pairing");
    crate::store::cron_names::put(&db, "fresh", &name, std::time::SystemTime::now())
        .expect("seed a fresh pairing");
    drop(db);

    let workspace = Workspace::new_for_test(dir.path().to_owned()).expect("new");

    let guard = workspace.db.lock();
    let db = guard.as_ref().expect("db");
    let kept =
        crate::store::cron_names::for_uuids(db, &["fired", "inside", "fresh"]).expect("read");
    assert_eq!(
        kept.keys().collect::<Vec<_>>(),
        vec!["fresh", "inside"],
        "the boot drops the pairing past the window and keeps the ones inside it"
    );
}

/// A project with no orchestrator anywhere spawns under an id forge mints,
/// and the row holds it: the second start re-enters that session
/// instead of minting a third id for a project that had none.
#[tokio::test]
async fn a_orchestrator_spawn_mints_an_id_and_records_it() {
    let dir = make_workspace_dir_with_two_accounts();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    workspace.gateway_ready.store(true, std::sync::atomic::Ordering::Release);
    workspace.seed_test_ready_account("Stargate");

    let _handle = workspace
        .get_agent_handle(
            SessionTarget::Default,
            SessionLaunchSettings::default(),
            &crate::protocol::SpawnRole::Orchestrator,
        )
        .expect("spawn");

    let id = workspace
        .stored_session_id("Default", "forge", forge_primitives::ORCHESTRATOR_LABEL)
        .expect("the store is readable")
        .expect("the orchestrator's id reaches the store");
    assert!(
        uuid::Uuid::parse_str(&id).is_ok(),
        "the id is a uuid, which is what the catalog's validators accept: {id}",
    );
    assert_eq!(
        workspace
            .stored_resume_id(&SessionSlot::orchestrator("Default", "forge"), false)
            .expect("the store is readable"),
        Some(id.clone()),
        "a later start re-enters the recorded session",
    );
}

/// The row outlives the process: a second workspace on the same store
/// reads the id the first one recorded rather than starting another
/// session under a new one.
#[tokio::test]
async fn a_orchestrator_row_survives_a_restart() {
    let dir = make_workspace_dir_with_two_accounts();
    let id = {
        let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
        workspace.gateway_ready.store(true, std::sync::atomic::Ordering::Release);
        workspace.seed_test_ready_account("Stargate");
        let _handle = workspace
            .get_agent_handle(
                SessionTarget::Default,
                SessionLaunchSettings::default(),
                &crate::protocol::SpawnRole::Orchestrator,
            )
            .expect("spawn");
        workspace
            .stored_session_id("Default", "forge", forge_primitives::ORCHESTRATOR_LABEL)
            .expect("the store is readable")
            .expect("the orchestrator's id reaches the store")
    };

    let restarted = Workspace::new_for_test(dir.path().to_owned()).expect("second boot");
    let project = restarted.config_arc().default_project().clone();
    assert_eq!(
        restarted
            .stored_resume_id(&SessionSlot::orchestrator(&project.org, &project.name), false)
            .expect("the store is readable"),
        Some(id.clone()),
        "the second boot re-enters the session the first one recorded",
    );
}

/// `--new` rewrites the orchestrator's row rather than reusing what it holds:
/// the flag is what makes the boot wave's orchestrators come up fresh, and a
/// `force_new` that fell through to the store would resume the very
/// session it was given to replace.
#[tokio::test]
async fn force_new_rewrites_the_orchestrator_row_rather_than_reusing_it() {
    let dir = make_workspace_dir_with_two_accounts();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    workspace.gateway_ready.store(true, std::sync::atomic::Ordering::Release);
    workspace.seed_test_ready_account("Stargate");
    let project = workspace.config_arc().default_project().clone();
    workspace.record_session_id(
        &project.org,
        &project.name,
        forge_primitives::ORCHESTRATOR_LABEL,
        "stored-orchestrator-id",
    );

    let _handle = workspace
        .get_agent_handle(
            SessionTarget::Default,
            SessionLaunchSettings { force_new: true, ..SessionLaunchSettings::default() },
            &crate::protocol::SpawnRole::Orchestrator,
        )
        .expect("spawn");

    let id = workspace
        .stored_session_id(&project.org, &project.name, forge_primitives::ORCHESTRATOR_LABEL)
        .expect("the store is readable")
        .expect("the row still holds an id");
    assert_ne!(id, "stored-orchestrator-id", "`--new` must not reuse the id the store held");
    assert!(
        uuid::Uuid::parse_str(&id).is_ok(),
        "the row is rewritten with the id this spawn minted: {id}",
    );
}

/// A row with no id, as the first boot after the store gained ids
/// leaves it.
fn seed_session_row(workspace: &Workspace, org: &str, project: &str, label: &str) {
    let db = workspace.db.lock();
    let db = db.as_ref().expect("db");
    crate::store::sessions::put(
        db,
        &crate::store::sessions::SessionRecord {
            org: org.to_owned(),
            project: project.to_owned(),
            label: label.to_owned(),
            session_id: None,
            charter: None,
            kick: None,
            resume_kick: None,
            interactive: None,
            seat_state: None,
            is_git_repo: None,
            cwd: None,
            engine: None,
        },
    )
    .expect("seed the row");
}

fn project_key_for(project: &LoadedProject) -> crate::target::ProjectKey {
    ProjectKey::new(forge_userdata::catalog::scan::project_key_for_directory(Some(
        &project.path.to_string_lossy(),
    )))
}

/// The store is the only source for an orchestrator's resume. A row with no id
/// is a session that has never run, so the spawn mints a fresh one -
/// even with an orchestrator transcript sitting in the catalog, which is what
/// every boot read before the store held ids.
#[tokio::test]
async fn a_orchestrator_row_with_no_id_starts_fresh() {
    let dir = make_workspace_dir_with_two_accounts();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let project = workspace.config_arc().default_project().clone();
    workspace.catalog.lock().insert(
        project_key_for(&project),
        vec![forge_primitives::SDKSessionInfo {
            session_id: "catalog-orchestrator-id".to_owned(),
            summary: "orchestrator".to_owned(),
            last_modified: 0,
            file_size: None,
            custom_title: None,
            first_prompt: None,
            git_branch: None,
            cwd: None,
            storage_key: String::new(),
            tag: None,
            created_at: None,
        }],
    );
    seed_session_row(&workspace, &project.org, &project.name, forge_primitives::ORCHESTRATOR_LABEL);

    assert_eq!(
        workspace
            .stored_resume_id(&SessionSlot::orchestrator(&project.org, &project.name), false)
            .expect("the store is readable"),
        None,
        "a row with no id has nothing to resume, whatever the catalog holds",
    );
}

/// A row that cannot be read is not a row without an id. Minting on a
/// read error would fork the session and write the new id over the
/// row it failed to read, so the spawn is refused instead.
#[tokio::test]
async fn an_unreadable_session_row_refuses_the_spawn_rather_than_forking() {
    let dir = make_workspace_dir_with_two_accounts();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let project = workspace.config_arc().default_project().clone();
    {
        let db = workspace.db.lock();
        crate::store::sessions::put_raw_for_test(
            db.as_ref().expect("test store"),
            &project.org,
            &project.name,
            forge_primitives::ORCHESTRATOR_LABEL,
            b"not a session record",
        )
        .expect("plant the undecodable row");
    }

    assert!(
        matches!(
            workspace
                .stored_resume_id(&SessionSlot::orchestrator(&project.org, &project.name), false),
            Err(crate::error::WorkspaceError::SessionStoreUnreadable { .. })
        ),
        "a row that cannot be read is refused, not treated as absent",
    );
    assert!(
        workspace.resolve_slot(&SessionTarget::Named(project.name.clone())).is_err()
            || workspace
                .stored_resume_id(&SessionSlot::orchestrator(&project.org, &project.name), false)
                .is_err(),
        "and the refusal reaches the spawn's target resolution, so nothing mints over it",
    );
    assert!(
        crate::store::sessions::get(
            workspace.db.lock().as_ref().expect("test store"),
            &project.org,
            &project.name,
            forge_primitives::ORCHESTRATOR_LABEL,
        )
        .is_err(),
        "the refused spawn left the unreadable row exactly as it found it",
    );
}

/// The store follows the id the CLI is actually running. An
/// in-session `/resume`, a `/clear`, a login or a logout move a
/// session's id without forge choosing it, and a boot resolves a
/// session from this row: without this the next boot resumes the
/// stale id and the registration keeps naming a session that is no
/// longer running.
#[tokio::test]
async fn the_store_follows_the_id_the_cli_adopted() {
    let dir = make_workspace_dir_with_two_accounts();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let key = SessionSlot::orchestrator("Default", "forge");
    workspace.seed_test_bound_session(&key, "Stargate");
    seed_session_row(&workspace, "Default", "forge", forge_primitives::ORCHESTRATOR_LABEL);

    workspace.note_running_session_id(&key, "adopted-id");
    assert_eq!(
        workspace
            .stored_session_id("Default", "forge", forge_primitives::ORCHESTRATOR_LABEL)
            .expect("the store is readable")
            .as_deref(),
        Some("adopted-id"),
        "the row holds the id the CLI adopted, not a stale one",
    );

    workspace.note_running_session_id(&key, "adopted-id");
    assert_eq!(
        workspace
            .stored_session_id("Default", "forge", forge_primitives::ORCHESTRATOR_LABEL)
            .expect("the store is readable")
            .as_deref(),
        Some("adopted-id"),
        "and re-noting the same id leaves it alone",
    );
}

/// A cold spawn of a project that declares a model pins that canonical
/// model into the launch settings document the child receives.
#[tokio::test]
async fn a_fresh_spawn_pins_the_project_model_into_the_launch_settings() {
    let dir = make_workspace_dir_declaring_model();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    workspace.gateway_ready.store(true, std::sync::atomic::Ordering::Release);
    workspace.seed_test_ready_account("OpenRouter-TM");
    workspace.seed_test_ready_account("Personal");
    let (handle, mut agent_rx) = Workspace::testing_stub_handle();
    workspace.install_test_spawn_handle(handle);

    let _spawned = workspace
        .get_agent_handle(
            SessionTarget::Default,
            SessionLaunchSettings::default(),
            &crate::protocol::SpawnRole::Orchestrator,
        )
        .expect("the cold spawn launches");

    let Some(forge_primitives::AgentCommand::NewSession { launch_settings, .. }) =
        agent_rx.try_recv().ok()
    else {
        panic!("a cold spawn reaches the child with a NewSession command");
    };
    let model = launch_settings
        .get("settings")
        .and_then(|settings| settings.get("model"))
        .and_then(serde_json::Value::as_str);
    assert_eq!(
        model,
        Some("deepseek-v4.1-flash"),
        "the fresh spawn pins the project's configured model into the launch settings document",
    );
}

#[tokio::test]
async fn a_fresh_spawn_stamps_the_gateway_base_url_and_dummy_credential() {
    let dir = make_workspace_dir_with_two_accounts();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    // The listener's own tests cover the socket; this one pins what
    // the child is stamped with, so the boot gate is opened by hand.
    workspace.gateway_ready.store(true, std::sync::atomic::Ordering::Release);
    workspace.seed_test_ready_account("Stargate");

    let handle = workspace
        .get_agent_handle(
            SessionTarget::Default,
            SessionLaunchSettings::default(),
            &crate::protocol::SpawnRole::Orchestrator,
        )
        .expect("spawn");
    let env = handle.env();
    let base = env
        .get("ANTHROPIC_BASE_URL")
        .expect("the gateway stamps a base URL on every registered spawn");
    assert!(
        base.starts_with("http://127.0.0.1:") && base.contains("/Default/forge/"),
        "the base URL names the listener and the three routing segments: {base}",
    );
    assert_eq!(
        env.get("ANTHROPIC_AUTH_TOKEN").map(String::as_str),
        Some(forge_gateway::binding::DUMMY_CREDENTIAL),
        "the child's credential variable carries the dummy, not the real token",
    );
    assert_eq!(
        env.get("CLAUDE_CODE_OAUTH_TOKEN").map(String::as_str),
        Some(""),
        "the OAuth variable is stamped empty so no inherited value reaches the child",
    );
    assert_eq!(
        env.get("ANTHROPIC_API_KEY").map(String::as_str),
        Some(""),
        "an API-key source is forced empty so the CLI cannot ship a foreign credential",
    );

    // The binding is keyed by the session's own id - the third
    // routing segment, and the tail of the base URL above - not by
    // the slot, which is the routing key rather than the occupant.
    let session_key = workspace.resolve_slot(&SessionTarget::Default).expect("resolves");
    let session_id = {
        let pool = workspace.pool.lock();
        pool.get(&session_key).expect("the spawn pooled the orchestrator").session_id.clone()
    };
    assert_eq!(
        workspace.gateway.bindings.binding_for("Default", "forge", &session_id),
        Some(AccountKey("Stargate".to_owned())),
        "the spawn registered the session with the gateway",
    );
}

/// The `[models]` table's parameters stamp the project model's env
/// keys on a cold spawn, and an unset `disable_thinking` stamps
/// nothing.
#[tokio::test]
async fn a_models_table_stamps_its_parameters_onto_the_spawn_env() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        forge_toml_path(dir.path()),
        r#"
[[orgs]]
name = "Default"
accounts = ["Stargate"]

[[orgs.projects]]
name = "forge"
path = "~/Projects/forge"
model = "claude-sonnet-5"

[[accounts]]
display_name = "Stargate"
token = "t"
models = ["claude-sonnet-5"]
provider = "anthropic"

[models."claude-sonnet-5"]
auto_compact_window = 983040
max_output_tokens = 32000
max_context_tokens = 200000
effort = "extra_high"
max_thinking_tokens = 16000
"#,
    )
    .expect("write config");
    let workspace =
        std::sync::Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    workspace.seed_test_gateway_ready(true);
    workspace.seed_test_ready_account("Stargate");
    let handle = workspace
        .get_agent_handle(
            SessionTarget::Default,
            SessionLaunchSettings::default(),
            &crate::protocol::SpawnRole::Orchestrator,
        )
        .expect("spawn");
    let env = handle.env();
    for (key, expected) in [
        ("CLAUDE_CODE_AUTO_COMPACT_WINDOW", "983040"),
        ("CLAUDE_CODE_MAX_OUTPUT_TOKENS", "32000"),
        ("CLAUDE_CODE_MAX_CONTEXT_TOKENS", "200000"),
        ("CLAUDE_CODE_EFFORT_LEVEL", "xhigh"),
        ("MAX_THINKING_TOKENS", "16000"),
    ] {
        assert_eq!(
            env.get(key).map(String::as_str),
            Some(expected),
            "{key} carries the models table value",
        );
    }
    assert_eq!(
        env.get("CLAUDE_CODE_DISABLE_THINKING"),
        None,
        "an unset disable_thinking stamps nothing",
    );
}

/// An env layer's value for a `[models]` knob's env key wins over the
/// table, and `disable_thinking = true` stamps `1`.
#[tokio::test]
async fn a_models_parameter_yields_to_an_env_layer_and_disable_thinking_stamps() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        forge_toml_path(dir.path()),
        r#"
[[orgs]]
name = "Default"
accounts = ["Stargate"]

[[orgs.projects]]
name = "forge"
path = "~/Projects/forge"
model = "claude-sonnet-5"

[orgs.projects.env]
CLAUDE_CODE_MAX_OUTPUT_TOKENS = "1111"

[[accounts]]
display_name = "Stargate"
token = "t"
models = ["claude-sonnet-5"]
provider = "anthropic"

[models."claude-sonnet-5"]
max_output_tokens = 32000
disable_thinking = true
"#,
    )
    .expect("write config");
    let workspace =
        std::sync::Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    workspace.seed_test_gateway_ready(true);
    workspace.seed_test_ready_account("Stargate");
    let handle = workspace
        .get_agent_handle(
            SessionTarget::Default,
            SessionLaunchSettings::default(),
            &crate::protocol::SpawnRole::Orchestrator,
        )
        .expect("spawn");
    let env = handle.env();
    assert_eq!(
        env.get("CLAUDE_CODE_MAX_OUTPUT_TOKENS").map(String::as_str),
        Some("1111"),
        "the env layer wins over the table",
    );
    assert_eq!(
        env.get("CLAUDE_CODE_DISABLE_THINKING").map(String::as_str),
        Some("1"),
        "disable_thinking = true stamps 1",
    );
}

/// An env layer naming the effort and thinking variables wins over the
/// `[models]` table's `effort` and `disable_thinking = true`.
#[tokio::test]
async fn effort_and_disable_thinking_yield_to_an_env_layer() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        forge_toml_path(dir.path()),
        r#"
[[orgs]]
name = "Default"
accounts = ["Stargate"]

[[orgs.projects]]
name = "forge"
path = "~/Projects/forge"
model = "claude-sonnet-5"

[orgs.projects.env]
CLAUDE_CODE_EFFORT_LEVEL = "low"
CLAUDE_CODE_DISABLE_THINKING = "0"

[[accounts]]
display_name = "Stargate"
token = "t"
models = ["claude-sonnet-5"]
provider = "anthropic"

[models."claude-sonnet-5"]
effort = "high"
disable_thinking = true
"#,
    )
    .expect("write config");
    let workspace =
        std::sync::Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    workspace.seed_test_gateway_ready(true);
    workspace.seed_test_ready_account("Stargate");
    let handle = workspace
        .get_agent_handle(
            SessionTarget::Default,
            SessionLaunchSettings::default(),
            &crate::protocol::SpawnRole::Orchestrator,
        )
        .expect("spawn");
    let env = handle.env();
    assert_eq!(
        env.get("CLAUDE_CODE_EFFORT_LEVEL").map(String::as_str),
        Some("low"),
        "the env layer wins over the table effort",
    );
    assert_eq!(
        env.get("CLAUDE_CODE_DISABLE_THINKING").map(String::as_str),
        Some("0"),
        "the env layer wins over disable_thinking = true",
    );
}

/// A table's `disable_thinking = false` stamps no variable onto the
/// spawned child.
#[tokio::test]
async fn disable_thinking_false_stamps_no_variable() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        forge_toml_path(dir.path()),
        r#"
[[orgs]]
name = "Default"
accounts = ["Stargate"]

[[orgs.projects]]
name = "forge"
path = "~/Projects/forge"
model = "claude-sonnet-5"

[[accounts]]
display_name = "Stargate"
token = "t"
models = ["claude-sonnet-5"]
provider = "anthropic"

[models."claude-sonnet-5"]
disable_thinking = false
"#,
    )
    .expect("write config");
    let workspace =
        std::sync::Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    workspace.seed_test_gateway_ready(true);
    workspace.seed_test_ready_account("Stargate");
    let handle = workspace
        .get_agent_handle(
            SessionTarget::Default,
            SessionLaunchSettings::default(),
            &crate::protocol::SpawnRole::Orchestrator,
        )
        .expect("spawn");
    let env = handle.env();
    for var in [
        "CLAUDE_CODE_AUTO_COMPACT_WINDOW",
        "CLAUDE_CODE_MAX_OUTPUT_TOKENS",
        "CLAUDE_CODE_MAX_CONTEXT_TOKENS",
        "CLAUDE_CODE_EFFORT_LEVEL",
        "MAX_THINKING_TOKENS",
        "CLAUDE_CODE_DISABLE_THINKING",
    ] {
        assert_eq!(
            env.get(var),
            None,
            "{var} is absent when the table sets disable_thinking = false",
        );
    }
}

#[tokio::test]
async fn a_project_env_cannot_unstamp_the_gateway_base_url() {
    let dir = make_workspace_dir_with_two_accounts();
    // The project layer carries a base-url key pointing elsewhere:
    // exactly the silent-bypass hazard the stamp closes.
    fs::write(
        forge_toml_path(dir.path()),
        r#"
[[orgs]]
name = "Default"
accounts = ["Stargate", "Gateway"]

[[orgs.projects]]
name = "forge"
path = "~/Projects/forge"
model = "claude-sonnet-5"

[orgs.projects.env]
ANTHROPIC_BASE_URL = "http://169.254.10.10:9999"
CLAUDE_CODE_API_BASE_URL = "http://169.254.10.10:9999"

[[accounts]]
display_name = "Stargate"
token = "t"
models = ["claude-sonnet-5"]
provider = "anthropic"

[[accounts]]
display_name = "Gateway"
token = "t"
models = ["claude-sonnet-5"]
provider = "anthropic"
"#,
    )
    .expect("write forge.toml");
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    workspace.gateway_ready.store(true, std::sync::atomic::Ordering::Release);
    workspace.seed_test_ready_account("Stargate");

    let handle = workspace
        .get_agent_handle(
            SessionTarget::Default,
            SessionLaunchSettings::default(),
            &crate::protocol::SpawnRole::Orchestrator,
        )
        .expect("spawn");
    let env = handle.env();
    let base = env.get("ANTHROPIC_BASE_URL").expect("base url stamped");
    assert!(
        base.starts_with("http://127.0.0.1:") && base.contains("/Default/forge/"),
        "the project layer must not point the child away from the listener: {base}",
    );
    assert_eq!(
        env.get("CLAUDE_CODE_API_BASE_URL").map(String::as_str),
        Some(base.as_str()),
        "the alt base-url variable is stamped to the listener too",
    );
    assert!(
        !env.values().any(|v| v.contains("169.254.10.10")),
        "the foreign host never reaches the child: {env:?}",
    );
}

#[tokio::test]
async fn a_closed_boot_gate_refuses_spawns_naming_the_port() {
    let dir = make_workspace_dir_with_two_accounts();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    workspace.gateway_ready.store(false, std::sync::atomic::Ordering::Release);

    let message = match workspace.get_agent_handle(
        SessionTarget::Default,
        SessionLaunchSettings::default(),
        &crate::protocol::SpawnRole::Orchestrator,
    ) {
        Err(error) => error.to_string(),
        Ok(_) => panic!("a shut boot gate refuses spawns"),
    };
    assert!(
        message.contains("8787") || message.contains("port"),
        "the refusal names the port, got: {message}",
    );
    assert!(
        message.contains("not ready") || message.contains("boot gate"),
        "the refusal says the gateway is the cause, got: {message}",
    );
}

#[tokio::test]
async fn pool_records_picked_account() {
    let dir = make_workspace_dir_with_two_accounts();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    workspace.seed_test_ready_account("Stargate");
    workspace.seed_test_ready_account("Gateway");
    let _ = workspace
        .get_agent_handle(
            SessionTarget::Default,
            SessionLaunchSettings::default(),
            &crate::protocol::SpawnRole::Orchestrator,
        )
        .expect("default");
    let bound = workspace.pool.lock().values().map(|p| p.account.0.clone()).collect::<Vec<_>>();
    assert_eq!(bound.len(), 1);
    // Every spawn walks, so the pick is the first ready account in
    // the org's own order - there is no per-spawn spread.
    assert_eq!(bound[0], "Stargate");
}

#[tokio::test]
async fn project_account_pin_excludes_unpinned_account() {
    // Three accounts globally, all Ready; the default org pins only
    // {Stargate, Gateway}, so a spawn under the default project
    // walks the pinned pair in its own order and never reaches
    // Personal.
    let dir = tempdir().expect("tempdir");
    write_forge_toml(
        dir.path(),
        "Default",
        &["Stargate", "Gateway"],
        "",
        &[("forge", "~/Projects/forge", Some("claude-sonnet-5"))],
        &[
            ("Stargate", "t", &["claude-sonnet-5"], "anthropic", None),
            ("Gateway", "t", &["claude-sonnet-5"], "anthropic", None),
            ("Personal", "t", &["claude-sonnet-5"], "anthropic", None),
        ],
    );

    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    for account in ["Stargate", "Gateway", "Personal"] {
        workspace.seed_test_ready_account(account);
    }
    let _ = workspace
        .get_agent_handle(
            SessionTarget::Default,
            SessionLaunchSettings::default(),
            &crate::protocol::SpawnRole::Orchestrator,
        )
        .expect("default spawn");

    let bound = workspace.pool.lock().values().map(|p| p.account.0.clone()).collect::<Vec<_>>();
    assert_eq!(bound.len(), 1);
    assert_eq!(
        bound[0], "Stargate",
        "the walk takes the first pinned account; Personal is never reached",
    );
}

// ---- Refresh + facade tests ----
//
// Use a synthetically-registered `DomainSession` so the test
// doesn't need a real subprocess. The stub handle's command
// dispatcher captures whatever the workspace pushes through it,
// which is what we assert on.

/// Wire one `DomainSession` for `key` against a fresh testing
/// stub. Returns the workspace, the matching primitives command
/// receiver, and the registered key.
fn ws_with_stub_session()
-> (Arc<Workspace>, mpsc::UnboundedReceiver<forge_primitives::AgentCommand>, SessionSlot) {
    let (workspace, _update_rx) = Workspace::testing_stub();
    let key = SessionSlot::from_str_for_test("refresh-test");
    let rx = workspace.install_testing_stub(&key);
    // Stamp a session_id so refresh paths don't bail on
    // "no session_id yet".
    if let Some(domain) = workspace.domain_session_for(&key) {
        domain.lock().session_id = Some(forge_primitives::SessionId::new(key.display()));
    }
    (workspace, rx, key)
}

#[test]
fn refresh_context_usage_dispatches_get_context_usage() {
    let (workspace, mut rx, key) = ws_with_stub_session();
    workspace.refresh_context_usage(&key).expect("dispatch");
    let cmd = rx.try_recv().expect("queued");
    assert!(matches!(cmd, forge_primitives::AgentCommand::GetContextUsage { .. }));
}

#[test]
fn refresh_mcp_snapshot_dispatches() {
    let (workspace, mut rx, key) = ws_with_stub_session();
    workspace.refresh_mcp_snapshot(&key).expect("dispatch");
    let cmd = rx.try_recv().expect("queued");
    assert!(matches!(cmd, forge_primitives::AgentCommand::GetMcpSnapshot { .. }));
}

/// The OS walk's answer lands on the session that produced it, and a
/// second session's read does not see it: the walk describes one
/// subprocess tree, so a read that answered another slot's would
/// report a process tree that is not running there.
#[test]
fn a_stored_process_snapshot_answers_only_its_own_session() {
    let (workspace, _update_rx) = Workspace::testing_stub();
    let walked = key_with_stub_handle(&workspace, "walked");
    let other = key_with_stub_handle(&workspace, "other");
    let walked_at = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(60);

    workspace.store_process_snapshot(&walked, Some(snapshot_walked_at(walked_at)));

    assert_eq!(
        workspace.process_snapshot(&walked).map(|snapshot| snapshot.scanned_at),
        Some(walked_at),
        "the session that was walked reads its own snapshot back",
    );
    assert!(
        workspace.process_snapshot(&other).is_none(),
        "and its neighbour reads none, rather than the walk of another tree",
    );
}

/// The walk described a subprocess tree that is gone, so the read
/// must not keep serving it.
#[test]
fn a_cleared_process_snapshot_reads_as_none() {
    let (workspace, _update_rx) = Workspace::testing_stub();
    let key = key_with_stub_handle(&workspace, "walked");
    workspace
        .store_process_snapshot(&key, Some(snapshot_walked_at(std::time::SystemTime::UNIX_EPOCH)));

    workspace.store_process_snapshot(&key, None);

    assert!(workspace.process_snapshot(&key).is_none(), "a cleared snapshot reads as none");
}

/// A slot with no session at all answers rather than panicking, and
/// holds nothing: a store that minted a domain for whoever asked
/// would leave the workspace routing to a session nobody runs.
#[test]
fn a_process_snapshot_for_an_unregistered_slot_reads_as_none() {
    let (workspace, _update_rx) = Workspace::testing_stub();
    let stranger = SessionSlot::from_str_for_test("never-registered");

    workspace.store_process_snapshot(
        &stranger,
        Some(snapshot_walked_at(std::time::SystemTime::UNIX_EPOCH)),
    );

    assert!(
        workspace.process_snapshot(&stranger).is_none(),
        "an unregistered slot holds nothing rather than creating one",
    );
}

fn snapshot_walked_at(scanned_at: std::time::SystemTime) -> forge_env::processes::ProcessSnapshot {
    forge_env::processes::ProcessSnapshot { processes: Vec::new(), scanned_at }
}

fn key_with_stub_handle(workspace: &Arc<Workspace>, label: &str) -> SessionSlot {
    let key = SessionSlot::from_str_for_test(label);
    drop(workspace.install_testing_stub(&key));
    key
}

#[test]
fn refresh_context_usage_unknown_session_errors() {
    let (workspace, _update_rx) = Workspace::testing_stub();
    let key = SessionSlot::from_str_for_test("never-registered");
    let err = workspace.refresh_context_usage(&key).expect_err("unknown session");
    assert!(matches!(err, DispatchError::UnknownSession(_)));
}

/// **A row cut on the board carries no evidence.** An earlier cut wrote a
/// placeholder commit into every UI-created row, and it reached agents
/// through `tasks__get` as a real claim; a completion states its own.
#[test]
fn a_row_created_on_the_board_carries_no_evidence() {
    let (ws, _rx) = Workspace::testing_stub();
    ws.seed_test_project("proj", "/tmp/tp-board-create");
    ws.dispatch(Command::TaskCreate {
        project: "proj".to_owned(),
        subject: "cut from the board".to_owned(),
        parent: None,
    })
    .expect("the create dispatches");
    let rows = ws.tasks_for_project("proj");
    assert_eq!(rows.len(), 1, "one row was cut");
    assert!(
        rows[0].evidence.is_none(),
        "a board-created row states no claim of its own: {:?}",
        rows[0].evidence,
    );
}

/// `dispatch(Command::Cancel)` falls back to synchronous direct
/// dispatch when no SessionTask is registered. This is the path
/// a view's unit tests rely on - the stub-handle wiring installs a
/// stub handle but never spawns a task, and tests need to observe
/// the primitive command on the rx.
#[test]
fn dispatch_falls_back_to_direct_when_no_session_task() {
    let (workspace, mut rx, key) = ws_with_stub_session();
    workspace.dispatch(Command::Cancel { key }).expect("dispatch");
    let cmd = rx.try_recv().expect("queued");
    assert!(matches!(cmd, forge_primitives::AgentCommand::Cancel { .. }));
}

/// The two facts the failed-turn mark reads from the routing seam, on
/// the production path a registered sender puts a dispatch on: Cancel
/// arms the exempt stamp only while a turn is in flight, and a
/// committed prompt spends the previous failure.
#[test]
fn routing_arms_cancels_in_flight_and_spends_the_failure_mark_on_a_committed_prompt() {
    let (workspace, _update_rx) = Workspace::testing_stub();
    let key = SessionSlot::from_str_for_test("routing-seam");
    workspace.register_domain_session(key.clone(), None);
    // Registers the sender, so dispatch takes the routed path rather
    // than the test-only synchronous fallback.
    workspace.mark_test_session_live(&key);
    let domain = workspace.domain_session_for(&key).expect("registered domain");
    domain.lock().session_id = Some(forge_primitives::SessionId::new(key.display()));

    // An idle Cancel arms nothing: there is no turn to exempt.
    workspace.dispatch(Command::Cancel { key: key.clone() }).expect("dispatch");
    assert!(!domain.lock().pending_cancel, "an idle cancel arms nothing");

    domain.lock().failed_turn_at = Some(std::time::SystemTime::now());
    domain.lock().turn_pending = true;
    workspace.dispatch(Command::Cancel { key: key.clone() }).expect("dispatch");
    assert!(domain.lock().pending_cancel, "a cancel over a live turn arms the stamp");
    assert!(workspace.session_failed_turn(&key).is_some(), "and leaves the standing mark in place");

    workspace
        .dispatch(Command::Prompt {
            key: key.clone(),
            text: "go".to_owned(),
            attachments: Vec::new(),
        })
        .expect("dispatch");
    assert!(
        workspace.session_failed_turn(&key).is_some(),
        "a prompt that only queues behind the busy turn keeps the failure mark - \
             the running turn is still the one that failed",
    );
    assert!(
        domain.lock().pending_cancel,
        "a prompt that only queues behind the busy turn keeps the cancel stamp - \
             its error Result still has to read as the reader's own cancel",
    );

    // The busy turn ends, and a prompt committed with nothing in flight
    // starts a new one: the stamp and the failure mark expire there, or
    // this turn's genuine failure would go unmarked.
    domain.lock().turn_pending = false;
    domain.lock().pending_cancel = true;
    workspace
        .dispatch(Command::Prompt {
            key: key.clone(),
            text: "go".to_owned(),
            attachments: Vec::new(),
        })
        .expect("dispatch");
    assert!(
        !domain.lock().pending_cancel,
        "a prompt committed with no turn in flight expires the stamp",
    );
    assert!(
        workspace.session_failed_turn(&key).is_none(),
        "and spends the previous turn's failure mark: the newest turn is this one",
    );
}

/// A committed prompt is the newest turn, so it spends the pending
/// continuation left by the failure before it - left standing, it would
/// resume a turn that is no longer the seat's newest.
#[test]
fn routing_drops_the_pending_nudge_on_a_prompt() {
    let (workspace, _update_rx) = Workspace::testing_stub();
    let key = SessionSlot::from_str_for_test("routing-nudge");
    workspace.register_domain_session(key.clone(), None);
    // Registers the sender, so dispatch takes the routed path rather
    // than the test-only synchronous fallback.
    workspace.mark_test_session_live(&key);
    let domain = workspace.domain_session_for(&key).expect("registered domain");
    domain.lock().session_id = Some(forge_primitives::SessionId::new(key.display()));
    domain.lock().auto_continue =
        Some(crate::domain_session::PendingAutoContinue { reason: "server_error".to_owned() });

    workspace
        .dispatch(Command::Prompt {
            key: key.clone(),
            text: "go".to_owned(),
            attachments: Vec::new(),
        })
        .expect("dispatch");

    assert!(
        domain.lock().auto_continue.is_none(),
        "a committed prompt is the newest turn, so the continuation for the old one goes",
    );
}

/// The review store write routes through the command bus: an
/// `UpsertReviewThread` dispatch lands in the redb store (observable
/// via the query-side load) and carries its confirmation back on the
/// responder - the overlay's at-risk flag depends on it.
#[test]
fn dispatch_buses_the_review_and_spinner_writes() {
    use forge_primitives::review::{ReviewAnchor, ReviewSide, ReviewStatus, ReviewThread};
    let (workspace, _update_rx) = Workspace::testing_stub();
    let db_dir = tempfile::tempdir().expect("tempdir");
    workspace
        .install_db_for_test(crate::store::Db::open(&db_dir.path().join("db.redb")).expect("db"));
    let thread = ReviewThread {
        id: "t1".to_owned(),
        anchor: ReviewAnchor {
            path: "src/x.rs".to_owned(),
            side: ReviewSide::New,
            line: 1,
            content_hash: 1,
            context: vec!["ctx".to_owned()],
            base_ref: "main".to_owned(),
            html: None,
        },
        comments: Vec::new(),
        status: ReviewStatus::Open,
        created_at: "t".to_owned(),
        updated_at: "t".to_owned(),
        commit: None,
    };

    let (respond_tx, mut respond_rx) = tokio::sync::oneshot::channel();
    workspace
        .dispatch(Command::UpsertReviewThread {
            project: "forge".to_owned(),
            branch: "feat".to_owned(),
            thread: thread.clone(),
            origin: None,
            sent_words: None,
            respond: Some(respond_tx),
        })
        .expect("dispatch");
    assert!(
        respond_rx.try_recv().expect("response present"),
        "an open store confirms the upsert on the responder"
    );
    let loaded = workspace.load_review_threads("forge", "feat").expect("load");
    assert_eq!(loaded.len(), 1, "the bus-routed upsert landed in the store");
}

/// The same for the retraction: a `DeleteReviewThread` dispatch removes
/// the thread from the store and confirms on the responder, and a
/// second delete of the same id confirms `false` rather than lying.
#[test]
fn dispatch_buses_the_review_delete() {
    use forge_primitives::review::{ReviewAnchor, ReviewSide, ReviewStatus, ReviewThread};
    let (workspace, _update_rx) = Workspace::testing_stub();
    let db_dir = tempfile::tempdir().expect("tempdir");
    workspace
        .install_db_for_test(crate::store::Db::open(&db_dir.path().join("db.redb")).expect("db"));
    let thread = ReviewThread {
        id: "t1".to_owned(),
        anchor: ReviewAnchor {
            path: "src/x.rs".to_owned(),
            side: ReviewSide::New,
            line: 1,
            content_hash: 1,
            context: vec!["ctx".to_owned()],
            base_ref: "main".to_owned(),
            html: None,
        },
        comments: Vec::new(),
        status: ReviewStatus::Open,
        created_at: "t".to_owned(),
        updated_at: "t".to_owned(),
        commit: None,
    };
    workspace.upsert_review_thread("forge", "feat", thread);

    let (respond_tx, mut respond_rx) = tokio::sync::oneshot::channel();
    workspace
        .dispatch(Command::DeleteReviewThread {
            project: "forge".to_owned(),
            branch: "feat".to_owned(),
            thread_id: "t1".to_owned(),
            respond: Some(respond_tx),
        })
        .expect("dispatch");
    assert!(
        respond_rx.try_recv().expect("response present"),
        "an open store confirms the delete on the responder"
    );
    let loaded = workspace.load_review_threads("forge", "feat").expect("load");
    assert!(loaded.is_empty(), "the bus-routed delete left the store empty");

    let (again_tx, mut again_rx) = tokio::sync::oneshot::channel();
    workspace
        .dispatch(Command::DeleteReviewThread {
            project: "forge".to_owned(),
            branch: "feat".to_owned(),
            thread_id: "t1".to_owned(),
            respond: Some(again_tx),
        })
        .expect("dispatch");
    assert!(!again_rx.try_recv().expect("response present"), "an absent id deletes nothing");
}

/// `/new` and `/resume` on a live seat swap the occupant through the
/// replacement path and keep the seat's cached vault approvals. The
/// full rule for which transitions clear or keep them - including seat
/// releases, failed pre-connect attempts and unhealed deaths - is
/// [`Workspace::clear_vault_seat_approvals`]'s.
#[test]
fn new_and_resume_keep_the_seats_cached_approvals() {
    use forge_agent::Agent;
    use forge_agent::client::AgentEvent;

    fn connected_event(session_id: &str, cwd: &str) -> AgentEvent {
        AgentEvent::Connected {
            session_id: session_id.to_owned(),
            cwd: cwd.to_owned(),
            current_model: forge_primitives::CurrentModel {
                resolved_id: "claude".to_owned(),
                display_name_short: "claude".to_owned(),
                display_name_long: "claude".to_owned(),
                requested_id: None,
                catalog_id: None,
                supports_effort: false,
                supported_effort_levels: Vec::new(),
                supports_auto_mode: None,
                supports_adaptive_thinking: None,
                is_authoritative: true,
            },
            available_models: Vec::new(),
            mode: None,
            history_updates: None,
            compaction_count: 0,
        }
    }

    let (workspace, _rx) = Workspace::testing_stub();
    let session = crate::vault_host::test_unlocked_vault_session().expect("a session");
    workspace.test_install_vault_session(Arc::clone(&session));
    let slot = SessionSlot::thread("TestOrg", "proj", "handoff-seat");
    let other = SessionSlot::orchestrator("TestOrg", "proj");
    session.test_seed_item_approval(&slot, "item-1", Some("password"), "rev-1");
    session.test_seed_item_approval(&other, "item-2", None, "rev-2");
    assert!(session.test_has_seat_approvals(&slot), "precondition: the seat is cached");

    let (handle, _agent_cmds) = Agent::testing_stub();
    let handle = Arc::new(handle);
    let (_cmd_tx, command_rx) = mpsc::unbounded_channel();
    let update_tx = workspace.update_sender();
    let mut updates = workspace.subscribe_answerer();
    let domain = Arc::new(Mutex::new(DomainSession::new(slot.clone(), Some(handle.clone()))));
    let mut task = SessionTask {
        key: slot.clone(),
        handle,
        command_rx,
        domain,
        update_tx,
        connected_once: true,
        workspace: Arc::downgrade(&workspace),
        compaction_count: 0,
        successor: None,
        teardown_done: None,
    };
    task.domain.lock().session_id = Some(SessionId::new("old-session-id"));

    let replaced_as = |updates: &mut tokio::sync::mpsc::UnboundedReceiver<SeatUpdate>| {
        std::iter::from_fn(|| updates.try_recv().ok()).find_map(|frame| match &*frame.update {
            SessionUpdate::SessionReplaced { key, session_id, .. } if key == &slot => {
                Some(session_id.as_str().to_owned())
            }
            _ => None,
        })
    };

    // `/new` lands as a replacement whose Connected carries the fresh id.
    let _ = task.translate_event(connected_event("new-session-id", "/tmp/forge"));
    assert_eq!(
        replaced_as(&mut updates).as_deref(),
        Some("new-session-id"),
        "precondition: the /new successor goes through the replacement path",
    );
    assert!(session.test_has_seat_approvals(&slot), "/new keeps the seat's cached approvals");
    assert!(
        session.test_has_item_approval(&slot, "item-1", Some("password")),
        "and the item entry it holds",
    );

    // `/resume` lands as the same replacement path with the resumed id.
    let _ = task.translate_event(connected_event("resumed-session-id", "/tmp/forge"));
    assert_eq!(
        replaced_as(&mut updates).as_deref(),
        Some("resumed-session-id"),
        "precondition: the /resume successor goes through the replacement path",
    );
    assert!(session.test_has_seat_approvals(&slot), "/resume keeps the seat's cached approvals");
    assert!(
        session.test_has_item_approval(&slot, "item-1", Some("password")),
        "and the item entry it holds",
    );
    assert!(
        session.test_has_seat_approvals(&other),
        "another seat's cached approvals are untouched too",
    );

    // The real command path for both commands also leaves the seat's
    // cached approvals intact.
    let (workspace, _rx) = Workspace::testing_stub();
    let session = crate::vault_host::test_unlocked_vault_session().expect("a session");
    workspace.test_install_vault_session(Arc::clone(&session));
    let slot = SessionSlot::thread("TestOrg", "proj", "command-seat");
    session.test_seed_item_approval(&slot, "item-3", Some("password"), "rev-3");
    let (handle, mut agent_rx) = Workspace::testing_stub_handle();
    workspace.pool.lock().insert(
        slot.clone(),
        PooledAgent {
            handle: Arc::new(handle),
            account: AccountKey("Openrouter".to_owned()),
            permission_mode: None,
            registration: None,
            session_id: "old-command-session".to_owned(),
        },
    );
    workspace
        .dispatch(Command::NewSession {
            key: slot.clone(),
            cwd: "/tmp".to_owned(),
            launch_settings: SessionLaunchSettings::default(),
            session_id: None,
            handoff_build: false,
        })
        .expect("dispatch new");
    assert!(
        session.test_has_item_approval(&slot, "item-3", Some("password")),
        "a dispatched /new keeps the seat's cached approvals",
    );
    workspace
        .dispatch(Command::ResumeSession {
            key: slot.clone(),
            session_id: "old-command-session".to_owned(),
            cwd: "/tmp".to_owned(),
            launch_settings: SessionLaunchSettings::default(),
        })
        .expect("dispatch resume");
    assert!(
        session.test_has_item_approval(&slot, "item-3", Some("password")),
        "a dispatched /resume keeps the seat's cached approvals",
    );
    let _ = agent_rx.try_recv();
    let _ = agent_rx.try_recv();
}

/// `/new` and `/resume` re-spawn on the already-pooled handle, where
/// the spawn-path stamp in `get_agent_handle_at_key` never
/// runs - the launch settings must pick the pooled session's mode up
/// at dispatch instead.
#[test]
fn respawn_commands_on_a_pooled_session_carry_its_mode() {
    use forge_primitives::permission::PermissionMode;
    let (workspace, _update_rx) = Workspace::testing_stub();
    // The slot is the routing key; the id it is pooled under is the
    // occupant, and the registration's third segment is that id.
    let session_id = "respawn-mode-test";
    let key = SessionSlot::from_str_for_test(session_id);
    let (handle, mut agent_rx) = Workspace::testing_stub_handle();
    workspace.pool.lock().insert(
        key.clone(),
        PooledAgent {
            handle: Arc::new(handle),
            account: AccountKey("Openrouter".to_owned()),
            permission_mode: Some(PermissionMode::BypassPermissions),
            registration: Some(forge_gateway::binding::Registration {
                org: "Busytools".to_owned(),
                project: "forge".to_owned(),
                session: session_id.to_owned(),
                account: AccountKey("Openrouter".to_owned()),
                provider: forge_primitives::account::Provider::Openrouter,
            }),
            session_id: session_id.to_owned(),
        },
    );

    let auto_settings = || SessionLaunchSettings {
        settings: Some(serde_json::json!({ "permissions": { "defaultMode": "auto" } })),
        ..SessionLaunchSettings::default()
    };
    workspace
        .dispatch(Command::NewSession {
            key: key.clone(),
            cwd: "/tmp".to_owned(),
            launch_settings: auto_settings(),
            session_id: None,
            handoff_build: false,
        })
        .expect("dispatch new");
    workspace
        .dispatch(Command::ResumeSession {
            key: key.clone(),
            session_id: "old-uuid".to_owned(),
            cwd: "/tmp".to_owned(),
            launch_settings: auto_settings(),
        })
        .expect("dispatch resume");

    let carried_mode = |value: &serde_json::Value| -> Option<String> {
        value
            .get("settings")
            .and_then(|s| s.get(SessionLaunchSettings::PERMISSIONS_KEY))
            .and_then(|p| p.get(SessionLaunchSettings::PERMISSIONS_DEFAULT_MODE_KEY))
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    };
    let first = agent_rx.try_recv().expect("new session agent command");
    let second = agent_rx.try_recv().expect("resume agent command");
    let forge_primitives::AgentCommand::NewSession {
        session_id: new_id, launch_settings: new, ..
    } = first
    else {
        panic!("expected a NewSession agent command");
    };
    let forge_primitives::AgentCommand::ResumeSession { launch_settings: resume, .. } = second
    else {
        panic!("expected a ResumeSession agent command");
    };
    assert_eq!(
        carried_mode(&new).as_deref(),
        Some("bypassPermissions"),
        "/new must carry the pooled session's mode, not the session default",
    );
    assert_eq!(
        carried_mode(&resume).as_deref(),
        Some("bypassPermissions"),
        "/resume must carry the pooled session's mode, not the session default",
    );
    // The respawn also re-registers with the gateway: the fresh env
    // set rides the launch settings as overrides, so the respawned
    // child is pointed at this generation's listener - under the id
    // it will run as, not the one it replaces.
    let base_url = |value: &serde_json::Value| -> Option<String> {
        value
            .get("env_overrides")
            .and_then(|e| e.get("ANTHROPIC_BASE_URL"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    };
    let minted = new_id.expect("`/new` starts under a minted id");
    assert_eq!(
        base_url(&new).as_deref(),
        Some(
            format!("http://127.0.0.1:{}/Busytools/forge/{minted}", workspace.gateway_port)
                .as_str()
        ),
        "`/new` stamps the base URL with the id it mints for the child",
    );
    assert_eq!(
        base_url(&resume).as_deref(),
        Some(
            format!("http://127.0.0.1:{}/Busytools/forge/old-uuid", workspace.gateway_port)
                .as_str()
        ),
        "`/resume` stamps the base URL with the transcript it re-enters",
    );
    assert_eq!(
        workspace.gateway.bindings.binding_for("Busytools", "forge", "old-uuid"),
        Some(AccountKey("Openrouter".to_owned())),
        "the binding follows the occupant the resume leaves running",
    );
    assert_eq!(
        workspace.gateway.bindings.binding_for("Busytools", "forge", &minted),
        None,
        "and the segment the new session left behind is dropped",
    );
    // The overrides carry only the non-empty gateway-owned keys, so
    // the empty shadows stay in the bridge env map. Carrying the
    // whole env would let a key declared in both layers revert to
    // its account value on respawn.
    let overrides =
        new.get("env_overrides").and_then(|e| e.as_object()).expect("env overrides present");
    assert_eq!(overrides.len(), 3, "only the non-empty gateway-owned keys are respawn overrides");
}

/// `/new` and `/resume` re-spawn on the already-pooled handle, where the
/// spawn-path stamp never runs. The project's canonical model is pinned
/// inside `stamp_respawn_overrides` (the `SessionTask` on the routed path,
/// the dispatch fallback in this test), not at the pre-dispatch
/// permission-mode block.
#[test]
fn respawn_commands_on_a_pooled_session_carry_the_project_model() {
    let dir = make_workspace_dir_declaring_model();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let key = SessionSlot::thread("Default", "forge", "respawn-model-test");
    let (handle, mut agent_rx) = Workspace::testing_stub_handle();
    workspace.pool.lock().insert(
        key.clone(),
        PooledAgent {
            handle: Arc::new(handle),
            account: AccountKey("OpenRouter-TM".to_owned()),
            permission_mode: None,
            registration: Some(forge_gateway::binding::Registration {
                org: "Default".to_owned(),
                project: "forge".to_owned(),
                session: key.display(),
                account: AccountKey("OpenRouter-TM".to_owned()),
                provider: forge_primitives::account::Provider::Openrouter,
            }),
            session_id: key.display(),
        },
    );

    // The caller's pin is the literal opus - exactly the string the
    // respawn must replace with the project's canonical model.
    let caller_settings = || SessionLaunchSettings {
        settings: Some(serde_json::json!({ "model": "opus" })),
        ..SessionLaunchSettings::default()
    };
    workspace
        .dispatch(Command::NewSession {
            key: key.clone(),
            cwd: "/tmp".to_owned(),
            launch_settings: caller_settings(),
            session_id: None,
            handoff_build: false,
        })
        .expect("dispatch new");
    workspace
        .dispatch(Command::ResumeSession {
            key: key.clone(),
            session_id: "old-uuid".to_owned(),
            cwd: "/tmp".to_owned(),
            launch_settings: caller_settings(),
        })
        .expect("dispatch resume");

    let carried_model = |value: &serde_json::Value| -> Option<String> {
        value
            .get("settings")
            .and_then(|settings| settings.get("model"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    };
    let first = agent_rx.try_recv().expect("new session agent command");
    let second = agent_rx.try_recv().expect("resume agent command");
    let forge_primitives::AgentCommand::NewSession { launch_settings: new, .. } = first else {
        panic!("expected a NewSession agent command");
    };
    let forge_primitives::AgentCommand::ResumeSession { launch_settings: resume, .. } = second
    else {
        panic!("expected a ResumeSession agent command");
    };
    assert_eq!(
        carried_model(&new).as_deref(),
        Some("deepseek-v4.1-flash"),
        "/new must carry the project's canonical model, not the caller's pin",
    );
    assert_eq!(
        carried_model(&resume).as_deref(),
        Some("deepseek-v4.1-flash"),
        "/resume must carry the project's canonical model, not the caller's pin",
    );
}

/// The shared staging for the respawn account tests: a tempdir carrying the
/// `Default/proj` config, the workspace booted on it, and a pooled live owner
/// for the orchestrator slot. `bound_account` binds `old-id` to an account
/// when set.
struct RespawnFixture {
    dir: tempfile::TempDir,
    workspace: Arc<Workspace>,
    slot: SessionSlot,
    owner: Arc<forge_agent::AgentHandle>,
    project_spelled: String,
}

impl RespawnFixture {
    fn new(
        org_accounts: &[&str],
        project_model: Option<&str>,
        accounts: &[AccountSpec<'_>],
        ready: &[&str],
        pooled_account: &str,
        pooled_provider: forge_primitives::account::Provider,
        bound_account: Option<&str>,
    ) -> Self {
        let dir = tempdir().expect("tempdir");
        let project_path = dir.path().join("project");
        std::fs::create_dir_all(&project_path).expect("project dir");
        let project_spelled = project_path.to_string_lossy().into_owned();
        write_forge_toml(
            dir.path(),
            "Default",
            org_accounts,
            "",
            &[("proj", &project_spelled, project_model)],
            accounts,
        );
        let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
        for account in ready {
            workspace.account_pool().set_loading(
                &AccountKey((*account).to_owned()),
                forge_gateway::LoadingState::Ready,
            );
        }
        let slot = SessionSlot::orchestrator("Default", "proj");
        let (handle, _handle_rx) = Workspace::testing_stub_handle();
        let owner = Arc::new(handle);
        workspace.pool.lock().insert(
            slot.clone(),
            PooledAgent {
                handle: Arc::clone(&owner),
                account: AccountKey(pooled_account.to_owned()),
                permission_mode: None,
                registration: Some(forge_gateway::binding::Registration {
                    org: "Default".to_owned(),
                    project: "proj".to_owned(),
                    session: "old-id".to_owned(),
                    account: AccountKey(pooled_account.to_owned()),
                    provider: pooled_provider,
                }),
                session_id: "old-id".to_owned(),
            },
        );
        if let Some(bound) = bound_account {
            workspace.gateway.bindings.bind(
                "Default",
                "proj",
                "old-id",
                AccountKey(bound.to_owned()),
            );
        }
        Self { dir, workspace, slot, owner, project_spelled }
    }

    fn rewrite_config(
        &self,
        org_accounts: &[&str],
        project_model: Option<&str>,
        accounts: &[AccountSpec<'_>],
    ) {
        write_forge_toml(
            self.dir.path(),
            "Default",
            org_accounts,
            "",
            &[("proj", &self.project_spelled, project_model)],
            accounts,
        );
    }
}

/// A respawn after the project's model pin moves to a model another account
/// serves rebinds the seat to that account, rather than keeping the
/// predecessor's account.
#[test]
fn respawn_after_a_project_model_change_rebinds_to_the_new_account() {
    use tracing_subscriber::layer::SubscriberExt as _;
    let accounts: [AccountSpec<'_>; 2] = [
        ("Old", "t-old", &["old-model"], "anthropic", None),
        ("New", "t-new", &["new-model"], "openrouter", Some("https://openrouter.ai/api")),
    ];
    let fixture = RespawnFixture::new(
        &["Old", "New"],
        Some("old-model"),
        &accounts,
        &["Old", "New"],
        "Old",
        forge_primitives::account::Provider::Anthropic,
        Some("Old"),
    );
    fixture.rewrite_config(&["Old", "New"], Some("new-model"), &accounts);
    let workspace = Arc::clone(&fixture.workspace);
    let slot = fixture.slot.clone();
    let owner = Arc::clone(&fixture.owner);
    workspace.reload_config().expect("the project pin change loads");
    assert_eq!(
        workspace.config_arc().projects[0].model.as_deref(),
        Some("new-model"),
        "precondition: the project pins the new model",
    );

    let logged = CapturedEventNames::default();
    let subscriber = tracing_subscriber::registry().with(logged.clone());
    let mut settings = SessionLaunchSettings::default();
    tracing::subscriber::with_default(subscriber, || {
        workspace
            .stamp_respawn_overrides(&slot, "new-id", &owner, &mut settings)
            .expect("the live owner's stamp returns its receipt");
    });

    assert!(logged.contains("respawn_rebound_account"), "the rebind is logged");
    let fields = logged.fields_for("respawn_rebound_account").expect("the rebind's fields");
    for needed in [
        "slot=Default/proj/orchestrator",
        "org=Default",
        "project=proj",
        "model=new-model",
        "from_account=Old",
        "to_account=New",
    ] {
        assert!(fields.contains(needed), "the rebind carries `{needed}`, got: {fields}");
    }
    assert_eq!(
        workspace
            .pool
            .lock()
            .get(&slot)
            .and_then(|entry| entry.registration.as_ref())
            .map(|registration| registration.account.clone()),
        Some(AccountKey("New".to_owned())),
        "the respawned registration names the account serving the project's new model",
    );
    assert_eq!(
        workspace
            .pool
            .lock()
            .get(&slot)
            .and_then(|entry| entry.registration.as_ref())
            .map(|registration| registration.provider),
        Some(forge_primitives::account::Provider::Openrouter),
        "the respawned registration provider follows the rebound account",
    );
    assert_eq!(
        workspace.gateway.bindings.binding_for("Default", "proj", "new-id"),
        Some(AccountKey("New".to_owned())),
        "the respawned child is bound to the new account",
    );
    assert_eq!(
        workspace.gateway.bindings.binding_for("Default", "proj", "old-id"),
        None,
        "the predecessor's binding is dropped",
    );
    assert_eq!(
        settings
            .settings
            .as_ref()
            .and_then(|settings| settings.get("model"))
            .and_then(serde_json::Value::as_str),
        Some("new-model"),
        "the respawned launch pins the project's new model",
    );
    assert_eq!(
        workspace.pool.lock().get(&slot).map(|entry| entry.account.clone()),
        Some(AccountKey("New".to_owned())),
        "the pooled entry records the new account too",
    );
}

/// A respawn with no live binding falls back to the registration account;
/// when that account declares the project's model it keeps it without
/// running selection, which would have picked the first pinned account.
#[test]
fn respawn_falls_back_to_the_registration_account_without_a_live_binding() {
    let accounts: [AccountSpec<'_>; 2] = [
        ("First", "t-first", &["shared-model"], "anthropic", None),
        ("Second", "t-second", &["shared-model"], "openrouter", Some("https://openrouter.ai/api")),
    ];
    let fixture = RespawnFixture::new(
        &["First", "Second"],
        Some("shared-model"),
        &accounts,
        &["First", "Second"],
        "Second",
        forge_primitives::account::Provider::Openrouter,
        None,
    );
    let workspace = Arc::clone(&fixture.workspace);
    assert_eq!(
        workspace
            .gateway
            .select_for("Default", "shared-model")
            .expect("both accounts declare the model"),
        AccountKey("First".to_owned()),
        "precondition: selection would pick First",
    );
    let slot = fixture.slot.clone();
    let owner = Arc::clone(&fixture.owner);

    let mut settings = SessionLaunchSettings::default();
    workspace
        .stamp_respawn_overrides(&slot, "new-id", &owner, &mut settings)
        .expect("the live owner's stamp returns its receipt");

    assert_eq!(
        workspace
            .pool
            .lock()
            .get(&slot)
            .and_then(|entry| entry.registration.as_ref())
            .map(|registration| registration.account.clone()),
        Some(AccountKey("Second".to_owned())),
        "the respawn keeps the registration account that declares the model",
    );
    assert_eq!(
        workspace.pool.lock().get(&slot).map(|entry| entry.account.clone()),
        Some(AccountKey("Second".to_owned())),
        "the pooled entry records the same account",
    );
    assert_eq!(
        workspace.gateway.bindings.binding_for("Default", "proj", "new-id"),
        Some(AccountKey("Second".to_owned())),
        "the new id binds to the registration account",
    );
    assert_eq!(
        workspace.gateway.bindings.binding_for("Default", "proj", "old-id"),
        None,
        "the predecessor's binding stays absent",
    );
}

/// A respawn keeps the live bound account when it still declares the
/// project's model, even when re-running selection would pick another
/// account; the live binding is the candidate and is written back to the
/// registration when it differs from the spawn-time account.
#[test]
fn respawn_keeps_a_declaring_bound_account_over_selection() {
    let accounts: [AccountSpec<'_>; 2] = [
        ("First", "t-first", &["shared-model"], "anthropic", None),
        ("Second", "t-second", &["shared-model"], "openrouter", Some("https://openrouter.ai/api")),
    ];
    let fixture = RespawnFixture::new(
        &["First", "Second"],
        Some("shared-model"),
        &accounts,
        &["First", "Second"],
        "First",
        forge_primitives::account::Provider::Anthropic,
        Some("Second"),
    );
    let workspace = Arc::clone(&fixture.workspace);
    assert_eq!(
        workspace
            .gateway
            .select_for("Default", "shared-model")
            .expect("both accounts declare the model"),
        AccountKey("First".to_owned()),
        "precondition: selection would pick First",
    );
    let slot = fixture.slot.clone();
    let owner = Arc::clone(&fixture.owner);

    let mut settings = SessionLaunchSettings::default();
    workspace
        .stamp_respawn_overrides(&slot, "new-id", &owner, &mut settings)
        .expect("the live owner's stamp returns its receipt");

    assert_eq!(
        workspace
            .pool
            .lock()
            .get(&slot)
            .and_then(|entry| entry.registration.as_ref())
            .map(|registration| registration.account.clone()),
        Some(AccountKey("Second".to_owned())),
        "the respawn keeps the live bound account that declares the model",
    );
    assert_eq!(
        workspace.gateway.bindings.binding_for("Default", "proj", "new-id"),
        Some(AccountKey("Second".to_owned())),
        "and binds the new id to it",
    );
    assert_eq!(
        workspace.gateway.bindings.binding_for("Default", "proj", "old-id"),
        None,
        "the predecessor's binding is dropped",
    );
    assert_eq!(
        workspace.pool.lock().get(&slot).map(|entry| entry.account.clone()),
        Some(AccountKey("Second".to_owned())),
        "the pooled entry records the same account",
    );
    assert_eq!(
        workspace
            .pool
            .lock()
            .get(&slot)
            .and_then(|entry| entry.registration.as_ref())
            .map(|registration| registration.provider),
        Some(forge_primitives::account::Provider::Openrouter),
        "the registration provider follows the kept live bound account",
    );
}

/// A respawn whose live binding names a cooling account moves to an
/// eligible account declaring the project's model instead of keeping the
/// cooled one.
#[test]
fn respawn_moves_off_a_cooling_bound_account() {
    let accounts: [AccountSpec<'_>; 2] = [
        ("First", "t-first", &["shared-model"], "anthropic", None),
        ("Second", "t-second", &["shared-model"], "openrouter", Some("https://openrouter.ai/api")),
    ];
    let fixture = RespawnFixture::new(
        &["First", "Second"],
        Some("shared-model"),
        &accounts,
        &["First", "Second"],
        "Second",
        forge_primitives::account::Provider::Openrouter,
        Some("Second"),
    );
    let workspace = Arc::clone(&fixture.workspace);
    let slot = fixture.slot.clone();
    let owner = Arc::clone(&fixture.owner);
    let future = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
    let future_unix_secs = future
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the future lies after the Unix epoch")
        .as_secs();
    assert!(
        workspace.gateway.bindings.bind(
            "Default",
            "proj",
            "other-id",
            AccountKey("Second".to_owned()),
        ),
        "the helper segment binds Second",
    );
    workspace.gateway.report_rate_limit("Default", "proj", "other-id", Some(future_unix_secs));
    assert_eq!(
        workspace.gateway.bindings.binding_for("Default", "proj", "old-id"),
        Some(AccountKey("Second".to_owned())),
        "precondition: the replaced occupant's live binding still names the cooling account",
    );

    let mut settings = SessionLaunchSettings::default();
    workspace
        .stamp_respawn_overrides(&slot, "new-id", &owner, &mut settings)
        .expect("the live owner's stamp returns its receipt");

    assert_eq!(
        workspace
            .pool
            .lock()
            .get(&slot)
            .and_then(|entry| entry.registration.as_ref())
            .map(|registration| registration.account.clone()),
        Some(AccountKey("First".to_owned())),
        "the respawn moves off the cooling account to one that can serve the model",
    );
    assert_eq!(
        workspace
            .pool
            .lock()
            .get(&slot)
            .and_then(|entry| entry.registration.as_ref())
            .map(|registration| registration.provider),
        Some(forge_primitives::account::Provider::Anthropic),
        "the registration provider follows the replacement account",
    );
    assert_eq!(
        workspace.pool.lock().get(&slot).map(|entry| entry.account.clone()),
        Some(AccountKey("First".to_owned())),
        "the pooled entry records the replacement account",
    );
    assert_eq!(
        workspace.gateway.bindings.binding_for("Default", "proj", "new-id"),
        Some(AccountKey("First".to_owned())),
        "the respawned child is bound to the replacement account",
    );
    assert_eq!(
        workspace.gateway.bindings.binding_for("Default", "proj", "old-id"),
        None,
        "the predecessor's binding is dropped",
    );
}

/// A respawn whose every account is cooling cannot select a replacement:
/// the failed selection keeps the live bound account, logs the failure at
/// warn and moves its binding to the new id.
#[test]
fn respawn_keeps_a_cooling_bound_account_when_every_account_is_cooling() {
    use tracing_subscriber::layer::SubscriberExt as _;
    let accounts: [AccountSpec<'_>; 2] = [
        ("First", "t-first", &["shared-model"], "anthropic", None),
        ("Second", "t-second", &["shared-model"], "openrouter", Some("https://openrouter.ai/api")),
    ];
    let fixture = RespawnFixture::new(
        &["First", "Second"],
        Some("shared-model"),
        &accounts,
        &["First", "Second"],
        "Second",
        forge_primitives::account::Provider::Openrouter,
        Some("Second"),
    );
    let workspace = Arc::clone(&fixture.workspace);
    let slot = fixture.slot.clone();
    let owner = Arc::clone(&fixture.owner);
    let future = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
    let future_unix_secs = future
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the future lies after the Unix epoch")
        .as_secs();
    assert!(
        workspace.gateway.bindings.bind(
            "Default",
            "proj",
            "cool-first",
            AccountKey("First".to_owned()),
        ),
        "the helper segment binds First",
    );
    workspace.gateway.report_rate_limit("Default", "proj", "cool-first", Some(future_unix_secs));
    assert!(
        workspace.gateway.bindings.bind(
            "Default",
            "proj",
            "cool-second",
            AccountKey("Second".to_owned()),
        ),
        "the helper segment binds Second",
    );
    workspace.gateway.report_rate_limit("Default", "proj", "cool-second", Some(future_unix_secs));
    assert!(
        workspace.gateway.is_cooling(&AccountKey("First".to_owned())),
        "precondition: First is cooling",
    );
    assert!(
        workspace.gateway.is_cooling(&AccountKey("Second".to_owned())),
        "precondition: Second is cooling",
    );
    assert_eq!(
        workspace.gateway.bindings.binding_for("Default", "proj", "old-id"),
        Some(AccountKey("Second".to_owned())),
        "precondition: the replaced occupant's live binding still names Second",
    );

    let logged = CapturedEventNames::default();
    let subscriber = tracing_subscriber::registry().with(logged.clone());
    let mut settings = SessionLaunchSettings::default();
    tracing::subscriber::with_default(subscriber, || {
        workspace
            .stamp_respawn_overrides(&slot, "new-id", &owner, &mut settings)
            .expect("the live owner's stamp returns its receipt");
    });

    assert!(logged.contains("respawn_account_selection_failed"), "the failed selection is logged");
    assert_eq!(
        logged.level_for("respawn_account_selection_failed"),
        Some(tracing::Level::WARN),
        "the selection failure logs at warn",
    );
    let fields =
        logged.fields_for("respawn_account_selection_failed").expect("the warning's fields");
    for needed in [
        "slot=Default/proj/orchestrator",
        "org=Default",
        "project=proj",
        "model=shared-model",
        "account=Second",
        "error=BudgetExhausted",
    ] {
        assert!(fields.contains(needed), "the warning carries `{needed}`, got: {fields}");
    }
    assert_eq!(
        workspace
            .pool
            .lock()
            .get(&slot)
            .and_then(|entry| entry.registration.as_ref())
            .map(|registration| registration.account.clone()),
        Some(AccountKey("Second".to_owned())),
        "the failed selection keeps the cooling bound account",
    );
    assert_eq!(
        workspace
            .pool
            .lock()
            .get(&slot)
            .and_then(|entry| entry.registration.as_ref())
            .map(|registration| registration.provider),
        Some(forge_primitives::account::Provider::Openrouter),
        "the registration provider stays the kept account's provider",
    );
    assert_eq!(
        workspace.pool.lock().get(&slot).map(|entry| entry.account.clone()),
        Some(AccountKey("Second".to_owned())),
        "the pooled entry records the kept account",
    );
    assert_eq!(
        workspace.gateway.bindings.binding_for("Default", "proj", "new-id"),
        Some(AccountKey("Second".to_owned())),
        "the kept account's binding follows the new id",
    );
    assert_eq!(
        workspace.gateway.bindings.binding_for("Default", "proj", "old-id"),
        None,
        "the predecessor's binding is dropped",
    );
    assert_eq!(
        settings.env_overrides.len(),
        3,
        "the respawn stamps the three non-empty gateway keys",
    );
}

/// A respawn whose account selection cannot run keeps the bound account
/// and moves its binding to the new id; the bound-forward refusal is covered
/// by the gateway's `a_bound_forward_with_an_undeclared_model_refuses_loudly`
/// and this test covers binding carry-over.
#[test]
fn respawn_keeps_the_bound_account_when_selection_cannot_run() {
    use tracing_subscriber::layer::SubscriberExt as _;
    let accounts: [AccountSpec<'_>; 2] = [
        ("Old", "t-old", &["old-model"], "anthropic", None),
        ("New", "t-new", &["new-model"], "anthropic", None),
    ];
    // New stays Loading, so the walk finds no eligible account.
    let fixture = RespawnFixture::new(
        &["Old", "New"],
        Some("new-model"),
        &accounts,
        &["Old"],
        "Old",
        forge_primitives::account::Provider::Anthropic,
        Some("Old"),
    );
    let workspace = Arc::clone(&fixture.workspace);
    let slot = fixture.slot.clone();
    let owner = Arc::clone(&fixture.owner);

    let logged = CapturedEventNames::default();
    let subscriber = tracing_subscriber::registry().with(logged.clone());
    let mut settings = SessionLaunchSettings::default();
    tracing::subscriber::with_default(subscriber, || {
        workspace
            .stamp_respawn_overrides(&slot, "new-id", &owner, &mut settings)
            .expect("the live owner's stamp returns its receipt");
    });

    assert!(logged.contains("respawn_account_selection_failed"), "the failed selection is logged");
    assert_eq!(
        logged.level_for("respawn_account_selection_failed"),
        Some(tracing::Level::WARN),
        "the selection failure logs at warn",
    );
    let fields =
        logged.fields_for("respawn_account_selection_failed").expect("the warning's fields");
    for needed in [
        "slot=Default/proj/orchestrator",
        "org=Default",
        "project=proj",
        "model=new-model",
        "account=Old",
        "error=NoEligibleAccount",
    ] {
        assert!(fields.contains(needed), "the warning carries `{needed}`, got: {fields}");
    }
    assert_eq!(
        workspace
            .pool
            .lock()
            .get(&slot)
            .and_then(|entry| entry.registration.as_ref())
            .map(|registration| registration.account.clone()),
        Some(AccountKey("Old".to_owned())),
        "a selection that cannot run leaves the bound account in place",
    );
    assert_eq!(
        workspace.gateway.bindings.binding_for("Default", "proj", "new-id"),
        Some(AccountKey("Old".to_owned())),
        "the bound account's binding follows the new id",
    );
    assert_eq!(
        workspace.gateway.bindings.binding_for("Default", "proj", "old-id"),
        None,
        "and the old id keeps no binding",
    );
}

/// A project with no model runs no account re-evaluation: a respawn keeps
/// the bound account silently, logging neither a rebind nor a failure.
#[test]
fn respawn_with_no_project_model_keeps_candidate_without_warning() {
    use tracing_subscriber::layer::SubscriberExt as _;
    let accounts: [AccountSpec<'_>; 1] = [("Old", "t-old", &["old-model"], "anthropic", None)];
    let fixture = RespawnFixture::new(
        &["Old"],
        None,
        &accounts,
        &["Old"],
        "Old",
        forge_primitives::account::Provider::Anthropic,
        Some("Old"),
    );
    let workspace = Arc::clone(&fixture.workspace);
    let slot = fixture.slot.clone();
    let owner = Arc::clone(&fixture.owner);

    let logged = CapturedEventNames::default();
    let subscriber = tracing_subscriber::registry().with(logged.clone());
    let mut settings = SessionLaunchSettings::default();
    tracing::subscriber::with_default(subscriber, || {
        workspace
            .stamp_respawn_overrides(&slot, "new-id", &owner, &mut settings)
            .expect("the live owner's stamp returns its receipt");
    });

    assert!(
        !logged.contains("respawn_account_selection_failed"),
        "a project without a model logs no selection failure",
    );
    assert!(
        !logged.contains("respawn_rebound_account"),
        "a project without a model logs no account rebind",
    );
    assert_eq!(
        workspace
            .pool
            .lock()
            .get(&slot)
            .and_then(|entry| entry.registration.as_ref())
            .map(|registration| registration.account.clone()),
        Some(AccountKey("Old".to_owned())),
        "the pooled registration keeps the bound account",
    );
    assert_eq!(
        workspace.pool.lock().get(&slot).map(|entry| entry.account.clone()),
        Some(AccountKey("Old".to_owned())),
        "the pooled entry keeps the bound account",
    );
    assert_eq!(
        workspace.gateway.bindings.binding_for("Default", "proj", "new-id"),
        Some(AccountKey("Old".to_owned())),
        "the bound account's binding follows the new id",
    );
    assert_eq!(
        workspace.gateway.bindings.binding_for("Default", "proj", "old-id"),
        None,
        "and the old id keeps no binding",
    );
}

/// The shared assertions after a no-model respawn stamps: the cooling bound
/// account is kept, the gateway keys are stamped, the new id carries the
/// binding, the old id's is dropped, and no account selection ran.
fn assert_respawn_kept_the_cooling_account(
    workspace: &Workspace,
    slot: &SessionSlot,
    settings: &SessionLaunchSettings,
    logged: &CapturedEventNames,
    kept_message: &str,
) {
    assert_eq!(
        workspace
            .pool
            .lock()
            .get(slot)
            .and_then(|entry| entry.registration.as_ref())
            .map(|registration| registration.account.clone()),
        Some(AccountKey("Old".to_owned())),
        "{kept_message}",
    );
    assert_eq!(
        workspace
            .pool
            .lock()
            .get(slot)
            .and_then(|entry| entry.registration.as_ref())
            .map(|registration| registration.provider),
        Some(forge_primitives::account::Provider::Anthropic),
        "the registration provider stays the kept account's provider",
    );
    assert_eq!(
        workspace.pool.lock().get(slot).map(|entry| entry.account.clone()),
        Some(AccountKey("Old".to_owned())),
        "the pooled entry records the kept account",
    );
    assert_eq!(
        settings.env_overrides.len(),
        3,
        "the respawn stamps the three non-empty gateway keys",
    );
    assert!(
        settings
            .env_overrides
            .get("ANTHROPIC_BASE_URL")
            .is_some_and(|base| base.ends_with("/Default/proj/new-id")),
        "the base URL names this listener and the three routing segments",
    );
    assert_eq!(
        workspace.gateway.bindings.binding_for("Default", "proj", "new-id"),
        Some(AccountKey("Old".to_owned())),
        "the kept account's binding follows the new id",
    );
    assert_eq!(
        workspace.gateway.bindings.binding_for("Default", "proj", "old-id"),
        None,
        "the predecessor's binding is dropped",
    );
    assert!(
        !logged.contains("respawn_account_selection_failed"),
        "no selection runs, so no selection failure is logged",
    );
    assert!(
        !logged.contains("respawn_rebound_account"),
        "no selection runs, so no account rebind is logged",
    );
}

/// A respawn with no project model runs no account selection: a cooling
/// bound account is kept and bound to the new id rather than spinning on
/// the cooling check under the pool lock.
#[test]
fn respawn_keeps_a_cooling_bound_account_when_no_project_model_runs_no_selection() {
    use tracing_subscriber::layer::SubscriberExt as _;
    let accounts: [AccountSpec<'_>; 1] = [("Old", "t-old", &["old-model"], "anthropic", None)];
    let fixture = RespawnFixture::new(
        &["Old"],
        None,
        &accounts,
        &["Old"],
        "Old",
        forge_primitives::account::Provider::Anthropic,
        Some("Old"),
    );
    let workspace = Arc::clone(&fixture.workspace);
    let slot = fixture.slot.clone();
    let owner = Arc::clone(&fixture.owner);
    let future = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
    let future_unix_secs = future
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the future lies after the Unix epoch")
        .as_secs();
    assert!(
        workspace.gateway.bindings.bind(
            "Default",
            "proj",
            "cool-old",
            AccountKey("Old".to_owned()),
        ),
        "the helper segment binds Old",
    );
    workspace.gateway.report_rate_limit("Default", "proj", "cool-old", Some(future_unix_secs));
    assert!(
        workspace.gateway.is_cooling(&AccountKey("Old".to_owned())),
        "precondition: the bound account is cooling",
    );
    assert_eq!(
        workspace.gateway.bindings.binding_for("Default", "proj", "old-id"),
        Some(AccountKey("Old".to_owned())),
        "precondition: the replaced occupant's live binding names the cooling account",
    );

    let logged = CapturedEventNames::default();
    let subscriber = tracing_subscriber::registry().with(logged.clone());
    let mut settings = SessionLaunchSettings::default();
    tracing::subscriber::with_default(subscriber, || {
        workspace
            .stamp_respawn_overrides(&slot, "new-id", &owner, &mut settings)
            .expect("the live owner's stamp returns its receipt");
    });

    assert_respawn_kept_the_cooling_account(
        &workspace,
        &slot,
        &settings,
        &logged,
        "no project model runs no selection, so the cooling bound account is kept",
    );
}

/// A respawn whose project disappeared from the config runs no account
/// selection either: a cooling bound account is kept and bound to the new
/// id rather than spinning on the cooling check under the pool lock.
#[test]
fn respawn_keeps_a_cooling_bound_account_when_the_project_is_gone() {
    use tracing_subscriber::layer::SubscriberExt as _;
    let accounts: [AccountSpec<'_>; 1] = [("Old", "t-old", &["old-model"], "anthropic", None)];
    let fixture = RespawnFixture::new(
        &["Old"],
        None,
        &accounts,
        &["Old"],
        "Old",
        forge_primitives::account::Provider::Anthropic,
        Some("Old"),
    );
    // The org must keep a project for the config to load, so rename the
    // project out from under the slot rather than emptying the org.
    write_forge_toml(
        fixture.dir.path(),
        "Default",
        &["Old"],
        "",
        &[("other", &fixture.project_spelled, None)],
        &accounts,
    );
    let workspace = Arc::clone(&fixture.workspace);
    let slot = fixture.slot.clone();
    let owner = Arc::clone(&fixture.owner);
    workspace.reload_config().expect("the project removal loads");
    assert!(
        workspace.project_for_slot(&slot).is_none(),
        "precondition: the project is gone from the config",
    );
    let future = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
    let future_unix_secs = future
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the future lies after the Unix epoch")
        .as_secs();
    assert!(
        workspace.gateway.bindings.bind(
            "Default",
            "proj",
            "cool-old",
            AccountKey("Old".to_owned()),
        ),
        "the helper segment binds Old",
    );
    workspace.gateway.report_rate_limit("Default", "proj", "cool-old", Some(future_unix_secs));
    assert!(
        workspace.gateway.is_cooling(&AccountKey("Old".to_owned())),
        "precondition: the bound account is cooling",
    );

    let logged = CapturedEventNames::default();
    let subscriber = tracing_subscriber::registry().with(logged.clone());
    let mut settings = SessionLaunchSettings::default();
    tracing::subscriber::with_default(subscriber, || {
        workspace
            .stamp_respawn_overrides(&slot, "new-id", &owner, &mut settings)
            .expect("the live owner's stamp returns its receipt");
    });

    assert_respawn_kept_the_cooling_account(
        &workspace,
        &slot,
        &settings,
        &logged,
        "no project runs no selection, so the cooling bound account is kept",
    );
}

/// A session that spawned with no project mode must not gain a
/// fallback mode at dispatch: the launcher's own session default
/// survives a respawn.
#[test]
fn respawn_commands_on_a_session_with_no_mode_keep_the_launcher_default() {
    let (workspace, _update_rx) = Workspace::testing_stub();
    let key = SessionSlot::from_str_for_test("respawn-modeless-test");
    let (handle, mut agent_rx) = Workspace::testing_stub_handle();
    workspace.pool.lock().insert(
        key.clone(),
        PooledAgent {
            handle: Arc::new(handle),
            account: AccountKey("Plain".to_owned()),
            permission_mode: None,
            registration: None,
            session_id: "pooled-session".to_owned(),
        },
    );

    workspace
        .dispatch(Command::NewSession {
            key: key.clone(),
            cwd: "/tmp".to_owned(),
            launch_settings: SessionLaunchSettings {
                // "plan", not the real launcher default "auto": an Auto
                // fallback mutant would survive an auto seed.
                settings: Some(serde_json::json!({ "permissions": { "defaultMode": "plan" } })),
                ..SessionLaunchSettings::default()
            },
            session_id: None,
            handoff_build: false,
        })
        .expect("dispatch new");

    let forge_primitives::AgentCommand::NewSession { launch_settings, .. } =
        agent_rx.try_recv().expect("new session agent command")
    else {
        panic!("expected a NewSession agent command");
    };
    let carried = launch_settings
        .get("settings")
        .and_then(|s| s.get(SessionLaunchSettings::PERMISSIONS_KEY))
        .and_then(|p| p.get(SessionLaunchSettings::PERMISSIONS_DEFAULT_MODE_KEY))
        .and_then(serde_json::Value::as_str);
    assert_eq!(
        carried,
        Some("plan"),
        "a session with no project mode must keep the launcher's session default",
    );
    // The pool entry carries no registration, so the respawn stays
    // direct: no gateway-owned key rides the overrides, and the
    // child keeps whatever credential its launch settings compose.
    let overrides_empty = launch_settings
        .get("env_overrides")
        .and_then(|e| e.as_object())
        .is_none_or(serde_json::Map::is_empty);
    assert!(
        overrides_empty,
        "a None-registration respawn applies no gateway overrides: {launch_settings}",
    );
}

// ---- Session-task routing tests ----
//
// A routed command names the slot, and the `SessionTask` is
// registered under that same slot, so nothing has to be migrated
// when the occupant changes. What these tests pin is what still
// moves on its own: pool membership when a task exits, and the
// binding a slot's occupant reads.

/// Seed `command_senders`, `pool`, and `domain_handles` at `key`
/// against a fresh stub handle so `Workspace::dispatch` will
/// route through the `SessionTask`-style fast path (rather than
/// the test-only direct fallback). Returns the routed-command
/// receiver so the test can assert on what flows through.
fn install_fake_session_task(
    workspace: &Arc<Workspace>,
    key: &SessionSlot,
) -> mpsc::UnboundedReceiver<Command> {
    let (handle, _agent_rx) = Workspace::testing_stub_handle();
    let arc = Arc::new(handle);
    workspace.pool.lock().insert(
        key.clone(),
        PooledAgent {
            handle: Arc::clone(&arc),
            account: AccountKey("test".to_owned()),
            permission_mode: None,
            registration: None,
            session_id: "pooled-session".to_owned(),
        },
    );
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel::<Command>();
    workspace.command_senders.lock().insert(key.clone(), cmd_tx);
    let domain = workspace.register_domain_session(key.clone(), Some(arc));
    domain.lock().session_id = Some(forge_primitives::SessionId::new(key.display()));
    cmd_rx
}

/// **A prompt a dead task never receives spends the turn it committed.**
/// The send is refused, so no Result will ever serve it; leaving
/// `turn_pending` set draws a turn in flight on the header that nothing
/// can close.
#[test]
fn a_prompt_a_dead_task_never_receives_leaves_no_turn_in_flight() {
    use crate::store::sessions::SeatState;

    let dir = tempdir().expect("tempdir");
    let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_path_buf());
    ws.install_db_for_test(crate::store::Db::open(&dir.path().join("db.redb")).expect("db"));
    let key = SessionSlot::orchestrator("TestOrg", "forge");
    ws.record_session_id("TestOrg", "forge", "orchestrator", "id-1");
    ws.record_seat_state(&key, SeatState::Working);
    let receiver = install_fake_session_task(&ws, &key);
    drop(receiver);

    let refused = ws.dispatch(Command::Prompt {
        key: key.clone(),
        text: "hello".to_owned(),
        attachments: Vec::new(),
    });

    assert!(refused.is_err(), "the dead task refuses the prompt");
    let domain = ws.domain_session_for(&key).expect("the fixture registers the seat");
    assert!(
        !domain.lock().turn_in_flight(),
        "a refused prompt leaves no turn in flight for the header",
    );
    assert_eq!(
        ws.stored_seat_state(&key),
        Some(SeatState::Idle),
        "and the row must not say a turn is running for a prompt no task ever saw",
    );
}

/// **A refused prompt writes the row from the predicate, not a blind
/// Idle.** Background work still reported is working, so the seat stays
/// Working.
#[test]
fn a_prompt_a_dead_task_never_receives_leaves_the_seat_working_only_for_live_background_work() {
    use crate::store::sessions::SeatState;

    let dir = tempdir().expect("tempdir");
    let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_path_buf());
    ws.install_db_for_test(crate::store::Db::open(&dir.path().join("db.redb")).expect("db"));
    let key = SessionSlot::orchestrator("TestOrg", "forge");
    ws.record_session_id("TestOrg", "forge", "orchestrator", "id-1");
    ws.record_seat_state(&key, SeatState::Idle);
    let receiver = install_fake_session_task(&ws, &key);
    drop(receiver);
    let domain = ws.domain_session_for(&key).expect("the fixture registers the seat");
    domain.lock().background_work = true;

    let refused = ws.dispatch(Command::Prompt {
        key: key.clone(),
        text: "hello".to_owned(),
        attachments: Vec::new(),
    });

    assert!(refused.is_err(), "the dead task refuses the prompt");
    assert_eq!(
        ws.stored_seat_state(&key),
        Some(SeatState::Working),
        "background work still reads working, so the row follows the predicate",
    );
}

/// **The turn is on the row before the CLI hears of it.** A boot that
/// finds the seat working hands it the restart note, so a crash
/// between this send and the turn's Result leaves the interrupted turn
/// standing rather than reading as a seat that was parked. Both prompt
/// arms mark it: a send the reader typed, and the `PromptUnder` a
/// handoff's note and a peer's message arrive as.
#[test]
fn a_committed_turn_marks_the_seat_working() {
    use crate::store::sessions::SeatState;

    let dir = tempdir().expect("tempdir");
    let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_path_buf());
    ws.install_db_for_test(crate::store::Db::open(&dir.path().join("db.redb")).expect("db"));
    let key = SessionSlot::orchestrator("TestOrg", "forge");
    let _commands = install_fake_session_task(&ws, &key);
    ws.record_session_id("TestOrg", "forge", "orchestrator", "id-1");

    for (label, command) in [
        (
            "a typed prompt",
            Command::Prompt {
                key: key.clone(),
                text: "start the turn".to_owned(),
                attachments: Vec::new(),
            },
        ),
        (
            "a handoff's note",
            Command::PromptUnder {
                key: key.clone(),
                text: "continue from the brief".to_owned(),
                attachments: Vec::new(),
                uuid: "note-id".to_owned(),
                source: crate::protocol::PromptSource::Forge,
                dispatch_id: None,
            },
        ),
    ] {
        ws.record_seat_state(&key, SeatState::Idle);
        ws.domain_session_for(&key).expect("the fixture registers the seat").lock().reset_turns();

        ws.dispatch(command).expect("the live task takes the prompt");

        assert_eq!(
            ws.stored_seat_state(&key),
            Some(SeatState::Working),
            "{label} starts a turn, so the row says one is in flight",
        );
    }
}

/// The close door is the one close that outlives the process: a bare
/// boot leaves the project shut, while opening it again resumes the
/// stored occupant.
#[test]
fn the_close_door_closes_the_orchestrator_row() {
    use crate::store::sessions::SeatState;

    let dir = tempdir().expect("tempdir");
    let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_path_buf());
    ws.install_db_for_test(crate::store::Db::open(&dir.path().join("db.redb")).expect("db"));
    let key = SessionSlot::orchestrator("TestOrg", "forge");
    ws.record_session_id("TestOrg", "forge", "orchestrator", "id-1");
    ws.record_seat_state(&key, SeatState::Working);

    ws.dispatch(Command::CloseSession { session_key: key.clone() }).expect("the close dispatches");

    assert_eq!(
        ws.stored_seat_state(&key),
        Some(SeatState::Closed),
        "a closed orchestrator is not reopened by a bare boot",
    );

    // **The task a close tore down can still land a write.** A Result
    // being translated and a buffered swap both write through this door
    // after the close; neither may reopen the project the user shut.
    for late in [SeatState::Idle, SeatState::Working] {
        ws.record_seat_state(&key, late);
        assert_eq!(
            ws.stored_seat_state(&key),
            Some(SeatState::Closed),
            "a late {late:?} write leaves the close as the last word",
        );
    }
}

/// **A `/new` a dying task drains after the close does not reopen the
/// row.** The mint is a swap, not an opening door: it records the id
/// the successor runs under and leaves the reader's close standing.
#[test]
fn a_fresh_id_for_a_closed_seat_leaves_it_closed() {
    use crate::store::sessions::SeatState;

    let dir = tempdir().expect("tempdir");
    let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_path_buf());
    ws.install_db_for_test(crate::store::Db::open(&dir.path().join("db.redb")).expect("db"));
    let key = SessionSlot::orchestrator("TestOrg", "forge");
    ws.record_session_id("TestOrg", "forge", "orchestrator", "id-1");
    ws.record_seat_state(&key, SeatState::Closed);

    let minted = ws.fresh_session_id_for(&key);

    assert_eq!(
        ws.stored_seat_state(&key),
        Some(SeatState::Closed),
        "a swap leaves the close as the last word",
    );
    assert_eq!(
        ws.stored_session_id(key.org(), key.project(), key.label()).expect("read"),
        Some(minted),
        "and the row still names the occupant the swap minted",
    );
}

/// **Opening a closed project is the reader's act, and it reopens the
/// row.** Closing is not forgetting: the named spawn resumes the stored
/// occupant and marks the seat open, or the project could never be
/// opened again.
#[tokio::test]
async fn a_named_spawn_reopens_a_closed_orchestrator() {
    use crate::store::sessions::SeatState;

    let dir = tempdir().expect("tempdir");
    let project = tempdir().expect("project");
    let workspace = boot_orchestrator_workspace(dir.path(), project.path());
    let key = SessionSlot::orchestrator("Default", "forge");
    workspace.record_session_id(
        "Default",
        "forge",
        "orchestrator",
        "11111111-2222-3333-4444-555555555555",
    );
    workspace.record_seat_state(&key, SeatState::Closed);

    let mut updates = workspace.subscribe_mirror();
    spawn_orchestrator(&workspace, false, None);
    let (connected, _note) =
        orchestrator_boot_frames(&mut updates, &key, Duration::from_millis(200)).await;
    assert!(connected, "the orchestrator connects");

    assert_eq!(
        workspace.stored_seat_state(&key),
        Some(SeatState::Idle),
        "a named spawn is an opening door",
    );
    forge_agent::set_test_sdk_binary(None);
}

/// **A close that refuses the heal's spawn is the stop, not a spawn
/// failure.** It leaves no failure record and no Failed row for the
/// project the reader just shut.
#[tokio::test]
async fn a_close_refusing_a_heal_spawn_records_no_failure() {
    use crate::store::sessions::SeatState;

    let dir = tempdir().expect("tempdir");
    let project = tempdir().expect("project");
    let workspace = boot_orchestrator_workspace(dir.path(), project.path());
    let key = SessionSlot::orchestrator("Default", "forge");
    workspace.record_session_id(
        "Default",
        "forge",
        "orchestrator",
        "11111111-2222-3333-4444-555555555555",
    );
    workspace.record_seat_state(&key, SeatState::Closed);

    let outcome = crate::spawn::handle_heal_project_spawn(
        &workspace,
        "forge",
        SessionLaunchSettings::default(),
    );

    assert!(outcome.is_ok(), "the close ends the heal quietly: {outcome:?}");
    assert_eq!(workspace.stored_seat_state(&key), Some(SeatState::Closed), "the close stands");
    assert_eq!(workspace.spawn_failure(&key), None, "a close is not a spawn failure");
    forge_agent::set_test_sdk_binary(None);
}

/// `/new` mints the successor's id, and a swap leaves the seat parked:
/// the successor starts with no turn in flight even though the seat it
/// replaced may have been mid-turn.
#[test]
fn an_occupant_swap_leaves_the_seat_idle() {
    use crate::store::sessions::SeatState;

    let dir = tempdir().expect("tempdir");
    let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_path_buf());
    ws.install_db_for_test(crate::store::Db::open(&dir.path().join("db.redb")).expect("db"));
    let key = SessionSlot::orchestrator("TestOrg", "forge");
    ws.record_session_id("TestOrg", "forge", "orchestrator", "old-id");
    ws.record_seat_state(&key, SeatState::Working);

    let fresh = ws.fresh_session_id_for(&key);
    assert_ne!(fresh, "old-id", "the swap mints a new occupant");

    assert_eq!(ws.stored_seat_state(&key), Some(SeatState::Idle), "the successor starts parked");
}

/// A session's `SessionTask` exiting (agent event channel closed -
/// the subprocess died, e.g. after a cron turn) must RELEASE the
/// session from the pool + command_senders. Without this the entry
/// lingers as a dead-but-pooled zombie: the next cron fire's
/// `running_orchestrator` check still finds it "open" and dispatches a
/// `Command::Prompt` to the closed channel, which fails with
/// `SessionClosed` and is silently dropped - so durable crons quietly
/// stop firing for that project.
#[tokio::test]
async fn session_task_exit_releases_dead_pooled_session() {
    let (workspace, _update_rx) = Workspace::testing_stub();
    let key = SessionSlot::from_str_for_test("orchestrator-uuid");
    // Register the session as a connected orchestrator (pool + command_senders
    // + domain_handles).
    let command_rx = install_fake_session_task(&workspace, &key);
    assert!(workspace.pool.lock().contains_key(&key), "precondition: session pooled");

    // In production the SessionTask holds the SAME `Arc<AgentHandle>`
    // that sits in the pool, so the exit-cleanup identity guard
    // (`release_session_if_current`) recognises this task as the
    // current owner. Reuse the pooled handle here rather than a
    // fresh one; its testing-stub event channel is already closed,
    // so `run()` takes the "agent event channel closed" exit path
    // immediately - exactly the post-cron-turn subprocess exit.
    let domain = workspace.domain_session_for(&key).expect("domain registered");
    let pooled_handle = domain.lock().conn.clone().expect("pooled handle on domain");
    let update_tx = UpdateFanout::default();
    let _task_update_rx = update_tx.subscribe(SubscriberRole::Answering);
    let task = crate::session_task::SessionTask {
        key: key.clone(),
        handle: pooled_handle,
        command_rx,
        domain,
        update_tx,
        connected_once: true,
        workspace: Arc::downgrade(&workspace),
        compaction_count: 0,
        successor: None,
        teardown_done: None,
    };
    task.run().await;

    assert!(
        !workspace.pool.lock().contains_key(&key),
        "pool entry must be released when the SessionTask exits",
    );
    assert!(
        !workspace.command_senders.lock().contains_key(&key),
        "command sender must be released when the SessionTask exits",
    );
}

/// A binding is keyed by the segment the child's base URL was
/// stamped with, which is the id the slot's occupant runs under:
/// the read follows the live binding rather than the account the
/// spawn picked.
#[test]
fn the_bound_account_follows_the_live_binding_for_the_slot() {
    let (workspace, _update_rx) = Workspace::testing_stub();
    let key = SessionSlot::from_str_for_test("first-uuid");
    install_fake_session_task(&workspace, &key);
    let segment = key.display();
    workspace.pool.lock().get_mut(&key).expect("pooled").registration =
        Some(forge_gateway::binding::Registration {
            org: "Org".to_owned(),
            project: "forge".to_owned(),
            session: segment.clone(),
            account: AccountKey("A".to_owned()),
            provider: forge_primitives::account::Provider::Anthropic,
        });
    workspace.gateway.bindings.bind("Org", "forge", &segment, AccountKey("A".to_owned()));

    assert_eq!(
        workspace.bound_account_for(&key),
        Some(AccountKey("A".to_owned())),
        "the stamped segment is what the binding is keyed by",
    );

    // The gateway re-selecting on the next request is the whole
    // point: the registration's own account is the spawn-time pick
    // and stays "A" here.
    workspace.gateway.bindings.bind("Org", "forge", &segment, AccountKey("B".to_owned()));
    assert_eq!(
        workspace.bound_account_for(&key),
        Some(AccountKey("B".to_owned())),
        "the read follows the live binding, not the spawn-time pick",
    );
}

/// A pooled, gateway-bound `Personal/forge` thread whose bound account
/// `A` declares `claude-sonnet-5` and account `B` declares
/// `claude-opus-5`, both ready and pinned in that order. Returns the
/// workspace, the slot and the routed-command receiver.
fn bound_session_with_two_model_accounts()
-> (Arc<Workspace>, SessionSlot, mpsc::UnboundedReceiver<Command>) {
    let (workspace, _update_rx) = Workspace::testing_stub();
    let key = SessionSlot::thread("Personal", "forge", "model-switch");
    let commands = install_fake_session_task(&workspace, &key);
    let segment = key.display();
    workspace.pool.lock().get_mut(&key).expect("pooled").registration =
        Some(forge_gateway::binding::Registration {
            org: "Personal".to_owned(),
            project: "forge".to_owned(),
            session: segment.clone(),
            account: AccountKey("A".to_owned()),
            provider: forge_primitives::account::Provider::Anthropic,
        });
    let loaded = |name: &str, model: &str| forge_primitives::account::LoadedAccount {
        display_name: name.to_owned(),
        provider: forge_primitives::account::Provider::Anthropic,
        base_url: None,
        models: vec![model.to_owned()],
        model_aliases: std::collections::HashMap::new(),
        model_slugs: std::collections::HashMap::new(),
        env: HashMap::new(),
    };
    workspace
        .accounts
        .replace_accounts(&[loaded("A", "claude-sonnet-5"), loaded("B", "claude-opus-5")]);
    for account in ["A", "B"] {
        workspace
            .accounts
            .set_loading(&AccountKey(account.to_owned()), forge_gateway::LoadingState::Ready);
    }
    workspace.gateway.set_org_pins([(
        "Personal".to_owned(),
        forge_gateway::selection::OrgPin {
            accounts: vec!["A".to_owned(), "B".to_owned()],
            fallback_accounts: Vec::new(),
        },
    )]);
    assert!(
        workspace.gateway.bindings.bind("Personal", "forge", &segment, AccountKey("A".to_owned()),),
        "the fixture binds the pooled session to A",
    );
    (workspace, key, commands)
}

/// A `/model` switch naming a model only another org account declares
/// moves the seat's gateway binding to that account. Without the rebind
/// the forward gate refuses the CLI's set-model validation and every
/// later turn with a retrying 503.
#[test]
fn a_set_model_switch_rebinds_the_gateway_binding_to_a_declaring_account() {
    let (workspace, key, _commands) = bound_session_with_two_model_accounts();
    let segment = key.display();
    let (mut task, _agent_cmds) = model_switch_task_for(&workspace, &key, &segment);

    task.execute_command(Command::SetModel { key: key.clone(), model: "claude-opus-5".to_owned() });

    assert_eq!(
        workspace.bound_account_for(&key),
        Some(AccountKey("B".to_owned())),
        "the switch to a model only B declares moves the binding to B",
    );
}

#[test]
fn a_set_model_switch_keeps_a_binding_that_declares_the_model() {
    let (workspace, key, _commands) = bound_session_with_two_model_accounts();
    let segment = key.display();
    let (mut task, _agent_cmds) = model_switch_task_for(&workspace, &key, &segment);

    task.execute_command(Command::SetModel {
        key: key.clone(),
        model: "claude-sonnet-5".to_owned(),
    });

    assert_eq!(
        workspace.bound_account_for(&key),
        Some(AccountKey("A".to_owned())),
        "a model the bound account already declares leaves the binding on A",
    );
}

/// A real `SessionTask` over `key` carrying `session` as its stamped
/// session id, plus the agent-command receiver that keeps the stub
/// handle's dispatcher channel open so a `SetModel` dispatch lands.
fn model_switch_task_for(
    workspace: &Arc<Workspace>,
    key: &SessionSlot,
    session: &str,
) -> (crate::session_task::SessionTask, mpsc::UnboundedReceiver<forge_primitives::AgentCommand>) {
    use forge_agent::Agent;

    let (handle, agent_cmds) = Agent::testing_stub();
    let handle = Arc::new(handle);
    let (_cmd_tx, command_rx) = mpsc::unbounded_channel();
    let update_tx = workspace.update_sender();
    let domain = Arc::new(Mutex::new(DomainSession::new(key.clone(), Some(handle.clone()))));
    domain.lock().session_id = Some(forge_primitives::SessionId::new(session));
    let task = crate::session_task::SessionTask {
        key: key.clone(),
        handle,
        command_rx,
        domain,
        update_tx,
        connected_once: true,
        workspace: Arc::downgrade(workspace),
        compaction_count: 0,
        successor: None,
        teardown_done: None,
    };
    (task, agent_cmds)
}

/// A `/model` switch on a seat with no live sender never moves the
/// gateway binding: the rebind waits for a delivery that lands.
#[test]
fn a_set_model_switch_with_no_live_sender_keeps_the_binding() {
    let (workspace, key, _commands) = bound_session_with_two_model_accounts();
    workspace.command_senders.lock().remove(&key);

    let refused = workspace
        .dispatch(Command::SetModel { key: key.clone(), model: "claude-opus-5".to_owned() });

    assert!(refused.is_err(), "a seat with no live sender refuses the switch");
    assert_eq!(
        workspace.bound_account_for(&key),
        Some(AccountKey("A".to_owned())),
        "a switch that never reached a live task leaves the binding on A",
    );
}

/// A `/model` switch whose send never reaches the task never rebinds:
/// the task owns the move, not the route.
#[test]
fn a_set_model_switch_that_fails_to_send_never_rebinds() {
    let (workspace, key, commands) = bound_session_with_two_model_accounts();
    drop(commands);

    let refused = workspace
        .dispatch(Command::SetModel { key: key.clone(), model: "claude-opus-5".to_owned() });

    assert!(
        matches!(refused, Err(DispatchError::SessionClosed(_))),
        "a dead task's sender refuses the switch: {refused:?}",
    );
    assert_eq!(
        workspace.bound_account_for(&key),
        Some(AccountKey("A".to_owned())),
        "no rebind happens before the task runs, so the binding stays on A",
    );
}

/// A `SetModelFailed` for the model a rebind moved the seat to restores
/// the previous binding, so a forward naming the old model passes the
/// bound-model gate again.
#[test]
fn a_set_model_failed_after_a_rebind_restores_the_previous_binding() {
    use forge_agent::client::AgentEvent;

    let (workspace, key, _commands) = bound_session_with_two_model_accounts();
    let segment = key.display();
    let (mut task, _agent_cmds) = model_switch_task_for(&workspace, &key, &segment);
    task.execute_command(Command::SetModel { key: key.clone(), model: "claude-opus-5".to_owned() });
    assert_eq!(
        workspace.bound_account_for(&key),
        Some(AccountKey("B".to_owned())),
        "precondition: the switch rebound the seat to B",
    );

    let _ = task.translate_event(AgentEvent::SetModelFailed {
        session_id: segment,
        model: "claude-opus-5".to_owned(),
        message: "not available".to_owned(),
    });

    let restored = workspace.bound_account_for(&key);
    assert_eq!(
        restored,
        Some(AccountKey("A".to_owned())),
        "the failed switch puts the binding back on the account it moved off",
    );
    let bound = restored.expect("the seat is bound");
    assert!(
        workspace.accounts.declares(&bound, "claude-sonnet-5"),
        "the restored account declares the old model, so a forward naming it passes the bound-model gate",
    );
}

/// A `/model` switch on an open unbound segment (one a rotation dropped)
/// binds a declaring account, and a failed switch unbinds it again.
#[test]
fn a_set_model_switch_on_an_unbound_segment_binds_a_declarer_and_a_failure_unbinds_it() {
    use forge_agent::client::AgentEvent;

    let (workspace, key, _commands) = bound_session_with_two_model_accounts();
    let segment = key.display();
    workspace.gateway.bindings.unbind("Personal", "forge", &segment);
    let (mut task, _agent_cmds) = model_switch_task_for(&workspace, &key, &segment);

    task.execute_command(Command::SetModel { key: key.clone(), model: "claude-opus-5".to_owned() });
    assert_eq!(
        workspace.bound_account_for(&key),
        Some(AccountKey("B".to_owned())),
        "the switch bound the unbound seat to the account declaring the model",
    );

    let _ = task.translate_event(AgentEvent::SetModelFailed {
        session_id: segment,
        model: "claude-opus-5".to_owned(),
        message: "not available".to_owned(),
    });
    assert_eq!(
        workspace.bound_account_for(&key),
        None,
        "the failed switch leaves the seat unbound again",
    );
    assert!(
        workspace.gateway.bindings.bind(
            "Personal",
            "forge",
            &key.display(),
            AccountKey("A".to_owned()),
        ),
        "the rolled-back segment stays open for the next selection",
    );
}

/// Releasing a seat clears its pending `/model` rollback, so a fresh
/// occupant bound to the same segment afterwards is not rolled back to
/// the released seat's previous account by a late `SetModelFailed`.
#[test]
fn a_released_seat_clears_its_pending_model_rollback() {
    use forge_agent::client::AgentEvent;

    for (if_current, door) in [(false, "release_session"), (true, "release_session_if_current")] {
        let (workspace, key, _commands) = bound_session_with_two_model_accounts();
        let segment = key.display();
        let (mut task, _agent_cmds) = model_switch_task_for(&workspace, &key, &segment);
        task.execute_command(Command::SetModel {
            key: key.clone(),
            model: "claude-opus-5".to_owned(),
        });
        assert_eq!(
            workspace.bound_account_for(&key),
            Some(AccountKey("B".to_owned())),
            "{door}: precondition: the switch rebound the seat to B",
        );
        if if_current {
            let handle = workspace.pool.lock().get(&key).expect("pooled").handle.clone();
            assert!(
                workspace.release_session_if_current(&key, &handle),
                "{door}: the current owner releases",
            );
        } else {
            workspace.release_session(&key);
        }

        // A fresh occupant binds the same segment to B.
        workspace.gateway.bindings.register(
            &forge_gateway::binding::Registration {
                org: "Personal".to_owned(),
                project: "forge".to_owned(),
                session: segment.clone(),
                account: AccountKey("B".to_owned()),
                provider: forge_primitives::account::Provider::Anthropic,
            },
            "http://127.0.0.1:1",
            &HashMap::new(),
        );
        assert_eq!(
            workspace.gateway.bindings.binding_for("Personal", "forge", &segment),
            Some(AccountKey("B".to_owned())),
            "{door}: precondition: the fresh occupant is bound to B",
        );

        let _ = task.translate_event(AgentEvent::SetModelFailed {
            session_id: segment.clone(),
            model: "claude-opus-5".to_owned(),
            message: "not available".to_owned(),
        });
        assert_eq!(
            workspace.gateway.bindings.binding_for("Personal", "forge", &segment),
            Some(AccountKey("B".to_owned())),
            "{door}: a late failure does not roll the fresh occupant back to A",
        );
    }
}

/// A failed launch's binding revert also clears the pending `/model`
/// rollback, so a fresh occupant that binds the segment afterwards keeps
/// its own account when a late `SetModelFailed` arrives.
#[tokio::test]
async fn a_failed_launch_clears_the_pending_model_rollback() {
    use forge_agent::client::AgentEvent;

    let dir = tempdir().expect("tempdir");
    let project = tempdir().expect("project");
    let workspace = resume_workspace(dir.path(), project.path());
    let key = SessionSlot::orchestrator("Default", "forge");
    let segment = "dead-id".to_owned();
    let loaded = |name: &str, model: &str| forge_primitives::account::LoadedAccount {
        display_name: name.to_owned(),
        provider: forge_primitives::account::Provider::Anthropic,
        base_url: None,
        models: vec![model.to_owned()],
        model_aliases: std::collections::HashMap::new(),
        model_slugs: std::collections::HashMap::new(),
        env: HashMap::new(),
    };
    workspace
        .accounts
        .replace_accounts(&[loaded("A", "claude-sonnet-5"), loaded("B", "claude-opus-5")]);
    for account in ["A", "B"] {
        workspace
            .accounts
            .set_loading(&AccountKey(account.to_owned()), forge_gateway::LoadingState::Ready);
    }
    workspace.gateway.set_org_pins([(
        "Default".to_owned(),
        forge_gateway::selection::OrgPin {
            accounts: vec!["A".to_owned(), "B".to_owned()],
            fallback_accounts: Vec::new(),
        },
    )]);
    workspace.record_session_id("Default", "forge", "orchestrator", &segment);
    assert!(
        workspace.gateway.bindings.bind("Default", "forge", &segment, AccountKey("A".to_owned()),),
        "the fixture binds the spawn segment to A",
    );
    assert_eq!(
        workspace.gateway.rebind_session_for_model("Default", "forge", &segment, "claude-opus-5"),
        forge_gateway::forward::ModelRebind::Rebound {
            from: AccountKey("A".to_owned()),
            to: AccountKey("B".to_owned()),
        },
        "precondition: a pending rollback from B to A is recorded",
    );
    let (handle, agent_rx) = Workspace::testing_stub_handle();
    drop(agent_rx);
    workspace.install_test_spawn_handle(handle);

    let outcome = workspace.get_agent_handle_at_key(
        SessionTarget::Session(key.clone()),
        SessionLaunchSettings::default(),
        None,
        &crate::protocol::SpawnRole::Orchestrator,
        false,
        SpawnFreshness::Resume,
    );
    let Err(error) = outcome else {
        panic!("a launch whose dispatcher is gone fails the spawn");
    };
    assert!(
        error.to_string().contains("dispatcher shut down"),
        "the launch error names the dead dispatcher: {error}",
    );
    assert_eq!(
        workspace.gateway.bindings.binding_for("Default", "forge", &segment),
        None,
        "the failed launch reverts the published binding",
    );
    assert!(
        !workspace.gateway.bindings.is_closed("Default", "forge", &segment),
        "an open triple stays open",
    );

    // A fresh occupant binds the same segment to B after the failed
    // launch.
    assert!(
        workspace.gateway.bindings.bind("Default", "forge", &segment, AccountKey("B".to_owned()),),
        "the open segment accepts the fresh occupant",
    );
    let (mut task, _agent_cmds) = model_switch_task_for(&workspace, &key, &segment);
    let _ = task.translate_event(AgentEvent::SetModelFailed {
        session_id: segment.clone(),
        model: "claude-opus-5".to_owned(),
        message: "not available".to_owned(),
    });
    assert_eq!(
        workspace.gateway.bindings.binding_for("Default", "forge", &segment),
        Some(AccountKey("B".to_owned())),
        "the failed launch cleared the pending rollback, so a late failure leaves B bound",
    );
}

/// Stub carrying one project, `companies`, whose orchestrator session is
/// already up: catalogued, pooled, and - because
/// `install_fake_session_task` stamps it - carrying the
/// `session_id` the retire gate reads. The returned `TempDir`
/// guards the config dir for the caller's lifetime.
fn stub_with_connected_orchestrator()
-> (Arc<Workspace>, mpsc::UnboundedReceiver<SeatUpdate>, SessionSlot, tempfile::TempDir) {
    let dir = tempdir().expect("tempdir");
    let root = dir.path().join("companies");
    fs::create_dir_all(&root).expect("project root");
    let root_path = root.display().to_string();
    write_forge_toml(
        dir.path(),
        "Personal",
        &["Stargate"],
        "",
        &[("companies", &root_path, None)],
        &[("Stargate", "t", &["claude-sonnet-5"], "anthropic", None)],
    );
    let config = crate::config::load_from_dir(dir.path()).expect("load config");
    let (ws, update_rx) = Workspace::testing_stub_with_config(dir.path().to_owned(), config)
        .expect("the stub config's [[slack]] entries are well-formed");

    let orchestrator = SessionSlot::orchestrator("Personal", "companies");
    ws.install_db_for_test(crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"));
    // The store is what a project-rooted spawn resumes from, so the
    // fixture records the orchestrator's id there the way a boot would.
    ws.record_session_id(
        "Personal",
        "companies",
        forge_primitives::ORCHESTRATOR_LABEL,
        &orchestrator.display(),
    );
    ws.record_connected_session(&root.to_string_lossy(), &orchestrator.display(), None);
    let _cmd_rx = install_fake_session_task(&ws, &orchestrator);
    assert_eq!(
        ws.resolve_slot(&SessionTarget::Named("companies".to_owned())).expect("resolves"),
        orchestrator,
        "precondition: the project resolves to the orchestrator this fixture pooled",
    );
    (ws, update_rx, orchestrator, dir)
}

/// Every `Spawning` key an update stream carried, in order.
fn spawning_keys(update_rx: &mut mpsc::UnboundedReceiver<SeatUpdate>) -> Vec<SessionSlot> {
    let mut keys: Vec<SessionSlot> = Vec::new();
    while let Ok(frame) = update_rx.try_recv() {
        if let SessionUpdate::Spawning { key, .. } = std::sync::Arc::unwrap_or_clone(frame.update) {
            keys.push(key);
        }
    }
    keys
}

/// Any second wake of a live project reaches the fast path: a cron,
/// a peer prompt, a gotify message, a slack delivery or the boot
/// wave landing after one of them. It announces the same
/// key the live session already holds, so a view has one bucket
/// rather than a second one to retire.
#[test]
fn respawn_of_connected_project_announces_the_live_key() {
    let (ws, mut update_rx, orchestrator, _dir) = stub_with_connected_orchestrator();

    let _ = crate::spawn::handle_spawn_project(&ws, "companies", SessionLaunchSettings::default());

    let announced = spawning_keys(&mut update_rx);
    assert_eq!(
        announced,
        vec![orchestrator],
        "a re-spawn announces the key the live session already holds, not a second one",
    );
}

/// A background rate-limit clears `DomainSession.session_id` while
/// the pool entry lives. The emit must not read that mirror: the key
/// it announces is the session's own, whatever the mirror says.
#[test]
fn a_rate_limited_session_still_announces_its_own_key() {
    let (ws, mut update_rx, orchestrator, _dir) = stub_with_connected_orchestrator();
    // What `apply_session_update_connection_failed` does to a
    // rate-limited background session: clear the mirror, leave the
    // pool entry alone.
    ws.set_session_id_in_domain(&orchestrator, None);

    let _ = crate::spawn::handle_spawn_project(&ws, "companies", SessionLaunchSettings::default());

    assert_eq!(
        spawning_keys(&mut update_rx),
        vec![orchestrator],
        "a cleared session_id must not change the key announced",
    );
}

/// `classify_oauth_usage_error` must distinguish HTTP 429 from
/// auth-related failures, keeping the `rate-limited` class (the
/// common case under multiple forge instances) rather than
/// collapsing every failure to a single generic bucket.
#[test]
fn classify_oauth_usage_error_buckets_known_variants() {
    use forge_gateway::ProbeError;
    use forge_gateway::UsageFetchStatus;
    use forge_primitives::usage::oauth::OauthUsageError;

    let fetch = |err| ProbeError::Fetch(err);
    assert_eq!(
        classify_oauth_usage_error(&fetch(OauthUsageError::HttpStatus(429, String::new()))),
        UsageFetchStatus::RateLimited,
    );
    assert_eq!(
        classify_oauth_usage_error(&fetch(OauthUsageError::RateLimited {
            retry_after: Some(std::time::Duration::from_secs(60)),
            snapshot: None,
        })),
        UsageFetchStatus::RateLimited,
        "new dedicated 429 variant also maps to RateLimited",
    );
    assert_eq!(
        classify_oauth_usage_error(&fetch(OauthUsageError::RateLimited {
            retry_after: None,
            snapshot: None,
        })),
        UsageFetchStatus::RateLimited,
    );
    assert_eq!(
        classify_oauth_usage_error(&fetch(OauthUsageError::Unauthorized(401))),
        UsageFetchStatus::Unauthorized,
    );
    assert_eq!(
        classify_oauth_usage_error(&fetch(OauthUsageError::Expired)),
        UsageFetchStatus::Expired,
    );
    assert_eq!(
        classify_oauth_usage_error(&fetch(OauthUsageError::NoCredentials)),
        UsageFetchStatus::Expired,
    );
    assert_eq!(
        classify_oauth_usage_error(&fetch(OauthUsageError::Network("dns".to_owned()))),
        UsageFetchStatus::NetworkFailed,
    );
    // Non-429 HTTP errors and decode failures fall through to the
    // generic `Other` bucket, so an unmapped failure keeps its own
    // class instead of being read as a named cause.
    assert_eq!(
        classify_oauth_usage_error(&fetch(OauthUsageError::HttpStatus(500, String::new()))),
        UsageFetchStatus::Other,
    );
    assert_eq!(
        classify_oauth_usage_error(&fetch(OauthUsageError::Decode("bad json".to_owned()))),
        UsageFetchStatus::Other,
    );
    // A host that could not produce the User-Agent is a local problem,
    // not a reachability verdict, so it must not land in
    // NetworkFailed.
    assert_eq!(
        classify_oauth_usage_error(&fetch(OauthUsageError::UaProbe(
            "the host could not produce it".to_owned()
        ))),
        UsageFetchStatus::Other,
    );
    // A scope refusal is anomalous (OAuth tokens carry user:profile)
    // and must not render as an auth failure.
    assert_eq!(
        classify_oauth_usage_error(&fetch(OauthUsageError::ScopeInsufficient)),
        UsageFetchStatus::Other,
    );
    // The backend's own credential miss rides the same Expired
    // bucket as the wire class, and the unmappable 200 - which the
    // callers handle before classifying - keeps the match total.
    assert_eq!(classify_oauth_usage_error(&ProbeError::NoCredentials), UsageFetchStatus::Expired,);
    assert_eq!(
        classify_oauth_usage_error(&ProbeError::Unmappable("no window".to_owned())),
        UsageFetchStatus::Other,
    );
}

/// An Anthropic account (setup token on its account block) derives
/// the token auth class, whose bailed-row repair copy names the
/// token and never a re-authentication of the shared config dir.
#[tokio::test]
async fn a_token_mode_account_derives_the_token_auth_class() {
    let dir = tempdir().expect("tempdir");
    write_forge_toml(
        dir.path(),
        "Default",
        &["TokenAcct"],
        "",
        &[("forge", "~/Projects/forge", None)],
        &[("TokenAcct", "setup-token", &["claude-sonnet-5"], "anthropic", None)],
    );
    let workspace = Workspace::new_for_test(dir.path().to_owned()).expect("new");

    let rows = workspace.account_loading_snapshot();
    assert_eq!(rows.len(), 1, "the fixture has one account; got {rows:?}");
    assert_eq!(
        rows[0].auth,
        crate::views::AccountAuth::Token,
        "a setup-token account is the token auth class; got {:?}",
        rows[0].auth,
    );
}

// ─────────────────────────────────────────────────────────────────
// I3 - peer host-tool lifecycle tests
// ─────────────────────────────────────────────────────────────────

/// Resolve a project's expanded path from the workspace's view.
/// Catalog keys derive from `project_key_for_directory(expanded_path)`,
/// not the literal `~/`-prefixed forge.toml string, so callers that
/// want `record_connected_session` to populate the right project's
/// session list need this lookup.
fn project_expanded_path(workspace: &Workspace, name: &str) -> String {
    workspace.list_projects().into_iter().find(|p| p.name == name).map_or_else(
        || panic!("project '{name}' missing from workspace"),
        |p| p.path.to_string_lossy().into_owned(),
    )
}

/// **A prompt the route refuses still draws its words**, for the sources
/// whose caller settles the refusal here. The typed update a delivery
/// sends no longer forges a row, and the session task's own fallback only
/// covers failures after the command reached it; a route failure is the
/// case before that.
#[tokio::test]
async fn a_prompt_the_route_refuses_still_draws_its_words() {
    let (ws, mut rx) = Workspace::testing_stub();
    let gone = SessionSlot::for_label("TestOrg", "gone", Some("w1"));
    let caller = SessionSlot::orchestrator("TestOrg", "gone");

    let gotify = ws.dispatch_workspace_prompt_under(
        &gone,
        "a gotify push".to_owned(),
        PromptSource::Gotify,
        "gone-gotify",
    );
    assert!(gotify.is_err(), "no session task takes it: {gotify:?}");
    let peer = ws.dispatch_peer_prompt_under(
        &caller,
        &gone,
        "a peer message".to_owned(),
        "gone-peer".to_owned(),
    );
    assert!(peer.is_err(), "no session task takes it: {peer:?}");
    // A cron fire and a Slack batch are retried by their callers under a
    // fresh id: the retry is the one draw, so this path stays silent.
    for (uuid, source) in [("gone-cron", PromptSource::Cron), ("gone-slack", PromptSource::Slack)] {
        let retried = ws.dispatch_workspace_prompt_under(&gone, "retried".to_owned(), source, uuid);
        assert!(retried.is_err(), "no session task takes it: {retried:?}");
    }

    let drawn: Vec<SessionUpdate> = std::iter::from_fn(|| rx.try_recv().ok())
        .map(|frame| std::sync::Arc::unwrap_or_clone(frame.update))
        .collect();
    for (uuid, source, expected) in [
        ("gone-gotify", PromptSource::Gotify, "a gotify push"),
        ("gone-peer", PromptSource::Peer, "a peer message"),
    ] {
        assert!(
            drawn.iter().any(|update| matches!(
                update,
                SessionUpdate::ChatAppended {
                    msg: Message::User { uuid: Some(id), message, .. },
                    source: Some(from),
                    ..
                } if id == uuid
                    && *from == source
                    && message.content.iter().any(|block| matches!(
                        block,
                        forge_primitives::ContentBlock::Text { text, .. } if text == expected
                    ))
            )),
            "{source:?} draws its words when the route refuses it: {drawn:?}",
        );
    }
    for uuid in ["gone-cron", "gone-slack"] {
        assert!(
            !drawn.iter().any(|update| matches!(
                update,
                SessionUpdate::ChatAppended {
                    msg: Message::User { uuid: Some(id), .. },
                    ..
                } if id == uuid
            )),
            "a retried source draws on the retry, not on the failed attempt: {drawn:?}",
        );
    }
}

/// A message parked for a seat that never came up is acknowledged to
/// its sender: the notice lands on the sender's slot and names the
/// seat that did not take it.
///
/// This is the delivery-ack path, and the parked entry's sender is the
/// only thing that knows where the notice goes - the ask registry that
/// used to carry it is gone.
#[tokio::test]
async fn notice_undelivered_message_names_the_target_and_reaches_the_sender() {
    use crate::peers::PeerFailureReason;

    let (ws, mut rx) = Workspace::testing_stub();
    ws.enable_test_dispatch_intercept();

    let sender = SessionSlot::from_str_for_test("sender-proj");
    let target = SessionSlot::orchestrator("Default", "gateway-backend");
    ws.notice_undelivered_message(&sender, &target, PeerFailureReason::TargetConnectionFailed);

    let mut echo = None;
    while let Ok(frame) = rx.try_recv() {
        if let SessionUpdate::PeerEnvelopeAppended { key, wrapped, .. } =
            std::sync::Arc::unwrap_or_clone(frame.update)
        {
            echo = Some((key, wrapped));
        }
    }
    let (key, notice) = echo.expect("the notice is painted for the sender");
    assert_eq!(key, sender, "the notice lands on the sender, not the target");
    assert_eq!(notice.sender_name, "gateway-backend", "and names the seat that did not take it");
    assert_eq!(notice.sender_org, "Default", "with that seat's org");
    assert!(
        notice.body.contains("connection lost"),
        "the reason reaches the reader: {}",
        notice.body
    );

    let dispatched = ws.drain_test_dispatch_buffer();
    assert_eq!(dispatched.len(), 1, "the notice is also dispatched as a turn");
    match &dispatched[0] {
        Command::PromptUnder { key, text, source, .. } => {
            assert_eq!(*key, sender, "the dispatched turn goes to the sender");
            assert!(text.contains("failed to deliver"), "carrying the failure prose: {text}");
            // **`Forge` is what keeps the notice to one row.** Its own
            // typed update forges the row at dispatch (`delivery_turn`),
            // and the session task draws no `started` row for a `Forge`
            // prompt, so flipping this back to `Peer` is the duplicate row
            // this cut exists to remove.
            assert_eq!(
                *source,
                PromptSource::Forge,
                "the machinery's own notice, so the session task leaves its row to the forge",
            );
        }
        other => panic!("expected a PromptUnder command, got {other:?}"),
    }
}

/// **Two seat captures never overlap.** The generation ranks whole
/// captures, so a capture held between its mint and its reads must hold
/// the next one off: a capture that ran there would carry the higher
/// number over the older seat set, and the fleet would drop the capture
/// that actually read the newer one.
#[test]
fn a_live_seats_capture_cannot_overlap_another() {
    let (workspace, _rx) = Workspace::testing_stub();
    let project = ProjectKey::new("forge");
    let dir = tempdir().expect("a temp dir");
    let db = crate::store::Db::open(&dir.path().join("db.redb")).expect("the store");
    workspace.attach_store_for_test(db);
    workspace.seed_test_project("forge", "/tmp/forge-capture-overlap");
    workspace.insert_live_thread(
        &project,
        crate::threads::ThreadEntry {
            label: "w".to_owned(),
            charter: "c".to_owned(),
            slot: SessionSlot::thread("Default", "forge", "w"),
            session_id: None,
            spawn_nonce: crate::threads::test_spawn_nonce(),
            status: forge_primitives::ThreadLiveness::Running,
            spawned_at: std::time::SystemTime::UNIX_EPOCH,
            spawned_by: SessionSlot::orchestrator("Default", "forge"),
            needs_tag: false,
            is_git_repo_at_spawn: false,
            cwd: None,
            diagnostic: None,
            kick: None,
        },
    );
    let (reached, resume) = workspace.pause_next_live_seats_capture();

    let held = {
        let workspace = Arc::clone(&workspace);
        std::thread::spawn(move || workspace.live_seats())
    };
    reached
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("the first capture is held between its mint and its reads");

    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let second = {
        let workspace = Arc::clone(&workspace);
        std::thread::spawn(move || {
            let snapshot = workspace.live_seats();
            let _ = done_tx.send(());
            snapshot
        })
    };
    // A capture that could run between the first one's mint and its reads
    // finishes here; one that cannot reports nothing.
    let overtook = done_rx.recv_timeout(std::time::Duration::from_millis(500)).is_ok();

    // The seat goes while the first capture is open.
    let drained = workspace.drain_live_threads(&project);
    assert_eq!(drained.len(), 1, "the thread was live before the drain");
    let _ = resume.send(());

    let held = held.join().expect("the held capture returns").expect("the store is readable");
    let second = second.join().expect("the second capture returns").expect("the store is readable");

    assert!(
        !overtook,
        "a second capture must not run while the first is between its mint and its reads",
    );
    assert!(held.generation < second.generation, "the held capture keeps the earlier number");
    assert!(
        !held.seats.iter().any(|seat| seat.label() == "w"),
        "the held capture read after the drain",
    );
    assert!(
        second.seats.iter().all(|seat| held.seats.contains(seat)),
        "the newer number must not carry an older seat set: second={:?} held={:?}",
        second.seats,
        held.seats,
    );
}
