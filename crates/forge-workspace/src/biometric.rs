//! The biometric proxy's server half: each device's enrolment, each purpose's
//! opaque blob, and revocation.
//!
//! **What the core stores it cannot read.** A blob is wrapped by a client's
//! platform authenticator; this module keeps the bytes a client sent and hands
//! the same bytes back on a release, and nothing here decodes one. The core
//! still holds the vault's unlocked keys in memory while the vault is open,
//! exactly as it did before this feature - the blob store does not make it
//! hands-off, and the design says so plainly.
//!
//! **A purpose is a registration, not a code path.** A blob is keyed by the
//! purpose string it arrived with and is otherwise opaque, so a second
//! consumer is a new string plus its own blob shape in a client, and nothing
//! in this module changes. `a_second_consumer_needs_only_a_purpose` is the
//! guard on that.

use std::sync::Arc;
use std::time::SystemTime;

use uuid::Uuid;
use zeroize::Zeroizing;

use forge_primitives::biometric::{BiometricBlob, BiometricEnrolment};

use crate::protocol::SessionUpdate;
use crate::vault_host::VAULT_PURPOSE;
use crate::workspace::Workspace;

pub(crate) use crate::store::biometric::Enrolment;
pub(crate) use crate::store::biometric::StoredPurpose;

/// The largest wrapped blob a client may enrol. The material is a refresh
/// token and a user key, a few hundred bytes; the cap exists because the write
/// is a client command and nothing else bounds it.
const MAX_BLOB_BYTES: usize = 64 * 1024;
/// The most base64 a wrapped blob may be before its decode is refused: the
/// byte cap in base64, rounded up for the final group's padding.
const MAX_ENCODED_BYTES: usize = MAX_BLOB_BYTES / 3 * 4 + 4;

/// The answer a timed-out unlock gets; the caller's warning names which
/// bound fired.
fn unlock_timeout_answer() -> forge_primitives::vault::VaultUnlockOutcome {
    forge_primitives::vault::VaultUnlockOutcome::Refused {
        reason: "the vault did not answer the unlock in time".to_owned(),
    }
}

/// The bytes a wrapped blob names, refused before the decode can allocate
/// past the cap.
fn validated_blob(blob: &str) -> Result<Vec<u8>, String> {
    if blob.len() > MAX_ENCODED_BYTES {
        return Err(format!("the wrapped blob is longer than the {MAX_BLOB_BYTES} byte cap"));
    }
    let decoded = BiometricBlob { blob: blob.to_owned() }.decode()?;
    if decoded.is_empty() {
        return Err("the wrapped blob is empty".to_owned());
    }
    if decoded.len() > MAX_BLOB_BYTES {
        return Err(format!(
            "the wrapped blob is {} bytes, past the {MAX_BLOB_BYTES} byte cap",
            decoded.len(),
        ));
    }
    Ok(decoded)
}

impl Workspace {
    /// Every device's enrolment, read from the machine-local store.
    ///
    /// A store that cannot be read is an error rather than an empty list:
    /// "no device is enrolled" and "the enrolments could not be read" send a
    /// reader looking in different places.
    pub fn biometric_enrolments(&self) -> Result<Vec<BiometricEnrolment>, String> {
        let db = self.db.lock();
        let Some(db) = db.as_ref() else {
            return Err("the machine-local store is not open".to_owned());
        };
        crate::store::biometric::list(db)
            .map(|rows| rows.iter().map(Enrolment::listed).collect())
            .map_err(|error| error.to_string())
    }

    /// **Whether this device holds a purpose row**, which is what a rotation
    /// claim is checked against. A store that cannot be read answers `false`:
    /// an unverifiable claim must not earn a token.
    pub(crate) fn biometric_holds_purpose(&self, id: Uuid, purpose: &str) -> bool {
        let db = self.db.lock();
        let Some(db) = db.as_ref() else {
            return false;
        };
        crate::store::biometric::list(db).is_ok_and(|rows| {
            rows.iter().any(|held| {
                held.id == id && held.purposes.iter().any(|held| held.purpose == purpose)
            })
        })
    }

    /// Register one purpose's wrapped blob under `id`, creating the device's
    /// enrolment when the id is new and replacing that purpose's bytes when it
    /// is not. **The person's press on the vault page is this command's only
    /// caller**; a rotation rewrite goes through [`Self::rewrite_biometric`],
    /// which cannot create.
    pub(crate) fn enrol_biometric(
        &self,
        id: Uuid,
        device: &str,
        purpose: &str,
        blob: &str,
    ) -> Result<(), String> {
        let device = device.trim();
        let purpose = purpose.trim();
        if device.is_empty() {
            return Err("an enrolment needs the device's own name".to_owned());
        }
        if purpose.is_empty() {
            return Err("an enrolment names no purpose".to_owned());
        }
        let blob = validated_blob(blob)?;
        let now = SystemTime::now();
        {
            let db = self.db.lock();
            let Some(db) = db.as_ref() else {
                return Err("the machine-local store is not open".to_owned());
            };
            let mut enrolment = crate::store::biometric::get(db, id)
                .map_err(|error| error.to_string())?
                .unwrap_or(Enrolment {
                    id,
                    device: device.to_owned(),
                    created_at: now,
                    purposes: Vec::new(),
                });
            device.clone_into(&mut enrolment.device);
            match enrolment.purposes.iter_mut().find(|held| held.purpose == purpose) {
                // A re-enrol is a rotation rewrite: the bytes move and the
                // purpose keeps the stamp it was first enrolled at.
                Some(held) => held.blob = blob,
                None => enrolment.purposes.push(StoredPurpose {
                    purpose: purpose.to_owned(),
                    blob,
                    created_at: now,
                    last_used_at: None,
                }),
            }
            crate::store::biometric::put(db, &enrolment).map_err(|error| error.to_string())?;
        }
        self.announce_biometric_enrolments();
        Ok(())
    }

    /// Replace an existing purpose's blob, refusing to create.
    ///
    /// **The person's press is what creates a row**; this is the rotation
    /// rewrite, which may only update one. A device the person revoked has no
    /// row, so its rewrite answers `false` and the client locks rather than
    /// re-registering itself.
    pub(crate) fn rewrite_biometric(
        &self,
        id: Uuid,
        purpose: &str,
        blob: &str,
    ) -> Result<bool, String> {
        let purpose = purpose.trim();
        if purpose.is_empty() {
            return Err("a rewrite names no purpose".to_owned());
        }
        let blob = validated_blob(blob)?;
        {
            let db = self.db.lock();
            let Some(db) = db.as_ref() else {
                return Err("the machine-local store is not open".to_owned());
            };
            let Some(mut enrolment) =
                crate::store::biometric::get(db, id).map_err(|error| error.to_string())?
            else {
                return Ok(false);
            };
            let Some(held) = enrolment.purposes.iter_mut().find(|held| held.purpose == purpose)
            else {
                return Ok(false);
            };
            held.blob = blob;
            crate::store::biometric::put(db, &enrolment).map_err(|error| error.to_string())?;
        }
        self.announce_biometric_enrolments();
        Ok(true)
    }

    /// The blob enrolled for `purpose` under `id`, stamped as used.
    ///
    /// `None` is "this device has nothing enrolled for that purpose", which
    /// is the answer a client falls back to the password on. A store failure
    /// is an error, because a client that cannot tell the two apart would
    /// silently skip the password path.
    pub(crate) fn release_biometric(
        &self,
        id: Uuid,
        purpose: &str,
    ) -> Result<Option<BiometricBlob>, String> {
        let now = SystemTime::now();
        let answer = {
            let db = self.db.lock();
            let Some(db) = db.as_ref() else {
                return Err("the machine-local store is not open".to_owned());
            };
            let Some(mut enrolment) =
                crate::store::biometric::get(db, id).map_err(|error| error.to_string())?
            else {
                return Ok(None);
            };
            let Some(index) = enrolment.purposes.iter().position(|held| held.purpose == purpose)
            else {
                return Ok(None);
            };
            enrolment.purposes[index].last_used_at = Some(now);
            let answer = BiometricBlob::encode(&enrolment.purposes[index].blob);
            crate::store::biometric::put(db, &enrolment).map_err(|error| error.to_string())?;
            answer
        };
        self.announce_biometric_enrolments();
        Ok(Some(answer))
    }

    /// Drop one purpose's blob, or `None` for the device's whole enrolment.
    /// Revoking the last purpose drops the enrolment with it: a device holding
    /// nothing is a row with no meaning. Answers whether a vault purpose was
    /// actually removed: a missing row, a non-vault purpose or a no-op answers
    /// `false`, so a linked revoke clears no grant it did not earn.
    pub(crate) fn revoke_biometric(&self, id: Uuid, purpose: Option<&str>) -> Result<bool, String> {
        let removed_vault = {
            let db = self.db.lock();
            let Some(db) = db.as_ref() else {
                return Err("the machine-local store is not open".to_owned());
            };
            if let Some(purpose) = purpose {
                let Some(mut enrolment) =
                    crate::store::biometric::get(db, id).map_err(|error| error.to_string())?
                else {
                    return Ok(false);
                };
                let had_vault = purpose == VAULT_PURPOSE
                    && enrolment.purposes.iter().any(|held| held.purpose == VAULT_PURPOSE);
                enrolment.purposes.retain(|held| held.purpose != purpose);
                if enrolment.purposes.is_empty() {
                    crate::store::biometric::remove(db, id).map_err(|error| error.to_string())?;
                } else {
                    crate::store::biometric::put(db, &enrolment)
                        .map_err(|error| error.to_string())?;
                }
                had_vault
            } else {
                let Some(enrolment) =
                    crate::store::biometric::get(db, id).map_err(|error| error.to_string())?
                else {
                    return Ok(false);
                };
                let had_vault = enrolment.purposes.iter().any(|held| held.purpose == VAULT_PURPOSE);
                crate::store::biometric::remove(db, id).map_err(|error| error.to_string())?;
                had_vault
            }
        };
        self.announce_biometric_enrolments();
        Ok(removed_vault)
    }

    /// Lock the shared vault now rather than waiting for the idle clock. The
    /// process holds one vault session, so any seat's lock is every seat's;
    /// parked cards are re-stamped so a dock that already drew one asks for
    /// the password again. **The vault page's lock press and the enrolment
    /// rotation's watcher** (`vault-enrolment.ts`, when a sealed blob could
    /// not be brought current) are its dispatchers.
    ///
    /// `false` when no vault is configured.
    pub(crate) fn lock_vault(&self) -> bool {
        let session = self.vault.read().clone();
        if let Some(session) = &session {
            session.lock();
        }
        // **The lock lands before the clear**: a grant insert racing the
        // clear sees the bumped session generation and refuses, and the
        // clear then bumps the workspace epoch so nothing outlives the lock.
        self.clear_all_vault_grants("lock");
        let Some(_session) = session else {
            tracing::debug!(
                event_name = "vault_lock_without_session",
                "a lock arrived with no [vault] configured",
            );
            return false;
        };
        self.rebase_vault_asks();
        tracing::info!(event_name = "vault_locked", "the vault locked");
        true
    }

