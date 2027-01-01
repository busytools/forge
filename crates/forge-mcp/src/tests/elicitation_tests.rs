//! Ported unit tests for `elicitation.rs`: permission display fields, URL
//! elicitation parsing and sanitization, the roots list, completion rows and
//! the installed elicitation context's completion behavior.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::call::AbortEntry;
use crate::elicitation::{
    ELICITATION_URL_TOO_LONG, ELICITATION_URL_TOO_LONG_SHORT, ElicitationAbort, ElicitationContext,
    URL_ELICITATION_REQUIRED, control_declined_message, control_required_message,
    elicitation_complete, elicitation_complete_row, elicitation_reply, format_elicitation_urls,
    hold_elicitation_complete, hold_streamed_elicitation_completion, install_elicitation_context,
    note_turn_recording, permission_display_fields, push_root, roots_list, roots_list_for,
    sanitize_elicitation_url, set_workspace_roots, take_pending_elicitation_completions,
    take_streamed_elicitation_completions, url_elicitation_declined, url_elicitation_dialog,
    url_elicitations,
};
use crate::host::{AskCanceller, HookEvent, LiveSession, LiveSessionCell};
use crate::transport::stdio::ToolCallError;

use super::it_support::{install_withdraw_context, wait_until};
use super::{
    RecordingControlChannel, TempDir, TestHost, control_error, control_success,
    hook_run_elicitation,
};

#[test]
fn permission_display_fields_follow_the_reference_qf() {
    assert_eq!(
        permission_display_fields(&json!({"_meta": {"anthropic/permissionDisplay": {
            "title": "Choose name",
            "displayName": "Your name",
            "description": "Pick how you are shown",
        }}})),
        vec![
            ("title", "Choose name".to_owned()),
            ("display_name", "Your name".to_owned()),
            ("description", "Pick how you are shown".to_owned()),
        ]
    );
    assert_eq!(
        permission_display_fields(&json!({"_meta": {"anthropic/permissionDisplay": {
            "title": "Title only",
            "displayName": 7,
            "description": null,
            "extra": "dropped",
        }}})),
        vec![("title", "Title only".to_owned())]
    );
    assert_eq!(
        permission_display_fields(&json!({"_meta": {"anthropic/permissionDisplay": {
            "title": "",
            "displayName": "",
            "description": "",
        }}})),
        vec![
            ("title", String::new()),
            ("display_name", String::new()),
            ("description", String::new()),
        ]
    );
    for params in [
        json!({"_meta": {"anthropic/permissionDisplay": "plain string"}}),
        json!({}),
        json!({"_meta": {"anthropic/other": {"title": "Ignored"}}}),
    ] {
        assert!(permission_display_fields(&params).is_empty(), "{params}");
    }
}

#[test]
fn sanitize_elicitation_url_strips_invisible_glyphs_and_bounds_length() {
    assert_eq!(
        sanitize_elicitation_url("https://example.test/auth"),
        Some("https://example.test/auth".to_owned())
    );
    assert_eq!(
        sanitize_elicitation_url("https://ex\u{200b}ample.test/\u{feff}auth"),
        Some("https://example.test/auth".to_owned())
    );
    let max_codepoints = "a".repeat(8192);
    assert_eq!(sanitize_elicitation_url(&max_codepoints), Some(max_codepoints.clone()));
    let too_many_codepoints = "a".repeat(8193);
    assert_eq!(sanitize_elicitation_url(&too_many_codepoints), None);
    let over_utf16 = "\u{1F600}".repeat(8193);
    assert_eq!(sanitize_elicitation_url(&over_utf16), None);
    let invisibles = format!("https://example.test/{}", "\u{200b}".repeat(9000));
    assert_eq!(sanitize_elicitation_url(&invisibles), Some("https://example.test/".to_owned()));
}

#[test]
fn format_elicitation_urls_truncates_and_pluralizes() {
    assert_eq!(format_elicitation_urls(&[]), "");
    assert_eq!(format_elicitation_urls(&["https://a.test".to_owned()]), "https://a.test");
    assert_eq!(
        format_elicitation_urls(&["https://a.test".to_owned(), "https://b.test".to_owned()]),
        "https://a.test, https://b.test"
    );
    let long = format!("https://example.test/{}", "a".repeat(17_000));
    assert_eq!(
        format_elicitation_urls(&[
            long.clone(),
            "https://b.test".to_owned(),
            "https://c.test".to_owned(),
            "https://d.test".to_owned(),
        ]),
        format!(
            "{ELICITATION_URL_TOO_LONG_SHORT}, https://b.test, https://c.test \u{2026}and 1 more \u{2014} re-run in the terminal to see all"
        )
    );
    assert_eq!(
        format_elicitation_urls(&[
            "https://a.test".to_owned(),
            "https://b.test".to_owned(),
            "https://c.test".to_owned(),
            "https://d.test".to_owned(),
            "https://e.test".to_owned(),
        ]),
        "https://a.test, https://b.test, https://c.test \u{2026}and 2 more \u{2014} re-run in the terminal to see all"
    );
}

#[tokio::test]
async fn url_elicitations_keeps_only_entries_matching_the_url_params_schema() {
    let error = ToolCallError {
        message: "URL elicitation required".to_owned(),
        code: Some(URL_ELICITATION_REQUIRED),
        data: Some(json!({
            "elicitations": [
                {
                    "mode": "url",
                    "message": "Open the first link",
                    "elicitationId": "el-1",
                    "url": "https://example.test/auth",
                    "extra": "ignored",
                    "_meta": {
                        "anthropic/permissionDisplay": {
                            "title": "Authorize example",
                            "displayName": "Example",
                            "description": "Sign in to continue",
                        },
                    },
                },
                {
                    "mode": "form",
                    "message": "Wrong mode",
                    "elicitationId": "el-2",
                    "url": "https://example.test/form",
                },
                {
                    "mode": "url",
                    "message": 7,
                    "elicitationId": "el-3",
                    "url": "https://example.test/bad-message",
                },
                {
                    "mode": "url",
                    "message": "Missing id",
                    "url": "https://example.test/missing-id",
                },
                {
                    "mode": "url",
                    "message": "Bad url",
                    "elicitationId": "el-4",
                    "url": "not a url",
                },
                "not an object",
                {
                    "mode": "url",
                    "message": "Open the second link",
                    "elicitationId": "el-5",
                    "url": "https://example.test/second",
                },
            ]
        })),
        aborted: false,
        timeout: false,
    };
    let parsed = url_elicitations(&error);
    assert_eq!(parsed.len(), 2, "only the schema-valid url entries survive");
    let channel = RecordingControlChannel::new().with_ask_answer(control_success(json!({
        "action": "accept",
        "content": {"name": "Ved"},
    })));
    let test = TestHost::new().recording_control(channel.clone());
    let host = test.host();
    let (action, content) = url_elicitation_dialog(&host, "srv", &parsed[0]).await;
    assert_eq!(action, "accept");
    assert_eq!(content, Some(json!({"name": "Ved"})));
    let asks = channel.asks();
    assert_eq!(asks.len(), 1);
    assert_eq!(asks[0]["subtype"], json!("elicitation"));
    assert_eq!(asks[0]["mode"], json!("url"));
    assert_eq!(asks[0]["mcp_server_name"], json!("srv"));
    assert_eq!(asks[0]["message"], json!("Open the first link"));
    assert_eq!(asks[0]["elicitation_id"], json!("el-1"));
    assert_eq!(asks[0]["url"], json!("https://example.test/auth"));
    assert_eq!(asks[0]["title"], json!("Authorize example"));
    assert_eq!(asks[0]["display_name"], json!("Example"));
    assert_eq!(asks[0]["description"], json!("Sign in to continue"));
    assert_eq!(
        url_elicitations(&ToolCallError {
            message: "x".to_owned(),
            code: Some(URL_ELICITATION_REQUIRED),
            data: Some(json!({"elicitations": "not an array"})),
            aborted: false,
            timeout: false,
        })
        .len(),
        0
    );
}