    /// A direct unlock from the client: spawn the shared session's own unlock
    /// and answer the command's reply with the tagged outcome. **The reply is
    /// the success signal**, not the `VaultLockChanged` frame: a frame also
    /// arrives for an unlock another view performed.
    ///
    /// The secrets are wrapped before any branch can return, so the no-vault
    /// refusal and the empty-password refusal wipe them like the unlock path
    /// does, and the task is bounded by the vault client's own request bounds
    /// so a hung endpoint cannot park the dialog past its own bound.
    pub(crate) fn start_vault_unlock(
        self: &Arc<Self>,
        password: Option<String>,
        two_factor: Option<String>,
        released: Option<forge_primitives::vault::VaultReleased>,
        respond: Option<tokio::sync::oneshot::Sender<forge_primitives::vault::VaultUnlockOutcome>>,
        initiator: Option<u64>,
    ) {
        let password = password.map(Zeroizing::new);
        let two_factor = two_factor.map(Zeroizing::new);
        // The door this call asked, read before the secrets move into the
        // task: either verified door grants vault enrolment on the connection
        // that asked, and an empty or absent one grants nothing.
        let door = match (&released, password.as_deref()) {
            (Some(_), _) => Some("released"),
            (None, Some(password)) if !password.trim().is_empty() => Some("password"),
            _ => None,
        };
        let session = self.vault.read().clone();
        // **A direct unlock reaches the cards parked behind it**: each is an
        // ordinary approve card from here, and a client that already drew one
        // merges the restamped frame by id.
        let asks = Arc::clone(&self.vault_asks);
        let Some(session) = session else {
            if let Some(respond) = respond {
                let _ = respond.send(forge_primitives::vault::VaultUnlockOutcome::Refused {
                    reason: "no [vault] is configured".to_owned(),
                });
            }
            return;
        };
        let workspace = Arc::downgrade(self);
        // The proof fence: a clear that lands while the unlock's network work
        // is out moves this, and the grant is refused.
        let fence = self.vault_enrol.lock().clear_seq;
        tokio::spawn(async move {
            let unlock_session = Arc::clone(&session);
            let unlock = tokio::time::timeout(forge_tools::vault::UNLOCK_BOUND, async move {
                let result =
                    match (released, password.filter(|password| !password.trim().is_empty())) {
                        (Some(released), _) => session.unlock_with_released(released).await,
                        (None, Some(password)) => {
                            session
                                .unlock_with_password(
                                    password.to_string(),
                                    two_factor.as_deref().cloned(),
                                )
                                .await
                        }
                        (None, None) => {
                            return Err((false, "the master password is required".to_owned()));
                        }
                    };
                result.map_err(|error| (error.is_timeout(), error.to_string()))
            })
            .await;
            let mut proved = None;
            let answer = match unlock {
                Ok(Ok(generation)) => {
                    proved = Some(generation);
                    forge_primitives::vault::VaultUnlockOutcome::Unlocked
                }
                // **The session's own audit already recorded this attempt as
                // a timeout**, so no second line is written here.
                Ok(Err((true, _))) => {
                    tracing::warn!(
                        event_name = "vault_unlock_timed_out",
                        cause = "request",
                        purpose = "vault",
                        "the vault unlock request timed out without an answer"
                    );
                    unlock_timeout_answer()
                }
                Ok(Err((false, reason))) => {
                    forge_primitives::vault::VaultUnlockOutcome::Refused { reason }
                }
                Err(_) => {
                    // **The future was dropped before its own audit**: record
                    // the failed attempt under the door it entered. A timed-out
                    // unlock is forge's own problem, so the log carries the
                    // bound and the purpose beside the refusal the reader sees.
                    if let Some(door) = door {
                        unlock_session.record_unlock_timeout(door);
                    }
                    tracing::warn!(
                        event_name = "vault_unlock_timed_out",
                        cause = "bound",
                        bound_secs = forge_tools::vault::UNLOCK_BOUND.as_secs(),
                        purpose = "vault",
                        "the vault unlock passed its bound without an answer"
                    );
                    unlock_timeout_answer()
                }
            };
            if matches!(answer, forge_primitives::vault::VaultUnlockOutcome::Unlocked) {
                asks.rebase();
                // The reply lets the connection use the grant at once, so it
                // lands before the answer is sent. The grant is stamped with
                // the generation the proof held at and bound to the session
                // instance the proof ran on, so a lock, a session rebuild or a
                // clear that landed while the proof was out is not granted
                // on.
                if let (Some(generation), Some(connection), Some(door)) = (proved, initiator, door)
                    && let Some(workspace) = workspace.upgrade()
                    && workspace.grant_vault_enrolment(
                        connection,
                        generation,
                        &unlock_session,
                        fence,
                    )
                {
                    tracing::info!(
                        event_name = "vault_enrol_grant_issued",
                        connection,
                        door,
                        "a connection was granted vault enrolment after a proved unlock"
                    );
                }
            }
            if let Some(respond) = respond {
                let _ = respond.send(answer);
            }
        });
    }