#[test]
fn control_url_elicitation_errors_match_the_reference() {
    let sentence = "URL elicitation was canceled by the user. The tool \"echo\" could not complete because it requires the user to open a URL.";
    let declined = |url: &str| {
        json!({
            "content": sentence,
            "urlElicitationDeclined": {"url": url},
            "isError": true,
        })
    };
    let elicitation = |url: &str| {
        json!({
            "mode": "url",
            "message": "Open the link",
            "elicitationId": "el-1",
            "url": url,
        })
    };
    let thrown = |elicitations: Value| ToolCallError {
        message: "URL elicitation required".to_owned(),
        code: Some(URL_ELICITATION_REQUIRED),
        data: Some(json!({"elicitations": elicitations})),
        aborted: false,
        timeout: false,
    };
    let long_url = format!("https://example.test/{}", "a".repeat(17_000));
    let cases: Vec<(&str, String, String)> = vec![
        (
            "declined with a normal URL",
            control_declined_message(&declined("https://example.test/auth")),
            format!(
                "URL elicitation required (open URL, then retry mcp_call): https://example.test/auth \u{2014} {sentence}"
            ),
        ),
        (
            "declined with an over-long URL",
            control_declined_message(&declined(&long_url)),
            format!(
                "URL elicitation required (open URL, then retry mcp_call): {ELICITATION_URL_TOO_LONG} \u{2014} {sentence}"
            ),
        ),
        (
            "thrown -32042 with no valid URL",
            control_required_message(&thrown(json!([]))),
            "URL elicitation required (no URL in error data): URL elicitation required".to_owned(),
        ),
        (
            "thrown -32042 with a valid URL",
            control_required_message(&thrown(json!([elicitation("https://example.test/auth")]))),
            "URL elicitation required (open URL, then retry mcp_call): https://example.test/auth \u{2014} URL elicitation required".to_owned(),
        ),
        (
            "thrown -32042 with more than three URLs",
            control_required_message(&thrown(json!([
                elicitation(&long_url),
                elicitation("https://example.test/two"),
                elicitation("https://example.test/three"),
                elicitation("https://example.test/four"),
            ]))),
            "URL elicitation required (open URL, then retry mcp_call): [elicitation URL too long to relay], https://example.test/two, https://example.test/three \u{2026}and 1 more \u{2014} re-run in the terminal to see all \u{2014} URL elicitation required".to_owned(),
        ),
    ];
    for (label, actual, expected) in cases {
        assert_eq!(actual, expected, "{label}");
    }
}

#[tokio::test]
async fn url_elicitation_dialog_returns_cancel_without_a_channel_or_answer() {
    let elicitation = {
        let error = ToolCallError {
            message: "URL elicitation required".to_owned(),
            code: Some(URL_ELICITATION_REQUIRED),
            data: Some(json!({"elicitations": [{
                "mode": "url",
                "message": "Open",
                "elicitationId": "el-1",
                "url": "https://example.test/auth",
            }]})),
            aborted: false,
            timeout: false,
        };
        let mut parsed = url_elicitations(&error);
        parsed.remove(0)
    };
    let test = TestHost::new();
    let host = test.host();
    assert_eq!(
        url_elicitation_dialog(&host, "srv", &elicitation).await,
        ("cancel".to_owned(), None)
    );

    let channel = RecordingControlChannel::new().with_ask_no_answer();
    let test = TestHost::new().recording_control(channel.clone());
    let host = test.host();
    assert_eq!(
        url_elicitation_dialog(&host, "srv", &elicitation).await,
        ("cancel".to_owned(), None)
    );
    assert_eq!(channel.asks().len(), 1);

    let channel = RecordingControlChannel::new().with_ask_answer(control_success(json!({})));
    let test = TestHost::new().recording_control(channel);
    let host = test.host();
    assert_eq!(
        url_elicitation_dialog(&host, "srv", &elicitation).await,
        ("cancel".to_owned(), None)
    );

    let channel = RecordingControlChannel::new().with_ask_answer(control_error("boom"));
    let test = TestHost::new().recording_control(channel);
    let host = test.host();
    assert_eq!(
        url_elicitation_dialog(&host, "srv", &elicitation).await,
        ("cancel".to_owned(), None)
    );
}

#[test]
fn url_elicitation_declined_builds_the_reference_wrapper() {
    assert_eq!(
        url_elicitation_declined("echo", "the user", "decline", "https://example.test/auth"),
        json!({
            "content": "URL elicitation was declined by the user. The tool \"echo\" could not complete because it requires the user to open a URL.",
            "urlElicitationDeclined": {"url": "https://example.test/auth"},
            "isError": true,
        })
    );
    assert_eq!(
        url_elicitation_declined("echo", "a hook", "cancel", "https://example.test/auth")["content"],
        json!(
            "URL elicitation was canceled by a hook. The tool \"echo\" could not complete because it requires the user to open a URL."
        )
    );
    assert_eq!(
        url_elicitation_declined("echo", "the user", "accept", "https://example.test/auth")["content"],
        json!(
            "URL elicitation was accepted by the user. The tool \"echo\" could not complete because it requires the user to open a URL."
        )
    );
}

#[test]
fn roots_list_reports_the_installed_cwd_and_additional_roots() {
    let moved = TempDir::new("roots-moved");
    let extra = TempDir::new("roots-extra");
    let test = TestHost::new().installed_cwd(moved.path());
    let host = test.host();
    let cleared = roots_list_for(&host, None);
    assert_eq!(cleared, json!({"roots": []}));
    assert_eq!(
        roots_list_for(&host, Some(Path::new("/nonexistent/a"))),
        json!({"roots": [{"uri": crate::support::file_uri(Path::new("/nonexistent/a"))}]})
    );

    set_workspace_roots(&host, std::slice::from_ref(&extra.path().to_path_buf()));
    let with_absolute = roots_list_for(&host, Some(moved.path()));
    let without_cwd = roots_list_for(&host, None);
    set_workspace_roots(&host, &[PathBuf::from("sub")]);
    let with_relative = roots_list_for(&host, Some(moved.path()));
    set_workspace_roots(&host, &[]);

    assert_eq!(
        with_absolute,
        json!({"roots": [
            {"uri": crate::support::file_uri(moved.path())},
            {"uri": crate::support::file_uri(extra.path())},
        ]})
    );
    assert_eq!(without_cwd, json!({"roots": [{"uri": crate::support::file_uri(extra.path())}]}));
    assert_eq!(
        with_relative,
        json!({"roots": [
            {"uri": crate::support::file_uri(moved.path())},
            {"uri": crate::support::file_uri(&moved.path().join("sub"))},
        ]})
    );
    assert_eq!(
        roots_list(&host),
        json!({"roots": [{"uri": crate::support::file_uri(moved.path())}]})
    );
}

#[test]
fn push_root_deduplicates_by_uri() {
    let mut roots = Vec::new();
    let mut seen = std::collections::HashSet::new();
    push_root(&mut roots, &mut seen, Path::new("/work"));
    push_root(&mut roots, &mut seen, Path::new("/work"));
    push_root(&mut roots, &mut seen, Path::new("/other"));
    assert_eq!(roots.len(), 2);
    assert_eq!(roots[0]["uri"], json!(crate::support::file_uri(Path::new("/work"))));
    assert_eq!(roots[1]["uri"], json!(crate::support::file_uri(Path::new("/other"))));
}