    /// Tell every view the enrolment set moved, as the whole set the core
    /// holds. A write that cannot be read back announces nothing and says so;
    /// the next read still answers the truth.
    fn announce_biometric_enrolments(&self) {
        match self.biometric_enrolments() {
            Ok(enrolments) => {
                let _ =
                    self.update_tx.send(SessionUpdate::BiometricEnrolmentsChanged { enrolments });
            }
            Err(error) => tracing::warn!(
                event_name = "biometric_enrolments_unreadable",
                %error,
                "an enrolment write landed but the set could not be read back for the announcement",
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::SessionSlot;
    use crate::store::Db;

    /// A workspace with a real machine-local store under a temp dir, the way a
    /// boot opens one.
    fn workspace() -> (Arc<Workspace>, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, _updates) =
            Workspace::testing_stub_with_config_dir(dir.path().to_path_buf());
        let db = Db::open(&dir.path().join("store.redb")).expect("open store");
        workspace.install_db_for_test(db);
        (workspace, dir)
    }

    fn blob(bytes: &[u8]) -> String {
        BiometricBlob::encode(bytes).blob
    }

    /// Wait until a caller is parked on the session's unlock gate, bounded so
    /// a missed wake fails clearly rather than hanging.
    async fn wait_for_unlock_waiter(session: &forge_tools::vault::VaultSession) {
        for _ in 0..10_000 {
            if session.test_unlock_waiters() >= 1 {
                return;
            }
            tokio::task::yield_now().await;
        }
        panic!("the queued caller never reached the unlock gate");
    }

    /// Install an unlocked vault session on `workspace`, so an enrolment
    /// grant passes the live-session check.
    fn install_unlocked_vault(workspace: &Workspace) {
        use forge_tools::vault::VaultConfig;
        use forge_tools::vault::crypto::{Unlocked, make_symmetric_key};
        use forge_tools::vault::session::{test_install_unlocked, test_session};

        let config = VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session = Arc::new(test_session(&config, None, "test").expect("a session"));
        test_install_unlocked(
            &session,
            Unlocked {
                user_key: make_symmetric_key(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: String::new(),
            },
        );
        workspace.test_install_vault_session(session);
    }

    /// **The vault unlock bound is one number on both sides.** The client pins
    /// the same value in its socket tests, so a drift on either side reds its
    /// own suite rather than leaving the two halves disagreeing only in
    /// production.
    #[test]
    fn the_unlock_bound_is_fifteen_minutes() {
        assert_eq!(
            forge_tools::vault::UNLOCK_BOUND,
            std::time::Duration::from_secs(900),
            "the client's VAULT_UNLOCK_BOUND_MS pins the same bound",
        );
    }

    /// **A claim is checked against the vault purpose row, never the purpose
    /// the client names**: the token a claim answers is the vault's refresh
    /// token, so a device enrolled only for another purpose receives nothing.
    #[test]
    fn a_claim_requires_the_vault_purpose_row_and_answers_the_token() {
        use forge_tools::vault::VaultConfig;
        use forge_tools::vault::crypto::{Unlocked, make_symmetric_key};
        use forge_tools::vault::session::{test_install_unlocked, test_session};

        let (workspace, _dir) = workspace();
        let id = Uuid::new_v4();
        workspace.enrol_biometric(id, "this device", "vault", &blob(b"wrapped")).expect("enrol");
        let sso_id = Uuid::new_v4();
        workspace.enrol_biometric(sso_id, "sso device", "sso", &blob(b"other")).expect("enrol");
        let config = VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session = Arc::new(test_session(&config, None, "test").expect("a session"));
        test_install_unlocked(
            &session,
            Unlocked {
                user_key: make_symmetric_key(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: String::new(),
            },
        );
        *workspace.vault.write() = Some(session);

        let claim = workspace
            .vault_enrolment_claim(&id.to_string(), "vault")
            .expect("a matched row claims the connection");
        assert_eq!(
            claim.refresh_token.as_ref().map(|token| token.as_str()),
            Some("test-refresh"),
            "an unlocked session's token rides the claim",
        );
        assert!(
            workspace.vault_enrolment_claim(&id.to_string(), "sso").is_some(),
            "the wire's purpose field is not the check: the vault row is",
        );
        assert!(
            workspace.vault_enrolment_claim(&sso_id.to_string(), "sso").is_none(),
            "an sso-only enrolment receives no vault token",
        );
        assert!(
            workspace.vault_enrolment_claim(&sso_id.to_string(), "vault").is_none(),
            "an sso-only enrolment holds no vault row",
        );
        assert!(
            workspace.vault_enrolment_claim(&Uuid::new_v4().to_string(), "vault").is_none(),
            "another device is not this claim",
        );
        assert!(workspace.vault_enrolment_claim("not-a-uuid", "vault").is_none());

        // **A locked session still claims**: the row is the match, and the
        // token arrives with the next rotation.
        workspace.vault.read().as_ref().expect("the session").lock();
        let claim = workspace
            .vault_enrolment_claim(&id.to_string(), "vault")
            .expect("a locked session still matches the row");
        assert!(claim.refresh_token.is_none(), "a locked session holds no token to hand out");
    }

    /// Serve `bodies` in order across successive connections.
    async fn serve_bodies(bodies: Vec<String>) -> std::net::SocketAddr {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            for body in bodies {
                let (mut socket, _) = listener.accept().await.expect("accept");
                let mut buffer = [0u8; 8192];
                let _ = socket.read(&mut buffer).await;
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
            }
        });
        address
    }

    /// A server that answers requests in order and can hold one response
    /// until the test lets it go.
    struct HeldServer {
        address: std::net::SocketAddr,
        seen: tokio::sync::oneshot::Receiver<()>,
        release: tokio::sync::oneshot::Sender<()>,
    }

    /// Serve `answers` in order across successive connections, holding the
    /// response at `hold_index` until `release` is sent and signalling `seen`
    /// when that request arrives.
    async fn serve_held(answers: Vec<(u16, String)>, hold_index: usize) -> HeldServer {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("addr");
        let (seen_tx, seen_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let mut seen = Some(seen_tx);
            let mut release = Some(release_rx);
            for (index, (status, body)) in answers.into_iter().enumerate() {
                let (mut socket, _) = listener.accept().await.expect("accept");
                let mut buffer = [0u8; 8192];
                let _ = socket.read(&mut buffer).await;
                if index == hold_index {
                    if let Some(signal) = seen.take() {
                        let _ = signal.send(());
                    }
                    if let Some(held) = release.take() {
                        let _ = held.await;
                    }
                }
                let reason = if status == 200 { "OK" } else { "Bad Request" };
                let response = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
            }
        });
        HeldServer { address, seen: seen_rx, release: release_tx }
    }

    /// Serve the direct unlock's HTTP flow in order: the prelogin answer, the
    /// token and the sync.
    async fn serve_unlock(token: String) -> std::net::SocketAddr {
        serve_bodies(vec![
            serde_json::json!({ "kdf": 0, "kdfIterations": 100_000 }).to_string(),
            token,
            r#"{"profile":{},"folders":[],"ciphers":[]}"#.to_owned(),
        ])
        .await
    }

    /// **A direct unlock restamps the parked cards**: a card parked on the
    /// locked session is pushed back as an ordinary approve card, so a client
    /// that already drew it stops asking for the password.
    #[tokio::test]
    async fn a_direct_unlock_rebases_the_parked_cards() {
        use forge_primitives::vault::{VaultDraft, VaultTool, VaultUnlockOutcome};
        use forge_tools::vault::VaultConfig;
        use forge_tools::vault::crypto::derive_master_key;
        use forge_tools::vault::session::test_session;

        let pre = forge_tools::vault::models::Prelogin {
            kdf: 0,
            kdf_iterations: 100_000,
            kdf_memory: None,
            kdf_parallelism: None,
        };
        let master_key =
            derive_master_key("open sesame", "vault@example.com", &pre).expect("the master key");
        let (_user_key, wrapped) = master_key.make_user_key().expect("the user key");
        let token = serde_json::json!({
            "access_token": "access",
            "refresh_token": "refresh",
            "Key": wrapped.to_string(),
        })
        .to_string();
        let address = serve_unlock(token).await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, mut updates) =
            Workspace::testing_stub_with_config_dir(dir.path().to_path_buf());
        let config = VaultConfig {
            url: format!("http://{address}"),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session = Arc::new(test_session(&config, None, "test").expect("a session"));
        *workspace.vault.write() = Some(session);
        let seat = SessionSlot::orchestrator("Default", "forge");
        let draft = VaultDraft::new(VaultTool::Get, "read the password for 'bank'");
        let (id, _held) = workspace.vault_asks.register(&seat, draft, true);

        let (tx, rx) = tokio::sync::oneshot::channel();
        workspace.start_vault_unlock(Some("open sesame".to_owned()), None, None, Some(tx), Some(7));
        let outcome = rx.await.expect("the unlock answers");
        assert!(matches!(outcome, VaultUnlockOutcome::Unlocked), "{outcome:?}");

        let restamped = loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(10), updates.recv())
                .await
                .expect("the unlock restamps the card")
                .expect("the stream stays open");
            if let crate::protocol::SessionUpdate::VaultAskPending { draft, .. } = &*frame.update
                && draft.id == id
                && !draft.needs_unlock
            {
                break draft.clone();
            }
        };
        assert!(!restamped.needs_unlock, "the direct unlock makes it an ordinary card");
    }

    /// **A hung vault unlock answers the timeout sentence and audits its
    /// reason.** The inner request bound fires before the outer unlock bound,
    /// the session's own audit records the failed attempt once as a timeout,
    /// and the connection gets no grant.
    #[tokio::test(start_paused = true)]
    async fn a_hung_vault_unlock_answers_the_timeout_sentence_and_audits_timeout() {
        use forge_primitives::vault::{VaultReleased, VaultUnlockOutcome};
        use forge_tools::vault::VaultConfig;
        use forge_tools::vault::session::test_session;
        use tracing_subscriber::layer::SubscriberExt as _;

        let doors = [
            (Some("open sesame".to_owned()), None, "password", "open sesame"),
            (
                None,
                Some(VaultReleased {
                    refresh_token: "released-refresh-secret".to_owned(),
                    user_key: "released-user-key-secret".to_owned(),
                }),
                "released",
                "released-refresh-secret",
            ),
        ];
        for (password, released, door, secret) in doors {
            let dir = tempfile::tempdir().expect("tempdir");
            let (workspace, _updates) =
                Workspace::testing_stub_with_config_dir(dir.path().to_path_buf());
            // A server that accepts the connection and never answers.
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let address = listener.local_addr().expect("addr");
            tokio::spawn(async move {
                let (_socket, _) = listener.accept().await.expect("accept");
                std::future::pending::<()>().await;
            });
            let config = VaultConfig {
                url: format!("http://{address}"),
                email: "vault@example.com".to_owned(),
                idle_minutes: None,
            };
            let app_support = dir.path().join("app-support");
            let session =
                Arc::new(test_session(&config, Some(&app_support), "test").expect("a session"));
            *workspace.vault.write() = Some(Arc::clone(&session));
            workspace.register_vault_connection(7);

            let logged = crate::test_capture::WarnedEvents::default();
            let subscriber = tracing_subscriber::registry().with(logged.clone());
            let (tx, rx) = tokio::sync::oneshot::channel();
            let answer = {
                let _default = tracing::subscriber::set_default(subscriber);
                workspace.start_vault_unlock(password, None, released, Some(tx), Some(7));
                rx.await.expect("the hung unlock answers")
            };

            let audit = std::fs::read_to_string(app_support.join("vault").join("audit-test.jsonl"))
                .expect("the audit file");
            let lines: Vec<serde_json::Value> =
                audit.lines().map(|line| serde_json::from_str(line).expect("audit json")).collect();
            match answer {
                VaultUnlockOutcome::Refused { reason } => assert_eq!(
                    reason, "the vault did not answer the unlock in time",
                    "{door} door; audit lines: {lines:?}",
                ),
                VaultUnlockOutcome::Unlocked => {
                    panic!("a hung unlock answered Unlocked on the {door} door")
                }
            }
            let unlocks: Vec<&serde_json::Value> =
                lines.iter().filter(|line| line["event"] == "unlock").collect();
            assert_eq!(unlocks.len(), 1, "one unlock line, no duplicate timeout audit: {lines:?}");
            assert_eq!(unlocks[0]["door"], door);
            assert_eq!(unlocks[0]["outcome"], "failed");
            assert_eq!(unlocks[0]["reason"], "timeout");
            assert!(!audit.contains(secret), "no secret in the audit: {audit}");

            let records = logged.events();
            assert!(logged.warns("vault_unlock_timed_out"), "the timeout warning: {records:?}");
            let fields = logged.fields_for("vault_unlock_timed_out").expect("the warning's fields");
            assert!(
                fields.split_whitespace().any(|field| field == "cause=request"),
                "the log names the inner request cause: {fields}",
            );
            assert!(
                fields.split_whitespace().any(|field| field == "purpose=vault"),
                "the log names the purpose: {fields}",
            );
            assert!(
                !fields.split_whitespace().any(|field| field.starts_with("bound_secs=")),
                "the inner request timeout names no bound: {fields}",
            );

            assert!(
                !workspace.test_vault_enrolment_granted(7),
                "a timed-out unlock grants its connection nothing",
            );
            assert!(!workspace.vault_enrolment_granted(Some(7)));
        }
    }

    /// Enrol, release and revoke round-trip through the store the way the
    /// commands will.
    #[test]
    fn an_enrolment_releases_what_it_enrolled() {
        let (workspace, _dir) = workspace();
        let id = Uuid::new_v4();

        workspace
            .enrol_biometric(id, "Alex's MacBook Pro", "vault", &blob(b"wrapped-vault"))
            .expect("enrol");

        let enrolments = workspace.biometric_enrolments().expect("read");
        assert_eq!(enrolments.len(), 1);
        assert_eq!(enrolments[0].id, id);
        assert_eq!(enrolments[0].device, "Alex's MacBook Pro");
        assert_eq!(enrolment_purposes(&enrolments[0]), vec!["vault".to_owned()]);

        let released = workspace
            .release_biometric(id, "vault")
            .expect("release")
            .expect("the purpose is enrolled");
        assert_eq!(released.decode().expect("base64"), b"wrapped-vault");

        workspace.revoke_biometric(id, Some("vault")).expect("revoke");
        assert!(
            workspace.biometric_enrolments().expect("read").is_empty(),
            "the empty device is gone"
        );
        assert!(
            workspace.release_biometric(id, "vault").expect("release after revoke").is_none(),
            "a revoked purpose releases nothing",
        );
    }

    /// **The enrol command is a client's write**, so its dispatch arm is
    /// pinned: a person's press through `dispatch` stores the purpose and
    /// answers `true`, and a store refusal is a dispatch error rather than a
    /// silent `false`.
    #[test]
    fn the_enrol_command_stores_the_purpose() {
        let (workspace, _dir) = workspace();
        install_unlocked_vault(&workspace);
        workspace.test_grant_vault_enrolment(7);
        let id = Uuid::new_v4();
        let (sender, mut receiver) = tokio::sync::oneshot::channel();
        workspace
            .dispatch(crate::protocol::Command::BiometricEnrol {
                enrolment: id,
                device: "this device".to_owned(),
                purpose: "vault".to_owned(),
                blob: blob(b"wrapped"),
                respond: Some(sender),
                initiator: Some(7),
            })
            .expect("the enrol routes");
        assert!(receiver.try_recv().expect("answered"), "the write answers true");

        let enrolments = workspace.biometric_enrolments().expect("read");
        assert_eq!(enrolments.len(), 1);
        assert_eq!(enrolments[0].id, id);
        assert_eq!(enrolments[0].device, "this device");
        assert_eq!(enrolment_purposes(&enrolments[0]), vec!["vault".to_owned()]);

        workspace.test_grant_vault_enrolment(8);
        let refused = workspace.dispatch(crate::protocol::Command::BiometricEnrol {
            enrolment: Uuid::new_v4(),
            device: "this device".to_owned(),
            purpose: "vault".to_owned(),
            blob: "not base64!".to_owned(),
            respond: None,
            initiator: Some(8),
        });
        assert!(refused.is_err(), "a store refusal is a dispatch error, never `false`");
        assert_eq!(workspace.biometric_enrolments().expect("read").len(), 1, "nothing was stored");
    }

    /// The brief's own acceptance criterion: a second consumer is a purpose
    /// and a blob shape, not a store change, a table, or code in the first
    /// consumer's path. The two blobs here are deliberately different shapes
    /// and lengths, and each release answers only its own bytes.
    #[test]
    fn a_second_consumer_needs_only_a_purpose() {
        let (workspace, _dir) = workspace();
        let id = Uuid::new_v4();
        let second_shape = [7u8; 300];

        workspace
            .enrol_biometric(id, "phone", "vault", &blob(b"{\"refresh\":\"r\"}"))
            .expect("enrol the vault");
        workspace
            .enrol_biometric(id, "phone", "sso", &blob(&second_shape))
            .expect("enrol a second purpose");

        let enrolments = workspace.biometric_enrolments().expect("read");
        let mut purposes = enrolment_purposes(&enrolments[0]);
        purposes.sort_unstable();
        assert_eq!(purposes, ["sso".to_owned(), "vault".to_owned()]);

        assert_eq!(
            workspace.release_biometric(id, "vault").expect("release").expect("enrolled").decode(),
            Ok(b"{\"refresh\":\"r\"}".to_vec()),
        );
        assert_eq!(
            workspace.release_biometric(id, "sso").expect("release").unwrap().decode(),
            Ok(second_shape.to_vec()),
            "the second consumer's own shape comes back whole",
        );

        // Revoking one purpose leaves the other's bytes exactly as enrolled.
        workspace.revoke_biometric(id, Some("sso")).expect("revoke the second");
        let enrolments = workspace.biometric_enrolments().expect("read");
        assert_eq!(enrolment_purposes(&enrolments[0]), vec!["vault".to_owned()]);
        assert_eq!(
            workspace.release_biometric(id, "vault").expect("release").unwrap().decode(),
            Ok(b"{\"refresh\":\"r\"}".to_vec()),
            "the first consumer's blob survives the second's revocation",
        );
    }

    /// **A rewrite cannot create.** The rotation path is update-only, so a
    /// device the person revoked answers `false` and stays gone - the server
    /// half of the revoke that sticks.
    #[test]
    fn a_rewrite_never_creates_a_revoked_enrolment() {
        let (workspace, _dir) = workspace();
        let id = Uuid::new_v4();
        workspace.enrol_biometric(id, "phone", "vault", &blob(b"stale")).expect("enrol");
        assert!(
            workspace.rewrite_biometric(id, "vault", &blob(b"fresh")).expect("rewrite"),
            "an existing purpose is updated",
        );
        workspace.revoke_biometric(id, Some("vault")).expect("revoke");

        assert!(
            !workspace.rewrite_biometric(id, "vault", &blob(b"next")).expect("the rewrite answers"),
            "a revoked purpose refuses",
        );
        assert!(
            workspace.biometric_enrolments().expect("read").is_empty(),
            "and nothing is recreated",
        );
        assert!(
            !workspace
                .rewrite_biometric(Uuid::new_v4(), "vault", &blob(b"x"))
                .expect("an unknown id answers"),
            "an unknown id refuses too",
        );
    }

    /// **A re-enrol replaces rather than appends.** A rotation rewrite sends
    /// the same purpose with fresh bytes; a duplicate would leave the stale
    /// blob first and a release would hand back a token the account has
    /// already spent.
    #[test]
    fn a_re_enrol_replaces_the_purpose_rather_than_appending() {
        let (workspace, _dir) = workspace();
        let id = Uuid::new_v4();
        workspace.enrol_biometric(id, "phone", "vault", &blob(b"stale")).expect("first");
        workspace.enrol_biometric(id, "phone", "vault", &blob(b"fresh")).expect("re-enrol");

        let enrolments = workspace.biometric_enrolments().expect("read");
        assert_eq!(enrolments.len(), 1);
        assert_eq!(
            enrolment_purposes(&enrolments[0]),
            vec!["vault".to_owned()],
            "one purpose, not two",
        );
        assert_eq!(
            workspace.release_biometric(id, "vault").expect("release").expect("enrolled").decode(),
            Ok(b"fresh".to_vec()),
            "the fresh bytes are what a release hands back",
        );
    }

    /// The store keeps the exact bytes the client sent: a release is a byte
    /// copy, never a decode and re-encode by the core.
    #[test]
    fn the_stored_blob_is_the_byte_copy_of_what_was_enrolled() {
        let (workspace, dir) = workspace();
        let id = Uuid::new_v4();
        let bytes: Vec<u8> = (0u8..=255).collect();

        workspace.enrol_biometric(id, "device", "vault", &blob(&bytes)).expect("enrol");
        let released = workspace.release_biometric(id, "vault").expect("release");

        assert_eq!(released.expect("enrolled").decode(), Ok(bytes));
        drop(workspace);

        // The row on disk is the same bytes, read back by a fresh handle the
        // way the next boot reads it.
        let db = Db::open(&dir.path().join("store.redb")).expect("reopen");
        let stored = crate::store::biometric::get(&db, id).expect("read").expect("the row");
        assert_eq!(stored.purposes[0].blob, (0u8..=255).collect::<Vec<u8>>());
    }

    /// The enrolment set survives a restart: the store is the only place a
    /// recruitment lives, and a reboot with no enrolment would be a password
    /// typed for nothing.
    #[test]
    fn enrolments_survive_a_store_reopen() {
        let (workspace, dir) = workspace();
        let id = Uuid::new_v4();
        workspace.enrol_biometric(id, "MacBook Pro", "vault", &blob(b"kept")).expect("enrol");
        drop(workspace);

        let (workspace, _updates) =
            Workspace::testing_stub_with_config_dir(dir.path().to_path_buf());
        let db = Db::open(&dir.path().join("store.redb")).expect("reopen store");
        workspace.install_db_for_test(db);

        let enrolments = workspace.biometric_enrolments().expect("read after reopen");
        assert_eq!(enrolments.len(), 1);
        assert_eq!(enrolments[0].id, id);
        assert_eq!(
            workspace.release_biometric(id, "vault").expect("release").unwrap().decode(),
            Ok(b"kept".to_vec()),
        );
    }

    /// Revoking one device does not touch another's enrolment.
    #[test]
    fn revocation_drops_one_device_and_says_so() {
        let (workspace, _dir) = workspace();
        let mine = Uuid::new_v4();
        let theirs = Uuid::new_v4();
        workspace.enrol_biometric(mine, "desktop", "vault", &blob(b"a")).expect("enrol one");
        workspace.enrol_biometric(theirs, "phone", "vault", &blob(b"b")).expect("enrol two");

        workspace.revoke_biometric(mine, None).expect("revoke the whole device");

        let enrolments = workspace.biometric_enrolments().expect("read");
        assert_eq!(enrolments.len(), 1);
        assert_eq!(enrolments[0].id, theirs);
    }

    /// Every write and release announces the set a second client redraws from;
    /// a silent write is a client drawing a list that is no longer true.
    #[test]
    fn every_change_announces_the_set() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, mut updates) =
            Workspace::testing_stub_with_config_dir(dir.path().to_path_buf());
        let db = Db::open(&dir.path().join("store.redb")).expect("open store");
        workspace.install_db_for_test(db);
        let id = Uuid::new_v4();

        let mut announced = Vec::new();
        workspace.enrol_biometric(id, "device", "vault", &blob(b"one")).expect("enrol");
        while let Ok(update) = updates.try_recv() {
            if let SessionUpdate::BiometricEnrolmentsChanged { enrolments } =
                std::sync::Arc::unwrap_or_clone(update.update)
            {
                announced.push(enrolments);
            }
        }
        assert_eq!(announced.len(), 1, "the enrol announced the set");
        assert_eq!(announced[0].len(), 1);

        workspace.release_biometric(id, "vault").expect("release");
        let mut released_announcements = 0;
        while let Ok(update) = updates.try_recv() {
            if let SessionUpdate::BiometricEnrolmentsChanged { enrolments } =
                std::sync::Arc::unwrap_or_clone(update.update)
            {
                assert!(
                    enrolments[0].purposes[0].last_used_at.is_some(),
                    "the release's stamp is in the announcement",
                );
                released_announcements += 1;
            }
        }
        assert_eq!(released_announcements, 1, "the release announced the new stamp");

        workspace.revoke_biometric(id, Some("vault")).expect("revoke");
        let mut revoked = Vec::new();
        while let Ok(update) = updates.try_recv() {
            if let SessionUpdate::BiometricEnrolmentsChanged { enrolments } =
                std::sync::Arc::unwrap_or_clone(update.update)
            {
                revoked.push(enrolments);
            }
        }
        assert_eq!(revoked, vec![Vec::new()], "the revoke announced the empty set");
    }

    /// **The revoke is a command a client sends**, so its dispatch arm is
    /// pinned: a revoke through `dispatch` drops that purpose's row.
    #[test]
    fn the_revoke_command_drops_the_purpose() {
        let (workspace, _dir) = workspace();
        install_unlocked_vault(&workspace);
        let id = Uuid::new_v4();
        workspace.enrol_biometric(id, "phone", "vault", &blob(b"wrapped")).expect("enrol");

        workspace.test_grant_vault_enrolment(7);
        workspace
            .dispatch(crate::protocol::Command::BiometricRevoke {
                enrolment: id,
                purpose: Some("vault".to_owned()),
                initiator: Some(7),
            })
            .expect("the revoke routes");

        assert!(workspace.biometric_enrolments().expect("read").is_empty(), "the row is gone");
    }

    /// The enrolment material answered through the command is the session's
    /// only on a connection holding a vault enrolment grant; an ungranted
    /// connection, a locked session and an absent session answer `null`.
    #[test]
    fn the_enrolment_material_command_answers_the_session_or_nothing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, _updates) =
            Workspace::testing_stub_with_config_dir(dir.path().to_path_buf());

        let (sender, mut receiver) = tokio::sync::oneshot::channel();
        workspace
            .dispatch(crate::protocol::Command::VaultEnrolmentMaterial {
                respond: Some(sender),
                initiator: Some(7),
            })
            .expect("the command routes");
        assert!(receiver.try_recv().expect("answered").is_none(), "no [vault] means no material");

        let config = crate::config::VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "a@b.c".to_owned(),
            idle_minutes: None,
        };
        let session = Arc::new(
            forge_tools::vault::session::test_session(&config, None, "test").expect("a session"),
        );
        forge_tools::vault::session::test_install_unlocked(
            &session,
            forge_tools::vault::crypto::Unlocked {
                user_key: forge_tools::vault::crypto::make_symmetric_key(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: String::new(),
            },
        );
        *workspace.vault.write() = Some(session);

        let (sender, mut receiver) = tokio::sync::oneshot::channel();
        workspace
            .dispatch(crate::protocol::Command::VaultEnrolmentMaterial {
                respond: Some(sender),
                initiator: None,
            })
            .expect("the command routes");
        assert!(
            receiver.try_recv().expect("answered").is_none(),
            "an unlocked session answers an ungranted connection nothing",
        );

        workspace.test_grant_vault_enrolment(7);
        let (sender, mut receiver) = tokio::sync::oneshot::channel();
        workspace
            .dispatch(crate::protocol::Command::VaultEnrolmentMaterial {
                respond: Some(sender),
                initiator: Some(7),
            })
            .expect("the command routes");
        let material = receiver.try_recv().expect("answered").expect("the material");
        assert_eq!(material.refresh_token, "test-refresh");
        assert!(!material.user_key.is_empty(), "the user key rides with it");

        workspace.dispatch(crate::protocol::Command::VaultLock).expect("the lock routes");

        let (sender, mut receiver) = tokio::sync::oneshot::channel();
        workspace
            .dispatch(crate::protocol::Command::VaultEnrolmentMaterial {
                respond: Some(sender),
                initiator: Some(7),
            })
            .expect("the command routes");
        assert!(
            receiver.try_recv().expect("answered").is_none(),
            "a locked session means no material, even for a previously granted connection",
        );
    }

    /// **The material read and the grant check are one step.** A connection
    /// with a grant reads the material through the atomic helper; an
    /// ungranted connection, a command with no connection, and a connection
    /// whose linked enrolment was revoked all get `None`.
    #[test]
    fn the_enrolment_material_is_atomic_with_the_grant() {
        let (workspace, _dir) = workspace();
        install_unlocked_vault(&workspace);
        let id = Uuid::new_v4();
        workspace.enrol_biometric(id, "phone", "vault", &blob(b"wrapped")).expect("enrol");
        workspace.test_grant_vault_enrolment(7);

        assert!(
            workspace.vault_enrolment_material_for(Some(7)).is_some(),
            "a granted connection gets the live session's material",
        );
        assert!(
            workspace.vault_enrolment_material_for(Some(8)).is_none(),
            "an ungranted connection gets no material",
        );
        assert!(
            workspace.vault_enrolment_material_for(None).is_none(),
            "a command with no connection gets no material",
        );

        let fence = workspace.vault_enrol_clear_seq();
        workspace.link_vault_enrolment(Some(7), id, fence);
        workspace.test_grant_vault_enrolment(9);
        workspace
            .dispatch(crate::protocol::Command::BiometricRevoke {
                enrolment: id,
                purpose: Some("vault".to_owned()),
                initiator: Some(9),
            })
            .expect("the granted revoke lands");
        assert!(
            workspace.vault_enrolment_material_for(Some(7)).is_none(),
            "a linked-revoked connection gets no material",
        );
    }

    /// A direct unlock from the client: no session refuses by name; an
    /// already-unlocked session verifies the password at the identity server,
    /// so an unreachable or refusing server refuses; an empty password
    /// refuses before a network call.
    #[tokio::test]
    async fn the_unlock_command_answers_the_session_or_a_refusal() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, _updates) =
            Workspace::testing_stub_with_config_dir(dir.path().to_path_buf());

        let (sender, receiver) = tokio::sync::oneshot::channel();
        workspace
            .dispatch(crate::protocol::Command::VaultUnlock {
                password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
                respond: Some(sender),
                initiator: Some(7),
            })
            .expect("the command routes");
        let answer = tokio::time::timeout(std::time::Duration::from_secs(5), receiver)
            .await
            .expect("answered in time")
            .expect("answered");
        match answer {
            forge_primitives::vault::VaultUnlockOutcome::Refused { reason } => {
                assert!(reason.contains("[vault]"), "no vault refuses by name: {reason}");
            }
            forge_primitives::vault::VaultUnlockOutcome::Unlocked => {
                panic!("no vault answered Unlocked")
            }
        }

        let config = crate::config::VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "a@b.c".to_owned(),
            idle_minutes: None,
        };
        let session = Arc::new(
            forge_tools::vault::session::test_session(&config, None, "test").expect("a session"),
        );
        forge_tools::vault::session::test_install_unlocked(
            &session,
            forge_tools::vault::crypto::Unlocked {
                user_key: forge_tools::vault::crypto::make_symmetric_key(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: String::new(),
            },
        );
        *workspace.vault.write() = Some(session);

        // **An already-unlocked session verifies the password rather than
        // answering the open state back.** This session's identity server is
        // unreachable, so the verification refuses.
        let (sender, receiver) = tokio::sync::oneshot::channel();
        workspace
            .dispatch(crate::protocol::Command::VaultUnlock {
                password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
                respond: Some(sender),
                initiator: Some(7),
            })
            .expect("the command routes");
        let answer = tokio::time::timeout(std::time::Duration::from_secs(5), receiver)
            .await
            .expect("answered in time")
            .expect("answered");
        match answer {
            forge_primitives::vault::VaultUnlockOutcome::Refused { reason } => {
                assert!(
                    reason.contains("request failed"),
                    "the refused verification names its failure: {reason}"
                );
            }
            forge_primitives::vault::VaultUnlockOutcome::Unlocked => {
                panic!("an unverified password answered Unlocked")
            }
        }

        let (sender, receiver) = tokio::sync::oneshot::channel();
        workspace
            .dispatch(crate::protocol::Command::VaultUnlock {
                password: Some("   ".to_owned()),
                two_factor: None,
                released: None,
                respond: Some(sender),
                initiator: Some(7),
            })
            .expect("the command routes");
        let answer = tokio::time::timeout(std::time::Duration::from_secs(5), receiver)
            .await
            .expect("answered in time")
            .expect("answered");
        match answer {
            forge_primitives::vault::VaultUnlockOutcome::Refused { reason } => {
                assert!(reason.contains("password"), "the empty password is named: {reason}");
            }
            forge_primitives::vault::VaultUnlockOutcome::Unlocked => {
                panic!("an empty password answered Unlocked")
            }
        }
        assert!(!workspace.vault_enrolment_granted(Some(7)), "a refused unlock grants nothing");
    }

    /// **A released unlock opens the session too**: the gesture door sends the
    /// material a platform authenticator released, and the same direct unlock
    /// task redeems its refresh token and installs the user key.
    #[tokio::test]
    async fn the_unlock_command_accepts_released_material() {
        use forge_primitives::vault::{VaultReleased, VaultUnlockOutcome};
        use forge_tools::vault::VaultConfig;
        use forge_tools::vault::crypto::derive_master_key;
        use forge_tools::vault::session::test_session;

        let pre = forge_tools::vault::models::Prelogin {
            kdf: 0,
            kdf_iterations: 100_000,
            kdf_memory: None,
            kdf_parallelism: None,
        };
        let master_key =
            derive_master_key("open sesame", "vault@example.com", &pre).expect("the master key");
        let (user_key, wrapped) = master_key.make_user_key().expect("the user key");
        let token = serde_json::json!({
            "access_token": "access",
            "refresh_token": "refresh",
            "Key": wrapped.to_string(),
        })
        .to_string();
        let address =
            serve_bodies(vec![token, r#"{"profile":{},"folders":[],"ciphers":[]}"#.to_owned()])
                .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, _updates) =
            Workspace::testing_stub_with_config_dir(dir.path().to_path_buf());
        let config = VaultConfig {
            url: format!("http://{address}"),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session = Arc::new(test_session(&config, None, "test").expect("a session"));
        *workspace.vault.write() = Some(Arc::clone(&session));
        assert!(session.is_locked(), "precondition: the session starts locked");
        workspace.register_vault_connection(7);

        let (sender, receiver) = tokio::sync::oneshot::channel();
        workspace
            .dispatch(crate::protocol::Command::VaultUnlock {
                password: None,
                two_factor: None,
                released: Some(VaultReleased {
                    refresh_token: "refresh".to_owned(),
                    user_key: user_key.0.to_base64().to_string(),
                }),
                respond: Some(sender),
                initiator: Some(7),
            })
            .expect("the command routes");
        let answer = tokio::time::timeout(std::time::Duration::from_secs(5), receiver)
            .await
            .expect("answered in time")
            .expect("answered");
        assert!(matches!(answer, VaultUnlockOutcome::Unlocked), "{answer:?}");
        assert!(!session.is_locked(), "the released material opened the session");
        assert!(
            workspace.vault_enrolment_granted(Some(7)),
            "the verified released unlock grants the initiating connection",
        );
        assert!(
            !workspace.vault_enrolment_granted(Some(8)),
            "another connection is not granted by it",
        );
        assert!(
            !workspace.vault_enrolment_granted(None),
            "a command with no connection is never granted",
        );
    }

    /// A blob that is not base64, an empty one, an oversized one and a
    /// nameless purpose are all refused before anything is stored.
    #[test]
    fn a_blob_that_cannot_be_stored_is_refused() {
        let (workspace, _dir) = workspace();
        let id = Uuid::new_v4();

        assert!(workspace.enrol_biometric(id, "device", "vault", "not base64!").is_err());
        assert!(workspace.enrol_biometric(id, "device", "vault", &blob(b"")).is_err());
        assert!(
            workspace
                .enrol_biometric(id, "device", "vault", &blob(&vec![0u8; MAX_BLOB_BYTES + 1]))
                .is_err(),
            "a blob past the cap is refused",
        );
        assert!(workspace.enrol_biometric(id, "device", " ", &blob(b"x")).is_err());
        assert!(workspace.enrol_biometric(id, "  ", "vault", &blob(b"x")).is_err());
        assert!(
            workspace.biometric_enrolments().expect("read").is_empty(),
            "nothing a refusal touched was stored",
        );
    }

    /// The lock drops the session's keys and re-stamps a parked card so a dock
    /// that already drew one asks for the password again.
    #[test]
    fn locking_the_vault_locks_the_session_and_rebases_the_cards() {
        use crate::config::VaultConfig;
        use forge_primitives::vault::{VaultDraft, VaultTool};
        use forge_tools::vault::crypto;
        use forge_tools::vault::session::{test_install_unlocked, test_session};

        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, _updates) =
            Workspace::testing_stub_with_config_dir(dir.path().to_path_buf());
        let config = VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "a@b.c".to_owned(),
            idle_minutes: None,
        };
        let session = Arc::new(test_session(&config, None, "test").expect("a session"));
        test_install_unlocked(
            &session,
            crypto::Unlocked {
                user_key: crypto::make_symmetric_key(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: String::new(),
            },
        );
        *workspace.vault.write() = Some(Arc::clone(&session));
        let caller = SessionSlot::orchestrator("Default", "forge");
        let draft = VaultDraft::new(VaultTool::Get, "read the password for 'bank'");
        workspace.vault_asks.register(&caller, draft, false);
        let batch = forge_primitives::vault::VaultBatchDraft::new(vec![
            forge_primitives::vault::VaultBatchItem::from_draft(&VaultDraft::new(
                VaultTool::Trash,
                "move 'bank' to the trash",
            )),
        ]);
        workspace.vault_asks.register_batch(&caller, batch, false);
        assert!(!session.is_locked());

        assert!(workspace.lock_vault());

        assert!(session.is_locked(), "the lock drops the keys");
        let asks = forge_primitives::AskSource::asks(workspace.vault_asks.as_ref(), &caller);
        assert_eq!(asks.len(), 2, "both parked cards remain held");
        assert!(
            asks.iter().any(|ask| matches!(
                &ask.payload,
                crate::protocol::PendingAsk::Vault(draft) if draft.needs_unlock
            )),
            "the parked card asks for the password again",
        );
        assert!(
            asks.iter().any(|ask| matches!(
                &ask.payload,
                crate::protocol::PendingAsk::VaultBatch(draft) if draft.needs_unlock
            )),
            "the parked batch card asks for the password again",
        );
    }

    /// A lock with no `[vault]` configured is a no-op that answers false,
    /// rather than a refusal a view has no card to draw.
    #[test]
    fn a_lock_with_no_vault_answers_false() {
        let (workspace, _dir) = workspace();
        assert!(!workspace.lock_vault());
    }

    /// **The release is live and answers through the command bus.** The view
    /// read that used to sit beside it went with the settings page, but the
    /// unlock card waits on this responder: the enrolled purpose must answer
    /// the same blob the enrol wrote, and any other purpose `None`, which is
    /// the answer that sends a client to its password.
    #[test]
    fn a_release_answers_its_command_reply() {
        let (workspace, _dir) = workspace();
        let id = Uuid::new_v4();
        let stored = BiometricBlob::encode(b"wrapped-secret");
        workspace
            .enrol_biometric(id, "this device", "vault", &stored.blob)
            .expect("the enrol lands");

        let (respond, mut answered) = tokio::sync::oneshot::channel();
        workspace
            .dispatch(crate::protocol::Command::BiometricRelease {
                enrolment: id,
                purpose: "vault".to_owned(),
                respond: Some(respond),
                initiator: None,
            })
            .expect("the release routes");
        assert_eq!(
            answered.try_recv().expect("answered").expect("the purpose is enrolled"),
            stored,
            "the release answers the bytes the enrolment stored",
        );

        let (respond, mut answered) = tokio::sync::oneshot::channel();
        workspace
            .dispatch(crate::protocol::Command::BiometricRelease {
                enrolment: id,
                purpose: "sso".to_owned(),
                respond: Some(respond),
                initiator: None,
            })
            .expect("the release routes");
        assert_eq!(
            answered.try_recv().expect("answered"),
            None,
            "an unenrolled purpose answers nothing, so the client falls back to its password",
        );
    }

    /// **A store that cannot be read is a refusal, not `None`.** `None` sends
    /// the client to its password; a refusal tells it the release did not
    /// happen.
    #[test]
    fn a_release_with_no_store_is_refused_rather_than_answered_nothing() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let (workspace, _updates) =
            Workspace::testing_stub_with_config_dir(dir.path().to_path_buf());

        let (respond, mut answered) = tokio::sync::oneshot::channel();
        let refused = workspace.dispatch(crate::protocol::Command::BiometricRelease {
            enrolment: Uuid::new_v4(),
            purpose: "vault".to_owned(),
            respond: Some(respond),
            initiator: None,
        });
        assert!(refused.is_err(), "a closed store is a dispatch refusal");
        assert!(answered.try_recv().is_err(), "and nothing is answered on the responder");
    }

    /// **An ungranted connection cannot enrol a device.** The open shared
    /// vault is not enough: the connection must prove a person-present
    /// unlock, and the refusal names what to do.
    #[test]
    fn an_ungranted_enrol_is_refused_and_stores_nothing() {
        let (workspace, _dir) = workspace();
        install_unlocked_vault(&workspace);
        let refused = workspace.dispatch(crate::protocol::Command::BiometricEnrol {
            enrolment: Uuid::new_v4(),
            device: "this device".to_owned(),
            purpose: "vault".to_owned(),
            blob: blob(b"wrapped"),
            respond: None,
            initiator: Some(7),
        });
        match refused {
            Err(crate::protocol::DispatchError::BiometricRefused { reason }) => {
                assert!(
                    reason.contains(
                        "unlock it with the master password or an enrolled device's gesture"
                    ),
                    "{reason}"
                );
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
        assert!(workspace.biometric_enrolments().expect("read").is_empty(), "nothing was stored");
    }

    /// **An ungranted connection cannot revoke a device.** The refusal names
    /// what to do and the row stays.
    #[test]
    fn an_ungranted_revoke_is_refused_and_keeps_the_row() {
        let (workspace, _dir) = workspace();
        install_unlocked_vault(&workspace);
        let id = Uuid::new_v4();
        workspace.enrol_biometric(id, "phone", "vault", &blob(b"wrapped")).expect("enrol");
        let refused = workspace.dispatch(crate::protocol::Command::BiometricRevoke {
            enrolment: id,
            purpose: Some("vault".to_owned()),
            initiator: Some(7),
        });
        match refused {
            Err(crate::protocol::DispatchError::BiometricRefused { reason }) => {
                assert!(reason.contains("lock and unlock it here with the master password or an enrolled device's gesture"), "{reason}");
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
        assert_eq!(workspace.biometric_enrolments().expect("read").len(), 1, "the row stays");
    }

    /// **An ungranted connection cannot whole-device revoke either.** A
    /// `purpose: None` revoke is gated too, and the row stays.
    #[test]
    fn an_ungranted_whole_device_revoke_is_refused_and_keeps_the_row() {
        let (workspace, _dir) = workspace();
        install_unlocked_vault(&workspace);
        let id = Uuid::new_v4();
        workspace.enrol_biometric(id, "phone", "vault", &blob(b"wrapped")).expect("enrol");
        let refused = workspace.dispatch(crate::protocol::Command::BiometricRevoke {
            enrolment: id,
            purpose: None,
            initiator: Some(7),
        });
        match refused {
            Err(crate::protocol::DispatchError::BiometricRefused { reason }) => {
                assert!(reason.contains("lock and unlock it here with the master password or an enrolled device's gesture"), "{reason}");
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
        assert_eq!(workspace.biometric_enrolments().expect("read").len(), 1, "the row stays");
    }

    /// **One unlock enrols one device.** A successful enrol spends the
    /// connection's grant, so a second enrol from it is refused and stores
    /// nothing.
    #[test]
    fn a_successful_enrol_consumes_its_grant() {
        let (workspace, _dir) = workspace();
        install_unlocked_vault(&workspace);
        workspace.test_grant_vault_enrolment(7);
        workspace
            .dispatch(crate::protocol::Command::BiometricEnrol {
                enrolment: Uuid::new_v4(),
                device: "this device".to_owned(),
                purpose: "vault".to_owned(),
                blob: blob(b"one"),
                respond: None,
                initiator: Some(7),
            })
            .expect("the granted enrol lands");
        let refused = workspace.dispatch(crate::protocol::Command::BiometricEnrol {
            enrolment: Uuid::new_v4(),
            device: "second device".to_owned(),
            purpose: "vault".to_owned(),
            blob: blob(b"two"),
            respond: None,
            initiator: Some(7),
        });
        assert!(refused.is_err(), "the grant is spent by the first enrol");
        assert_eq!(
            workspace.biometric_enrolments().expect("read").len(),
            1,
            "the second enrol stored nothing",
        );
    }

    /// **A store-failure enrol leaves the taken grant unspent.** The grant is
    /// taken atomically before the write; a refused write restores it, so the
    /// connection keeps its authority and can enrol once the store is open.
    #[test]
    fn a_store_refusal_restores_the_taken_enrolment_grant() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, _updates) =
            Workspace::testing_stub_with_config_dir(dir.path().to_path_buf());
        install_unlocked_vault(&workspace);
        workspace.test_grant_vault_enrolment(7);
        assert!(workspace.test_vault_enrolment_granted(7), "precondition: the grant is held");

        let refused = workspace.dispatch(crate::protocol::Command::BiometricEnrol {
            enrolment: Uuid::new_v4(),
            device: "this device".to_owned(),
            purpose: "vault".to_owned(),
            blob: blob(b"wrapped"),
            respond: None,
            initiator: Some(7),
        });
        match refused {
            Err(crate::protocol::DispatchError::BiometricRefused { reason }) => {
                assert_eq!(
                    reason, "the machine-local store is not open",
                    "the refusal is the store's, not the gate's: {reason}",
                );
            }
            other => panic!("a store refusal is a dispatch error: {other:?}"),
        }
        assert!(
            workspace.test_vault_enrolment_granted(7),
            "the failed write restored the unspent grant",
        );
        assert!(
            workspace.vault_enrolment_granted(Some(7)),
            "and the restored grant is still valid",
        );
    }

    /// **A revoke clears the grant of every connection linked to the
    /// enrolment** - the one that enrolled it, the one that released its
    /// blob and the one that claimed it - while a connection that unlocked
    /// and revoked an unrelated device keeps its own grant.
    #[test]
    fn a_revoke_clears_the_grant_of_a_linked_connection() {
        let (workspace, _dir) = workspace();
        install_unlocked_vault(&workspace);
        let id = Uuid::new_v4();
        workspace.test_grant_vault_enrolment(7);
        workspace
            .dispatch(crate::protocol::Command::BiometricEnrol {
                enrolment: id,
                device: "this device".to_owned(),
                purpose: "vault".to_owned(),
                blob: blob(b"wrapped"),
                respond: None,
                initiator: Some(7),
            })
            .expect("the granted enrol lands");
        let (sender, mut receiver) = tokio::sync::oneshot::channel();
        workspace
            .dispatch(crate::protocol::Command::BiometricRelease {
                enrolment: id,
                purpose: "vault".to_owned(),
                respond: Some(sender),
                initiator: Some(8),
            })
            .expect("the release routes");
        let _ = receiver.try_recv().expect("answered");
        let fence = workspace.vault_enrol_clear_seq();
        workspace.vault_record_enrolment_claim(10, &id.to_string(), fence);

        workspace.test_grant_vault_enrolment(7);
        workspace.test_grant_vault_enrolment(8);
        workspace.test_grant_vault_enrolment(9);
        workspace.test_grant_vault_enrolment(10);
        workspace
            .dispatch(crate::protocol::Command::BiometricRevoke {
                enrolment: id,
                purpose: Some("vault".to_owned()),
                initiator: Some(9),
            })
            .expect("the granted revoke lands");

        assert!(
            !workspace.vault_enrolment_granted(Some(7)),
            "the enrolling connection lost its grant",
        );
        assert!(
            !workspace.vault_enrolment_granted(Some(8)),
            "the releasing connection lost its grant",
        );
        assert!(
            !workspace.vault_enrolment_granted(Some(10)),
            "the claiming connection lost its grant",
        );
        assert!(
            workspace.vault_enrolment_granted(Some(9)),
            "an unrelated revoking connection keeps its own grant",
        );
    }

    /// **A whole-device revoke clears a linked connection's grant only when
    /// the row carried a vault purpose.** A release links on any matched
    /// purpose, so an sso-only row's whole-device revoke clears nothing; a
    /// vault row's whole-device revoke still clears.
    #[test]
    fn a_whole_device_revoke_clears_linked_grants_only_when_the_row_carried_vault() {
        let (workspace, _dir) = workspace();
        install_unlocked_vault(&workspace);
        let sso = Uuid::new_v4();
        workspace.enrol_biometric(sso, "sso device", "sso", &blob(b"other")).expect("enrol");

        workspace.test_grant_vault_enrolment(7);
        let (sender, mut receiver) = tokio::sync::oneshot::channel();
        workspace
            .dispatch(crate::protocol::Command::BiometricRelease {
                enrolment: sso,
                purpose: "sso".to_owned(),
                respond: Some(sender),
                initiator: Some(7),
            })
            .expect("the release routes");
        assert!(
            receiver.try_recv().expect("answered").is_some(),
            "the sso row releases its own blob and links the releaser",
        );

        workspace.test_grant_vault_enrolment(9);
        workspace
            .dispatch(crate::protocol::Command::BiometricRevoke {
                enrolment: sso,
                purpose: None,
                initiator: Some(9),
            })
            .expect("the granted whole-device revoke lands");
        assert!(
            workspace.biometric_enrolments().expect("read").is_empty(),
            "the sso-only row is gone",
        );
        assert!(
            workspace.vault_enrolment_granted(Some(7)),
            "the linked connection keeps its grant: no vault purpose was removed",
        );

        let vault = Uuid::new_v4();
        workspace
            .enrol_biometric(vault, "vault device", "vault", &blob(b"wrapped"))
            .expect("enrol");
        let (sender, mut receiver) = tokio::sync::oneshot::channel();
        workspace
            .dispatch(crate::protocol::Command::BiometricRelease {
                enrolment: vault,
                purpose: "vault".to_owned(),
                respond: Some(sender),
                initiator: Some(7),
            })
            .expect("the release routes");
        assert!(receiver.try_recv().expect("answered").is_some(), "the vault row releases");

        workspace
            .dispatch(crate::protocol::Command::BiometricRevoke {
                enrolment: vault,
                purpose: None,
                initiator: Some(9),
            })
            .expect("the granted whole-device revoke lands");
        assert!(
            !workspace.vault_enrolment_granted(Some(7)),
            "a vault row's whole-device revoke clears the linked connection's grant",
        );
    }

    /// **A lock clears every enrolment grant**, and a missing session
    /// answers no grant at all: authority never outlives the unlock that
    /// earned it.
    #[test]
    fn a_lock_clears_every_enrolment_grant() {
        let (granted, _dir) = workspace();
        install_unlocked_vault(&granted);
        granted.test_grant_vault_enrolment(7);
        assert!(granted.vault_enrolment_granted(Some(7)));

        granted.dispatch(crate::protocol::Command::VaultLock).expect("the lock routes");
        install_unlocked_vault(&granted);
        assert!(
            !granted.vault_enrolment_granted(Some(7)),
            "the lock cleared the grant even after the session opened again",
        );

        let (empty, _other) = workspace();
        empty.test_grant_vault_enrolment(5);
        assert!(!empty.vault_enrolment_granted(Some(5)), "no vault session means no grant");
    }

    /// **An unrelated reload keeps the vault enrolment grants.** A rebuilt
    /// `[vault]` session is a new lock state and clears them; a reload that
    /// reinstalls the same session leaves them standing.
    #[test]
    fn a_reload_clears_grants_only_when_the_vault_session_is_rebuilt() {
        use forge_tools::vault::VaultConfig;
        use forge_tools::vault::crypto::{Unlocked, make_symmetric_key};
        use forge_tools::vault::session::{test_install_unlocked, test_session};

        let dir = tempfile::tempdir().expect("tempdir");
        let config_path = crate::config::ensure_forge_data_dir(dir.path())
            .expect("forge/ dir")
            .join("forge.toml");
        let base = "\
[[orgs]]
name = \"Default\"
accounts = [\"Personal\"]

[[orgs.projects]]
name = \"forge\"
path = \"~/Projects/forge\"

[[accounts]]
display_name = \"Personal\"
token = \"t\"
models = [\"claude-sonnet-5\"]
provider = \"anthropic\"

[vault]
url = \"https://vault.example.com\"
email = \"vault@example.com\"
";
        std::fs::write(&config_path, base).expect("write forge.toml");
        let workspace =
            Arc::new(Workspace::new_for_test(dir.path().to_path_buf()).expect("workspace"));
        let config = VaultConfig {
            url: "https://vault.example.com".to_owned(),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session = Arc::new(test_session(&config, None, "test").expect("a session"));
        test_install_unlocked(
            &session,
            Unlocked {
                user_key: make_symmetric_key(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: String::new(),
            },
        );
        workspace.test_install_vault_session(Arc::clone(&session));
        workspace.test_grant_vault_enrolment(7);
        assert!(workspace.test_vault_enrolment_granted(7), "precondition: the grant is held");

        let unrelated = format!("{base}# an unrelated edit\n");
        std::fs::write(&config_path, unrelated).expect("write the unrelated edit");
        workspace.reload_config().expect("the unrelated edit loads");
        let kept = workspace.vault.read().clone().expect("still configured");
        assert!(Arc::ptr_eq(&session, &kept), "the same session is reinstalled");
        assert!(
            workspace.test_vault_enrolment_granted(7),
            "an unchanged [vault] section keeps the grant",
        );

        let changed = base.replace("vault@example.com", "other@example.com");
        std::fs::write(&config_path, changed).expect("write the changed section");
        workspace.reload_config().expect("the changed vault section loads");
        assert!(
            !workspace.test_vault_enrolment_granted(7),
            "a rebuilt [vault] session clears every grant",
        );
    }

    /// **A release links only a row the store matched.** A client-named id
    /// the store does not hold answers `None` and must neither grow the link
    /// set nor let a later revoke of that id clear the releaser's grant.
    #[test]
    fn a_release_links_only_when_the_row_matched() {
        let (workspace, _dir) = workspace();
        install_unlocked_vault(&workspace);
        let unknown = Uuid::new_v4();
        let (sender, mut receiver) = tokio::sync::oneshot::channel();
        workspace
            .dispatch(crate::protocol::Command::BiometricRelease {
                enrolment: unknown,
                purpose: "vault".to_owned(),
                respond: Some(sender),
                initiator: Some(7),
            })
            .expect("the release routes");
        assert_eq!(receiver.try_recv().expect("answered"), None, "no row matched");

        workspace.test_grant_vault_enrolment(7);
        assert!(workspace.test_vault_enrolment_granted(7));
        workspace.test_grant_vault_enrolment(9);
        workspace
            .dispatch(crate::protocol::Command::BiometricRevoke {
                enrolment: unknown,
                purpose: Some("vault".to_owned()),
                initiator: Some(9),
            })
            .expect("the revoke routes");
        assert!(
            workspace.vault_enrolment_granted(Some(7)),
            "an unmatched release linked nothing, so the revoke kept connection 7's grant",
        );
    }

    /// **A non-vault purpose revoke clears no linked grant.** An ungranted
    /// connection revoking `sso` from an enrolment whose only purpose is
    /// `vault` removes nothing and leaves the linked connection's grant
    /// standing.
    #[test]
    fn a_non_vault_purpose_revoke_clears_no_linked_grant() {
        let (workspace, _dir) = workspace();
        install_unlocked_vault(&workspace);
        let id = Uuid::new_v4();
        workspace.enrol_biometric(id, "phone", "vault", &blob(b"wrapped")).expect("enrol");
        workspace.test_grant_vault_enrolment(7);
        let fence = workspace.vault_enrol_clear_seq();
        workspace.link_vault_enrolment(Some(7), id, fence);

        workspace
            .dispatch(crate::protocol::Command::BiometricRevoke {
                enrolment: id,
                purpose: Some("sso".to_owned()),
                initiator: Some(8),
            })
            .expect("a non-vault revoke is ungated");

        let enrolments = workspace.biometric_enrolments().expect("read");
        assert_eq!(
            enrolment_purposes(&enrolments[0]),
            vec!["vault".to_owned()],
            "the vault row stays"
        );
        assert!(
            workspace.vault_enrolment_granted(Some(7)),
            "a non-vault purpose revoke clears no linked grant",
        );
    }

    /// **A no-op vault revoke clears no linked grant.** A granted connection
    /// revoking a vault purpose on an unknown id removes nothing, so a
    /// connection linked to that id keeps its grant.
    #[test]
    fn a_noop_vault_revoke_clears_no_linked_grant() {
        let (workspace, _dir) = workspace();
        install_unlocked_vault(&workspace);
        let unknown = Uuid::new_v4();
        workspace.test_grant_vault_enrolment(7);
        let fence = workspace.vault_enrol_clear_seq();
        workspace.link_vault_enrolment(Some(7), unknown, fence);
        workspace.test_grant_vault_enrolment(9);

        workspace
            .dispatch(crate::protocol::Command::BiometricRevoke {
                enrolment: unknown,
                purpose: Some("vault".to_owned()),
                initiator: Some(9),
            })
            .expect("the granted revoke routes");

        assert!(
            workspace.vault_enrolment_granted(Some(7)),
            "a no-op vault revoke clears no linked grant",
        );
        assert!(
            workspace.test_vault_enrolment_granted(7),
            "and the linked connection's raw grant stays",
        );
    }

    /// **A padded vault purpose is trimmed for the store too.** A granted
    /// connection revoking `" vault "` removes the vault purpose row and
    /// clears the linked connection's grant, while keeping its own.
    #[test]
    fn a_padded_vault_purpose_revoke_removes_the_row_and_clears_linked_grants() {
        let (workspace, _dir) = workspace();
        install_unlocked_vault(&workspace);
        let id = Uuid::new_v4();
        workspace.enrol_biometric(id, "phone", "vault", &blob(b"wrapped")).expect("enrol");
        workspace.test_grant_vault_enrolment(7);
        let fence = workspace.vault_enrol_clear_seq();
        workspace.link_vault_enrolment(Some(7), id, fence);
        workspace.test_grant_vault_enrolment(9);

        workspace
            .dispatch(crate::protocol::Command::BiometricRevoke {
                enrolment: id,
                purpose: Some(" vault ".to_owned()),
                initiator: Some(9),
            })
            .expect("the granted revoke lands");

        assert!(
            workspace.biometric_enrolments().expect("read").is_empty(),
            "the padded vault purpose removed the row",
        );
        assert!(
            !workspace.vault_enrolment_granted(Some(7)),
            "the linked connection lost its grant",
        );
        assert!(
            workspace.vault_enrolment_granted(Some(9)),
            "the revoking connection keeps its own grant",
        );
    }

    /// **A link presented with a stale clear fence inserts nothing.** A
    /// linked revoke moves the fence; a link whose fence was read before that
    /// revoke must not join the connection to an enrolment the clear already
    /// reached, so a later revoke of that enrolment keeps the connection's
    /// grant. A link with the current fence still inserts.
    #[test]
    fn a_link_presented_with_a_stale_clear_fence_inserts_nothing() {
        let (workspace, _dir) = workspace();
        install_unlocked_vault(&workspace);
        let cleared = Uuid::new_v4();
        let target = Uuid::new_v4();
        let fresh = Uuid::new_v4();
        workspace.enrol_biometric(cleared, "phone", "vault", &blob(b"one")).expect("enrol");
        workspace.enrol_biometric(target, "phone", "vault", &blob(b"two")).expect("enrol");
        workspace.enrol_biometric(fresh, "phone", "vault", &blob(b"three")).expect("enrol");

        let stale_fence = workspace.vault_enrol_clear_seq();
        workspace.test_grant_vault_enrolment(7);
        workspace.test_grant_vault_enrolment(8);
        workspace.test_grant_vault_enrolment(9);
        workspace.link_vault_enrolment(Some(8), cleared, stale_fence);
        workspace
            .dispatch(crate::protocol::Command::BiometricRevoke {
                enrolment: cleared,
                purpose: Some("vault".to_owned()),
                initiator: Some(9),
            })
            .expect("the granted revoke lands");
        assert!(
            !workspace.vault_enrolment_granted(Some(8)),
            "precondition: the linked revoke moved the fence and cleared connection 8",
        );

        workspace.link_vault_enrolment(Some(7), target, stale_fence);
        workspace
            .dispatch(crate::protocol::Command::BiometricRevoke {
                enrolment: target,
                purpose: Some("vault".to_owned()),
                initiator: Some(9),
            })
            .expect("the granted revoke lands");
        assert!(
            workspace.vault_enrolment_granted(Some(7)),
            "the stale-fence link inserted nothing, so the later revoke kept connection 7's grant",
        );

        workspace.link_vault_enrolment(Some(7), fresh, workspace.vault_enrol_clear_seq());
        workspace
            .dispatch(crate::protocol::Command::BiometricRevoke {
                enrolment: fresh,
                purpose: Some("vault".to_owned()),
                initiator: Some(9),
            })
            .expect("the granted revoke lands");
        assert!(
            !workspace.vault_enrolment_granted(Some(7)),
            "a link with the current fence inserts and its revoke clears the grant",
        );
    }

    /// **The per-connection link set is capped**: client-supplied ids cannot
    /// grow it without bound, and a link past the cap changes nothing.
    #[test]
    fn the_enrolment_link_set_is_capped() {
        let (workspace, _dir) = workspace();
        install_unlocked_vault(&workspace);
        workspace.test_grant_vault_enrolment(7);
        let ids: Vec<Uuid> = (0..65).map(|_| Uuid::new_v4()).collect();
        let fence = workspace.vault_enrol_clear_seq();
        for id in &ids {
            workspace.link_vault_enrolment(Some(7), *id, fence);
        }
        workspace.enrol_biometric(ids[64], "past cap", "vault", &blob(b"past")).expect("enrol");
        workspace.enrol_biometric(ids[0], "inside cap", "vault", &blob(b"inside")).expect("enrol");

        workspace.test_grant_vault_enrolment(9);
        workspace
            .dispatch(crate::protocol::Command::BiometricRevoke {
                enrolment: ids[64],
                purpose: Some("vault".to_owned()),
                initiator: Some(9),
            })
            .expect("the revoke routes");
        assert!(
            workspace.vault_enrolment_granted(Some(7)),
            "the 65th id was past the cap and linked nothing",
        );

        workspace
            .dispatch(crate::protocol::Command::BiometricRevoke {
                enrolment: ids[0],
                purpose: Some("vault".to_owned()),
                initiator: Some(9),
            })
            .expect("the revoke routes");
        assert!(
            !workspace.vault_enrolment_granted(Some(7)),
            "an id inside the cap still links and its revoke clears the grant",
        );
    }

    /// **A closed connection is granted nothing.** A grant insert checks the
    /// connection is still open, so a detached unlock task cannot write
    /// authority past the connection's end; an open connection is granted at
    /// the live generation only.
    #[test]
    fn a_grant_for_a_closed_connection_is_refused() {
        let (workspace, _dir) = workspace();
        install_unlocked_vault(&workspace);
        let session = workspace.vault.read().clone().expect("the session");
        let generation = session.approval_generation();
        let fence = workspace.vault_enrol.lock().clear_seq;

        workspace.register_vault_connection(7);
        workspace.forget_vault_connection(7);
        workspace.grant_vault_enrolment(7, generation, &session, fence);
        assert!(
            !workspace.test_vault_enrolment_granted(7),
            "a closed connection is granted nothing",
        );
        assert!(!workspace.vault_enrolment_granted(Some(7)));

        workspace.register_vault_connection(8);
        workspace.grant_vault_enrolment(8, generation + 1, &session, fence);
        assert!(
            !workspace.test_vault_enrolment_granted(8),
            "a moved generation is granted nothing",
        );

        workspace.grant_vault_enrolment(8, generation, &session, fence);
        assert!(
            workspace.vault_enrolment_granted(Some(8)),
            "an open connection is granted at the live generation",
        );
    }

    /// **A proof on an old session cannot grant on a rebuilt one.** A grant
    /// is bound to the `VaultSession` instance whose unlock proved it, so a
    /// proof that began before the workspace installed a replacement session
    /// is refused even though the fresh session's generation reads the same.
    #[test]
    fn a_proof_on_an_old_session_cannot_grant_on_a_rebuilt_session() {
        let (workspace, _dir) = workspace();
        let first = crate::vault_host::test_unlocked_vault_session().expect("a session");
        workspace.test_install_vault_session(Arc::clone(&first));
        workspace.register_vault_connection(7);
        let generation = first.approval_generation();
        let fence = workspace.vault_enrol.lock().clear_seq;

        let rebuilt = crate::vault_host::test_unlocked_vault_session().expect("a session");
        workspace.test_install_vault_session(Arc::clone(&rebuilt));

        assert!(
            !workspace.grant_vault_enrolment(7, generation, &first, fence),
            "a proof on the replaced session instance grants nothing",
        );
        assert!(!workspace.test_vault_enrolment_granted(7), "and no raw grant was inserted");
        assert!(
            workspace.grant_vault_enrolment(7, generation, &rebuilt, fence),
            "the installed session's own proof is granted",
        );
        assert!(
            workspace.vault_enrolment_granted(Some(7)),
            "and the grant answers under the live session",
        );
    }

    /// **A fresh grant after a lock observation stands.** The earlier lock
    /// observation clears what came before it; once the session is unlocked
    /// again, the grant a new proof installs answers.
    #[test]
    fn a_fresh_grant_after_a_lock_observation_is_honoured() {
        let (workspace, _dir) = workspace();
        install_unlocked_vault(&workspace);
        let session = workspace.vault.read().clone().expect("the session");
        workspace.test_grant_vault_enrolment(7);
        assert!(workspace.vault_enrolment_granted(Some(7)));

        session.lock();
        assert!(!workspace.vault_enrolment_granted(Some(7)), "the lock observation refuses");
        assert!(!workspace.test_vault_enrolment_granted(7), "and clears the grant");

        forge_tools::vault::session::test_install_unlocked(
            &session,
            forge_tools::vault::crypto::Unlocked {
                user_key: forge_tools::vault::crypto::make_symmetric_key(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: String::new(),
            },
        );
        workspace.test_grant_vault_enrolment(7);
        assert!(
            workspace.vault_enrolment_granted(Some(7)),
            "a fresh grant after the lock observation is not wiped",
        );
    }

    /// **A non-vault purpose keeps its ungated contract.** An `sso` enrol
    /// stores without a grant and does not consume or link one; an `sso`
    /// revoke needs no grant either.
    #[test]
    fn a_non_vault_enrol_is_ungated_and_does_not_spend_a_grant() {
        let (workspace, _dir) = workspace();
        install_unlocked_vault(&workspace);
        let first = Uuid::new_v4();
        workspace
            .dispatch(crate::protocol::Command::BiometricEnrol {
                enrolment: first,
                device: "sso device".to_owned(),
                purpose: "sso".to_owned(),
                blob: blob(b"wrapped"),
                respond: None,
                initiator: Some(7),
            })
            .expect("an sso enrol needs no grant");
        assert_eq!(workspace.biometric_enrolments().expect("read").len(), 1);

        workspace
            .dispatch(crate::protocol::Command::BiometricRevoke {
                enrolment: first,
                purpose: Some("sso".to_owned()),
                initiator: Some(8),
            })
            .expect("an sso revoke needs no grant");
        assert!(workspace.biometric_enrolments().expect("read").is_empty());

        workspace.test_grant_vault_enrolment(7);
        let second = Uuid::new_v4();
        workspace
            .dispatch(crate::protocol::Command::BiometricEnrol {
                enrolment: second,
                device: "sso device".to_owned(),
                purpose: "sso".to_owned(),
                blob: blob(b"wrapped"),
                respond: None,
                initiator: Some(7),
            })
            .expect("an sso enrol lands with a grant held");
        assert!(workspace.test_vault_enrolment_granted(7), "an sso enrol does not spend the grant");

        // Revoking the sso row by a granted connection clears only links to
        // that row: the sso enrol recorded none, so connection 7 keeps its
        // grant.
        workspace.test_grant_vault_enrolment(9);
        workspace
            .dispatch(crate::protocol::Command::BiometricRevoke {
                enrolment: second,
                purpose: Some("sso".to_owned()),
                initiator: Some(9),
            })
            .expect("the sso revoke lands");
        assert!(
            workspace.vault_enrolment_granted(Some(7)),
            "a non-vault enrol links nothing, so its revoke does not clear another connection",
        );
    }

    /// **A grant is bound to the unlock generation it was issued under.** A
    /// session-internal lock (the idle bound, a failure) does not notify the
    /// workspace; when another connection unlocks the session again, the
    /// connection that held the old grant must not regain authority.
    #[tokio::test]
    async fn a_grant_does_not_survive_a_session_lock_and_re_unlock() {
        use forge_tools::vault::VaultConfig;
        use forge_tools::vault::crypto::{Unlocked, derive_master_key, make_symmetric_key};
        use forge_tools::vault::models::Prelogin;
        use forge_tools::vault::session::{
            test_install_unlocked, test_session, test_set_last_used,
        };

        let pre =
            Prelogin { kdf: 0, kdf_iterations: 100_000, kdf_memory: None, kdf_parallelism: None };
        let master_key =
            derive_master_key("open sesame", "vault@example.com", &pre).expect("the master key");
        let (_user_key, wrapped) = master_key.make_user_key().expect("the user key");
        let token = serde_json::json!({
            "access_token": "access",
            "refresh_token": "refresh",
            "Key": wrapped.to_string(),
        })
        .to_string();
        let address = serve_unlock(token).await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, _updates) =
            Workspace::testing_stub_with_config_dir(dir.path().to_path_buf());
        let config = VaultConfig {
            url: format!("http://{address}"),
            email: "vault@example.com".to_owned(),
            idle_minutes: Some(30),
        };
        let session = Arc::new(test_session(&config, None, "test").expect("a session"));
        test_install_unlocked(
            &session,
            Unlocked {
                user_key: make_symmetric_key(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: String::new(),
            },
        );
        *workspace.vault.write() = Some(Arc::clone(&session));
        workspace.test_grant_vault_enrolment(7);
        assert!(workspace.vault_enrolment_granted(Some(7)));

        // The idle bound locks the session under the workspace's feet: no
        // workspace clear runs, only the session's own lock.
        let stale = std::time::SystemTime::now()
            .checked_sub(std::time::Duration::from_secs(31 * 60))
            .expect("the clock is older than the test's span");
        test_set_last_used(&session, stale);
        assert!(session.is_locked(), "the idle bound locked the session");

        // Another connection unlocks the session again.
        session.unlock_with_password("open sesame".to_owned(), None).await.expect("the re-unlock");
        assert!(!session.is_locked(), "the re-unlock opened the session");
        assert!(
            !workspace.vault_enrolment_granted(Some(7)),
            "the grant from before the internal lock is stale after the re-unlock",
        );

        let (sender, mut receiver) = tokio::sync::oneshot::channel();
        workspace
            .dispatch(crate::protocol::Command::VaultEnrolmentMaterial {
                respond: Some(sender),
                initiator: Some(7),
            })
            .expect("the material routes");
        assert!(
            receiver.try_recv().expect("answered").is_none(),
            "the stale grant answers no material",
        );
        let refused = workspace.dispatch(crate::protocol::Command::BiometricEnrol {
            enrolment: Uuid::new_v4(),
            device: "this device".to_owned(),
            purpose: "vault".to_owned(),
            blob: blob(b"wrapped"),
            respond: None,
            initiator: Some(7),
        });
        assert!(refused.is_err(), "the stale grant is refused the vault enrol");
    }

    /// **The idle lock invalidates a grant at use.** A session past its
    /// `idle_minutes` bound answers no material and refuses the vault enrol
    /// on a connection that held a grant, and the observation clears it.
    #[test]
    fn an_idle_lock_invalidates_the_grant_and_refuses_the_material_and_enrol() {
        use forge_tools::vault::VaultConfig;
        use forge_tools::vault::crypto::{Unlocked, make_symmetric_key};
        use forge_tools::vault::session::{
            test_install_unlocked, test_session, test_set_last_used,
        };

        let (workspace, _dir) = workspace();
        let config = VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "vault@example.com".to_owned(),
            idle_minutes: Some(30),
        };
        let session = Arc::new(test_session(&config, None, "test").expect("a session"));
        test_install_unlocked(
            &session,
            Unlocked {
                user_key: make_symmetric_key(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: String::new(),
            },
        );
        workspace.test_install_vault_session(Arc::clone(&session));
        workspace.test_grant_vault_enrolment(7);
        assert!(workspace.test_vault_enrolment_granted(7), "precondition: the grant is held");

        test_set_last_used(
            &session,
            std::time::SystemTime::now()
                .checked_sub(std::time::Duration::from_secs(31 * 60))
                .expect("the clock is older than the test's span"),
        );

        let (sender, mut receiver) = tokio::sync::oneshot::channel();
        workspace
            .dispatch(crate::protocol::Command::VaultEnrolmentMaterial {
                respond: Some(sender),
                initiator: Some(7),
            })
            .expect("the material routes");
        assert!(
            receiver.try_recv().expect("answered").is_none(),
            "a session past the idle bound answers no material",
        );
        assert!(session.is_locked(), "the idle bound locked the session");
        assert!(!workspace.vault_enrolment_granted(Some(7)), "the grant is invalid");
        assert!(!workspace.test_vault_enrolment_granted(7), "and the observation cleared it");

        let refused = workspace.dispatch(crate::protocol::Command::BiometricEnrol {
            enrolment: Uuid::new_v4(),
            device: "this device".to_owned(),
            purpose: "vault".to_owned(),
            blob: blob(b"wrapped"),
            respond: None,
            initiator: Some(7),
        });
        assert!(refused.is_err(), "a locked session refuses the vault enrol");
        assert!(workspace.biometric_enrolments().expect("read").is_empty(), "nothing was stored");
    }

    /// **A wrong-password `VaultUnlock` queued behind a legitimate unlock
    /// answers Refused and grants nothing.** The second call enters while the
    /// first unlock is still out, waits on the unlock gate, and once the
    /// session is open must prove its own password rather than inherit the
    /// first caller's unlock.
    #[tokio::test]
    async fn a_wrong_password_vault_unlock_queued_behind_a_legit_unlock_grants_nothing() {
        use forge_primitives::vault::VaultUnlockOutcome;
        use forge_tools::vault::VaultConfig;
        use forge_tools::vault::crypto::derive_master_key;
        use forge_tools::vault::models::Prelogin;
        use forge_tools::vault::session::test_session;

        let pre =
            Prelogin { kdf: 0, kdf_iterations: 100_000, kdf_memory: None, kdf_parallelism: None };
        let master_key =
            derive_master_key("open sesame", "vault@example.com", &pre).expect("the master key");
        let (_user_key, wrapped) = master_key.make_user_key().expect("the user key");
        let prelogin = serde_json::json!({ "kdf": 0, "kdfIterations": 100_000 }).to_string();
        let token = serde_json::json!({
            "access_token": "access",
            "refresh_token": "refresh",
            "Key": wrapped.to_string(),
        })
        .to_string();
        let sync = r#"{"profile":{},"folders":[],"ciphers":[]}"#.to_owned();
        let server = serve_held(
            vec![
                (200, prelogin),
                (200, token),
                (200, sync),
                (200, serde_json::json!({ "kdf": 0, "kdfIterations": 100_000 }).to_string()),
                (400, r#"{"error":"invalid"}"#.to_owned()),
            ],
            2,
        )
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, _updates) =
            Workspace::testing_stub_with_config_dir(dir.path().to_path_buf());
        let config = VaultConfig {
            url: format!("http://{}", server.address),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session = Arc::new(test_session(&config, None, "test").expect("a session"));
        *workspace.vault.write() = Some(Arc::clone(&session));
        workspace.register_vault_connection(7);
        workspace.register_vault_connection(8);

        let (first_tx, first_rx) = tokio::sync::oneshot::channel();
        workspace.start_vault_unlock(
            Some("open sesame".to_owned()),
            None,
            None,
            Some(first_tx),
            Some(7),
        );
        server.seen.await.expect("the first unlock reached its sync");
        let (second_tx, second_rx) = tokio::sync::oneshot::channel();
        workspace.start_vault_unlock(
            Some("wrong password".to_owned()),
            None,
            None,
            Some(second_tx),
            Some(8),
        );
        wait_for_unlock_waiter(&session).await;
        server.release.send(()).expect("release the held sync answer");
        let first = tokio::time::timeout(std::time::Duration::from_secs(5), first_rx)
            .await
            .expect("answered in time")
            .expect("answered");
        assert!(matches!(first, VaultUnlockOutcome::Unlocked), "{first:?}");
        let second = tokio::time::timeout(std::time::Duration::from_secs(5), second_rx)
            .await
            .expect("answered in time")
            .expect("answered");
        assert!(
            matches!(second, VaultUnlockOutcome::Refused { .. }),
            "the queued wrong password is refused: {second:?}",
        );
        assert!(
            workspace.vault_enrolment_granted(Some(7)),
            "the proved unlock granted its connection"
        );
        assert!(
            !workspace.test_vault_enrolment_granted(8),
            "the queued refused unlock granted nothing",
        );
    }

    /// **Stale released material queued behind a legitimate vault unlock
    /// grants nothing.** Connection 7's password unlock installs a fresh
    /// refresh token; connection 8's queued released proof carries material
    /// from before and is refused rather than inheriting the unlock.
    #[tokio::test]
    async fn stale_released_material_queued_behind_a_vault_unlock_grants_nothing() {
        use forge_primitives::vault::{VaultReleased, VaultUnlockOutcome};
        use forge_tools::vault::VaultConfig;
        use forge_tools::vault::crypto::{derive_master_key, make_symmetric_key};
        use forge_tools::vault::models::Prelogin;
        use forge_tools::vault::session::test_session;

        let pre =
            Prelogin { kdf: 0, kdf_iterations: 100_000, kdf_memory: None, kdf_parallelism: None };
        let master_key =
            derive_master_key("open sesame", "vault@example.com", &pre).expect("the master key");
        let (_user_key, wrapped) = master_key.make_user_key().expect("the user key");
        let prelogin = serde_json::json!({ "kdf": 0, "kdfIterations": 100_000 }).to_string();
        let token = serde_json::json!({
            "access_token": "access",
            "refresh_token": "fresh-refresh",
            "Key": wrapped.to_string(),
        })
        .to_string();
        let sync = r#"{"profile":{},"folders":[],"ciphers":[]}"#.to_owned();
        let server = serve_held(vec![(200, prelogin), (200, token), (200, sync)], 2).await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, _updates) =
            Workspace::testing_stub_with_config_dir(dir.path().to_path_buf());
        let config = VaultConfig {
            url: format!("http://{}", server.address),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session = Arc::new(test_session(&config, None, "test").expect("a session"));
        *workspace.vault.write() = Some(Arc::clone(&session));
        workspace.register_vault_connection(7);
        workspace.register_vault_connection(8);

        let (first_tx, first_rx) = tokio::sync::oneshot::channel();
        workspace.start_vault_unlock(
            Some("open sesame".to_owned()),
            None,
            None,
            Some(first_tx),
            Some(7),
        );
        server.seen.await.expect("the first unlock reached its sync");
        let (second_tx, second_rx) = tokio::sync::oneshot::channel();
        let stale_key = make_symmetric_key();
        workspace.start_vault_unlock(
            None,
            None,
            Some(VaultReleased {
                refresh_token: "stale-refresh".to_owned(),
                user_key: stale_key.to_base64().to_string(),
            }),
            Some(second_tx),
            Some(8),
        );
        wait_for_unlock_waiter(&session).await;
        server.release.send(()).expect("release the held sync answer");
        let first = tokio::time::timeout(std::time::Duration::from_secs(5), first_rx)
            .await
            .expect("answered in time")
            .expect("answered");
        assert!(matches!(first, VaultUnlockOutcome::Unlocked), "{first:?}");
        let second = tokio::time::timeout(std::time::Duration::from_secs(5), second_rx)
            .await
            .expect("answered in time")
            .expect("answered");
        match second {
            VaultUnlockOutcome::Refused { reason } => {
                assert!(reason.contains("refused the device unlock"), "{reason}");
            }
            VaultUnlockOutcome::Unlocked => {
                panic!("the queued stale released proof must be refused: Unlocked");
            }
        }
        assert!(
            workspace.vault_enrolment_granted(Some(7)),
            "the proved unlock granted connection 7",
        );
        assert!(
            !workspace.vault_enrolment_granted(Some(8)),
            "the queued stale released proof granted connection 8 nothing",
        );
        assert!(!workspace.test_vault_enrolment_granted(8), "and inserted no raw grant");
    }

    /// **A linked revoke fences an unlock proof in flight.** Connection 7 is
    /// linked to enrolment E and its password proof is parked on the held
    /// login answer when connection 9 revokes E; when the proof completes it
    /// inserts no grant, while the unrelated connection 10 keeps its own.
    #[tokio::test]
    async fn a_linked_revoke_fences_an_in_flight_unlock_proof() {
        use forge_tools::vault::VaultConfig;
        use forge_tools::vault::crypto::{Unlocked, derive_master_key, make_symmetric_key};
        use forge_tools::vault::models::Prelogin;
        use forge_tools::vault::session::{test_install_unlocked, test_session};

        let pre =
            Prelogin { kdf: 0, kdf_iterations: 100_000, kdf_memory: None, kdf_parallelism: None };
        let master_key =
            derive_master_key("open sesame", "vault@example.com", &pre).expect("the master key");
        let (_user_key, wrapped) = master_key.make_user_key().expect("the user key");
        let prelogin = serde_json::json!({ "kdf": 0, "kdfIterations": 100_000 }).to_string();
        let token = serde_json::json!({
            "access_token": "access",
            "refresh_token": "fresh",
            "Key": wrapped.to_string(),
        })
        .to_string();
        // The already-unlocked session's password verification runs prelogin
        // then login; hold the login answer until the revoke has landed.
        let server = serve_held(vec![(200, prelogin), (200, token)], 1).await;
        let (workspace, _dir) = workspace();
        let config = VaultConfig {
            url: format!("http://{}", server.address),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session = Arc::new(test_session(&config, None, "test").expect("a session"));
        test_install_unlocked(
            &session,
            Unlocked {
                user_key: make_symmetric_key(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: String::new(),
            },
        );
        workspace.test_install_vault_session(Arc::clone(&session));
        let enrolment = Uuid::new_v4();
        workspace.enrol_biometric(enrolment, "phone", "vault", &blob(b"wrapped")).expect("enrol");
        workspace.register_vault_connection(7);
        workspace.register_vault_connection(9);
        workspace.register_vault_connection(10);
        workspace.test_grant_vault_enrolment(7);
        workspace.test_grant_vault_enrolment(9);
        workspace.test_grant_vault_enrolment(10);
        let fence = workspace.vault_enrol_clear_seq();
        workspace.link_vault_enrolment(Some(7), enrolment, fence);

        let (proof_tx, proof_rx) = tokio::sync::oneshot::channel();
        workspace.start_vault_unlock(
            Some("open sesame".to_owned()),
            None,
            None,
            Some(proof_tx),
            Some(7),
        );
        server.seen.await.expect("the proof reaches its held request");

        workspace
            .dispatch(crate::protocol::Command::BiometricRevoke {
                enrolment,
                purpose: Some("vault".to_owned()),
                initiator: Some(9),
            })
            .expect("the granted revoke lands");
        assert!(
            workspace.vault_enrolment_granted(Some(10)),
            "the unrelated connection's grant survives the linked revoke",
        );

        server.release.send(()).expect("release the held login answer");
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(5), proof_rx)
            .await
            .expect("answered in time")
            .expect("answered");
        assert!(
            matches!(outcome, forge_primitives::vault::VaultUnlockOutcome::Unlocked),
            "the proof itself still opens the session: {outcome:?}",
        );
        assert!(
            !workspace.test_vault_enrolment_granted(7),
            "the linked connection holds no grant after the fenced proof completes",
        );
        assert!(
            !workspace.vault_enrolment_granted(Some(7)),
            "and its grant does not answer under the live session",
        );
        assert!(
            workspace.vault_enrolment_granted(Some(10)),
            "the unrelated connection still holds its grant",
        );
    }

    /// **Forgetting a connection drops its grant and its links**: another
    /// connection's revoke no longer reaches a closed connection, and a
    /// reused connection id inherits nothing.
    #[test]
    fn forgetting_a_connection_drops_its_grant_and_links() {
        let (workspace, _dir) = workspace();
        install_unlocked_vault(&workspace);
        let id = Uuid::new_v4();
        workspace.test_grant_vault_enrolment(7);
        let fence = workspace.vault_enrol_clear_seq();
        workspace.link_vault_enrolment(Some(7), id, fence);

        workspace.forget_vault_connection(7);

        assert!(
            !workspace.vault_enrolment_granted(Some(7)),
            "the closed connection holds no grant",
        );
        workspace.test_grant_vault_enrolment(7);
        workspace.test_grant_vault_enrolment(9);
        workspace
            .dispatch(crate::protocol::Command::BiometricRevoke {
                enrolment: id,
                purpose: Some("vault".to_owned()),
                initiator: Some(9),
            })
            .expect("the granted revoke lands");
        assert!(
            workspace.vault_enrolment_granted(Some(7)),
            "the forgotten connection's link was dropped, so the revoke does not clear a new grant on its id",
        );
    }

    /// **A verified password unlock grants the initiating connection only.**
    /// A refused unlock grants nothing.
    #[tokio::test]
    async fn a_verified_password_unlock_grants_the_initiating_connection_only() {
        use forge_primitives::vault::VaultUnlockOutcome;
        use forge_tools::vault::VaultConfig;
        use forge_tools::vault::crypto::derive_master_key;
        use forge_tools::vault::models::Prelogin;
        use forge_tools::vault::session::test_session;

        let pre =
            Prelogin { kdf: 0, kdf_iterations: 100_000, kdf_memory: None, kdf_parallelism: None };
        let master_key =
            derive_master_key("open sesame", "vault@example.com", &pre).expect("the master key");
        let (_user_key, wrapped) = master_key.make_user_key().expect("the user key");
        let token = serde_json::json!({
            "access_token": "access",
            "refresh_token": "refresh",
            "Key": wrapped.to_string(),
        })
        .to_string();
        let address = serve_unlock(token).await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, _updates) =
            Workspace::testing_stub_with_config_dir(dir.path().to_path_buf());
        let config = VaultConfig {
            url: format!("http://{address}"),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session = Arc::new(test_session(&config, None, "test").expect("a session"));
        *workspace.vault.write() = Some(Arc::clone(&session));
        assert!(session.is_locked(), "precondition: the session starts locked");
        workspace.register_vault_connection(7);

        let (sender, receiver) = tokio::sync::oneshot::channel();
        workspace
            .dispatch(crate::protocol::Command::VaultUnlock {
                password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
                respond: Some(sender),
                initiator: Some(7),
            })
            .expect("the command routes");
        let answer = tokio::time::timeout(std::time::Duration::from_secs(5), receiver)
            .await
            .expect("answered in time")
            .expect("answered");
        assert!(matches!(answer, VaultUnlockOutcome::Unlocked), "{answer:?}");
        assert!(
            workspace.vault_enrolment_granted(Some(7)),
            "the verified password unlock grants the initiating connection",
        );
        assert!(!workspace.vault_enrolment_granted(Some(8)), "another connection is not granted");
        assert!(
            !workspace.vault_enrolment_granted(None),
            "a command with no connection is never granted",
        );
    }

    fn enrolment_purposes(enrolment: &BiometricEnrolment) -> Vec<String> {
        enrolment.purposes.iter().map(|held| held.purpose.clone()).collect()
    }
}