#[tokio::test]
async fn a_late_elicitation_answer_wins_over_the_abort_wake() {
    let channel = RecordingControlChannel::new().with_ask_pending();
    let test = TestHost::new().recording_control(channel.clone());
    let host = install_withdraw_context(&test);
    let settle = AbortEntry::new();
    let handler = AbortEntry::new();
    let task_host = host.clone();
    let task_settle = Arc::clone(&settle);
    let task_handler = Arc::clone(&handler);
    let task = tokio::spawn(async move {
        let params = json!({"message": "Q?", "requestedSchema": {"type": "object"}});
        elicitation_reply(
            &task_host,
            "srv",
            &params,
            Some(ElicitationAbort::new(Some(task_settle), task_handler)),
        )
        .await
    });
    wait_until("the elicitation ask opens", || channel.asks().len() == 1).await;
    channel
        .answer_pending(control_success(json!({"action": "accept", "content": {"name": "Ved"}})));
    settle.abort();
    handler.abort();
    let reply = task.await.expect("the reply task completes");
    assert_eq!(
        reply,
        Ok(json!({"action": "accept", "content": {"name": "Ved"}})),
        "the answer resolved before the abort wake, so the re-check adopts it"
    );
    assert_eq!(channel.cancel_count(), 0, "the answered ask never records a cancel");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_aborted_dialog_waits_for_the_host_withdrawal() {
    let channel = RecordingControlChannel::new().with_ask_pending();
    let gate = channel.with_cancel_gate();
    let test = TestHost::new().recording_control(channel.clone());
    let host = install_withdraw_context(&test);
    let settle = AbortEntry::new();
    let handler = AbortEntry::new();
    let task_host = host.clone();
    let task_settle = Arc::clone(&settle);
    let task_handler = Arc::clone(&handler);
    let task = tokio::spawn(async move {
        let params = json!({"message": "Q?", "requestedSchema": {"type": "object"}});
        elicitation_reply(
            &task_host,
            "srv",
            &params,
            Some(ElicitationAbort::new(Some(task_settle), task_handler)),
        )
        .await
    });
    wait_until("the handler waits on the pending ask", || channel.waiting_on_ask()).await;
    let abort_settle = Arc::clone(&settle);
    let abort = std::thread::spawn(move || abort_settle.abort());
    gate.wait_entered().await;
    // The negative is one-sided: while the host canceller is held the reply
    // cannot finish, and without `withdraw_now` it finishes as soon as its
    // task is polled. Yield over a bounded window well above a worker wake.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(100);
    while tokio::time::Instant::now() < deadline {
        assert!(
            !task.is_finished(),
            "the aborted dialog's reply waits for the host withdrawal to finish"
        );
        tokio::task::yield_now().await;
    }
    gate.release();
    abort.join().expect("the aborting thread returns");
    let reply = task.await.expect("the reply task completes");
    assert_eq!(reply, Ok(json!({"action": "cancel"})));
    assert_eq!(gate.calls(), 1, "the host canceller runs once");
    assert_eq!(channel.cancel_count(), 1, "the ask is cancelled once");
}

#[tokio::test]
async fn a_pre_aborted_latch_discards_an_immediate_hook_accept() {
    let channel = RecordingControlChannel::new().with_ask_pending();
    let test = TestHost::new().recording_control(channel.clone()).hook_event(
        HookEvent::Elicitation,
        vec![hook_run_elicitation("accept", Some(json!({"name": "Hook"})))],
    );
    let host = install_withdraw_context(&test);
    let handler = AbortEntry::new();
    handler.abort();
    let abort = ElicitationAbort::new(Some(AbortEntry::new()), Arc::clone(&handler));
    let params = json!({"message": "Q?", "requestedSchema": {"type": "object"}});
    let reply = elicitation_reply(&host, "srv", &params, Some(abort)).await;
    assert_eq!(
        reply,
        Ok(json!({"action": "cancel"})),
        "the pre-aborted latch discards the hook's accept"
    );
    assert!(channel.asks().is_empty(), "no dialog ask opens");
    assert!(
        !test.hook_runs().iter().any(|run| run.event == HookEvent::ElicitationResult),
        "no ElicitationResult hook runs for the discarded answer"
    );
}

#[test]
fn a_second_abort_waits_for_the_first_withdrawal_to_finish() {
    use std::sync::Condvar;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct GateState {
        released: bool,
        calls: usize,
    }

    struct Gate {
        state: Mutex<GateState>,
        released: Condvar,
    }

    struct BlockingCanceller {
        entered: std::sync::mpsc::Sender<()>,
        gate: Arc<Gate>,
    }

    impl AskCanceller for BlockingCanceller {
        fn cancel(&self) {
            let mut state =
                self.gate.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            state.calls += 1;
            let _ = self.entered.send(());
            while !state.released {
                state = self
                    .gate
                    .released
                    .wait(state)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
        }
    }

    let settle = AbortEntry::new();
    let handler = AbortEntry::new();
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let gate = Arc::new(Gate {
        state: Mutex::new(GateState { released: false, calls: 0 }),
        released: Condvar::new(),
    });
    let canceller: Arc<dyn AskCanceller> =
        Arc::new(BlockingCanceller { entered: entered_tx, gate: Arc::clone(&gate) });
    let abort = ElicitationAbort::new(Some(Arc::clone(&settle)), Arc::clone(&handler));
    abort.attach(canceller);

    let first_settle = Arc::clone(&settle);
    let first = std::thread::spawn(move || first_settle.abort());
    entered_rx.recv().expect("the first withdrawal starts");

    let (second_entered_tx, second_entered_rx) = std::sync::mpsc::channel();
    let second_handler = Arc::clone(&handler);
    let second_done = Arc::new(AtomicBool::new(false));
    let second_flag = Arc::clone(&second_done);
    let second = std::thread::spawn(move || {
        let _ = second_entered_tx.send(());
        second_handler.abort();
        second_flag.store(true, Ordering::SeqCst);
    });
    second_entered_rx.recv().expect("the second abort is about to fire");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !handler.is_aborted() {
        assert!(std::time::Instant::now() < deadline, "the second latch fires");
        std::thread::yield_now();
    }
    // The negative is one-sided: under the fix the losing latch blocks on the
    // held withdrawal, while a losing-latch return would finish at once.
    for _ in 0..4000 {
        assert!(
            !second_done.load(Ordering::SeqCst),
            "the second abort waits on the first withdrawal"
        );
        std::thread::yield_now();
    }
    {
        let mut state = gate.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        state.released = true;
        gate.released.notify_all();
    }
    first.join().expect("the first abort returns");
    second.join().expect("the second abort returns");
    let calls = gate.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner).calls;
    assert_eq!(calls, 1, "the host canceller runs once");
}

#[test]
fn elicitation_complete_row_carries_the_reference_fields() {
    let row = elicitation_complete_row("srv", &json!({"elicitationId": "el-1"}), "sess-1");
    assert_eq!(row["type"], json!("system"));
    assert_eq!(row["subtype"], json!("elicitation_complete"));
    assert_eq!(row["mcp_server_name"], json!("srv"));
    assert_eq!(row["elicitation_id"], json!("el-1"));
    assert_eq!(row["session_id"], json!("sess-1"));
    assert!(row["uuid"].as_str().is_some_and(|uuid| !uuid.is_empty()));
    let missing = elicitation_complete_row("srv", &json!({}), "sess-1");
    assert_eq!(missing["elicitation_id"], Value::Null);
}

#[test]
fn held_elicitation_completions_drain_and_cap() {
    let test = TestHost::new();
    let host = test.host();
    elicitation_complete(&host, "srv", &json!({"elicitationId": "held"}));
    let pending = take_pending_elicitation_completions(&host);
    assert_eq!(pending, vec![("srv".to_owned(), json!({"elicitationId": "held"}))]);
    assert!(take_pending_elicitation_completions(&host).is_empty());

    for index in 0..260 {
        hold_elicitation_complete(&host, "srv", &json!({"index": index}));
    }
    assert_eq!(take_pending_elicitation_completions(&host).len(), 256);

    hold_streamed_elicitation_completion(&host, json!({"row": 1}));
    hold_streamed_elicitation_completion(&host, json!({"row": 2}));
    assert_eq!(
        take_streamed_elicitation_completions(&host),
        vec![json!({"row": 1}), json!({"row": 2})]
    );
    assert!(take_streamed_elicitation_completions(&host).is_empty());
}

/// Two hosts in one process keep their elicitation state apart: a
/// completion held on one, or a turn recorded on one, is invisible to the
/// other.
#[test]
fn elicitation_state_is_per_host() {
    let first = TestHost::new().host();
    let channel = RecordingControlChannel::new();
    let second_test = TestHost::new().recording_control(channel.clone());
    let second = second_test.host();
    install_elicitation_context(ElicitationContext {
        host: second.clone(),
        live_session: Arc::new(Mutex::new(LiveSession::new("sess-2", "/tmp/t2.jsonl"))),
        live_cwd: Arc::new(Mutex::new(PathBuf::from("/tmp"))),
        prompt_id: Arc::new(Mutex::new(String::new())),
    });
    hold_elicitation_complete(&first, "srv", &json!({"elicitationId": "a"}));
    set_workspace_roots(&first, &[PathBuf::from("/a")]);
    note_turn_recording(&first);
    assert_eq!(take_pending_elicitation_completions(&second), Vec::new());
    assert!(roots_list(&second)["roots"].as_array().is_some_and(Vec::is_empty));
    elicitation_complete(&second, "srv", &json!({"elicitationId": "b"}));
    assert!(channel.emitted().is_empty(), "the first host's turn flag does not reach the second");
    assert_eq!(take_pending_elicitation_completions(&second).len(), 1);
    assert_eq!(take_pending_elicitation_completions(&first).len(), 1);
}

#[test]
fn turn_recording_and_bridge_without_a_context_hold_the_completion() {
    let channel = RecordingControlChannel::new();
    let test = TestHost::new().recording_control(channel.clone());
    let host = test.host();
    note_turn_recording(&host);
    let params = json!({"elicitationId": "held-no-context"});
    elicitation_complete(&host, "srv", &params);
    assert!(channel.emitted().is_empty(), "no context means no row to stream yet");
    assert_eq!(take_pending_elicitation_completions(&host), vec![("srv".to_owned(), params)]);
}

#[test]
fn installed_context_streams_the_elicitation_complete_row() {
    let channel = RecordingControlChannel::new();
    let test = TestHost::new().recording_control(channel.clone());
    let host = test.host();
    install_elicitation_context(ElicitationContext {
        host: host.clone(),
        live_session: {
            let session: LiveSessionCell =
                Arc::new(Mutex::new(LiveSession::new("sess-1", "/tmp/t.jsonl")));
            session
        },
        live_cwd: Arc::new(Mutex::new(PathBuf::from("/tmp"))),
        prompt_id: Arc::new(Mutex::new(String::new())),
    });
    note_turn_recording(&host);
    let params = json!({"elicitationId": "el-9", "extra": 1});
    channel.with_emit_accepted(false);
    elicitation_complete(&host, "srv", &params);
    assert_eq!(channel.emitted().len(), 1);
    assert!(take_streamed_elicitation_completions(&host).is_empty());
    channel.with_emit_accepted(true);
    elicitation_complete(&host, "srv", &params);
    let emitted = channel.emitted();
    assert_eq!(emitted.len(), 2);
    let row = &emitted[1];
    assert_eq!(row["type"], json!("system"));
    assert_eq!(row["subtype"], json!("elicitation_complete"));
    assert_eq!(row["mcp_server_name"], json!("srv"));
    assert_eq!(row["elicitation_id"], json!("el-9"));
    assert_eq!(row["session_id"], json!("sess-1"));
    assert_eq!(take_streamed_elicitation_completions(&host), vec![row.clone()]);
    assert!(take_pending_elicitation_completions(&host).is_empty());
}
