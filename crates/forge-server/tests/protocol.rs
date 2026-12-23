//! The protocol client, driven against a server this test starts.
//!
//! The binary is run as a subprocess rather than called as a library, because
//! the binary IS the instrument: a test that reached its logic another way
//! would leave the thing a person actually runs unexercised.

// An integration test is a crate of its own, so clippy's test exemption does
// not reach it: the denied lints fire on a file that is entirely test code.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::sync::{Arc, Mutex};

use forge_primitives::tasks::{Task, TaskId, TaskStatus};
use forge_server::live::Live;
use forge_server::testing::Fleet;
use forge_server::transport::serve;
use forge_server::transport::{Heartbeat, TransportState};
use forge_server::work::WorkCache;
use serde_json::Value;

/// A server over a fixture fleet with something in it, and the URL to reach
/// it.
///
/// Seeded rather than empty, because the walk exists to prove the socket
/// carries REAL VALUES: a walk against a quiet fleet reports null everywhere
/// and reads exactly as green.
async fn a_server() -> (String, Fleet) {
    let fleet = Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
    fleet.start("TestOrg", "proj").expect("the project starts");
    fleet.seed_task(Task {
        id: TaskId::from("t-1"),
        project_name: "proj".to_owned(),
        subject: "a task the home's row counts".to_owned(),
        active_form: Some("counting a task".to_owned()),
        detail: None,
        status: TaskStatus::InProgress,
        kind: forge_primitives::tasks::TaskKind::Finite,
        owner: None,
        parent: None,
        waiting_on: None,
        request: None,
        estimate: Some(forge_primitives::tasks::Estimate { words: "1d".to_owned(), secs: 86_400 }),
        cadence: None,
        rank: None,
        verify: None,
        attested: None,
        reserved: None,
        links: vec![forge_primitives::tasks::TaskLink {
            kind: forge_primitives::tasks::LinkKind::Path,
            label: None,
            target: "crates/forge-server".to_owned(),
            state: None,
            last_check: None,
            added_at: std::time::SystemTime::UNIX_EPOCH,
        }],
        evidence: None,
        version: 0,
        archived_at: None,
        created_at: std::time::SystemTime::UNIX_EPOCH,
        updated_at: std::time::SystemTime::UNIX_EPOCH,
    });

    let url = serve_over(&fleet).await;
    (url, fleet)
}

/// A server over `fleet`'s own surface, and the URL to reach it.
async fn serve_over(fleet: &Fleet) -> String {
    let state = Arc::new(TransportState {
        surface: fleet.surface(),
        work: Arc::new(WorkCache::new()),
        conversations: Arc::new(forge_server::transport::conversation::Conversations::new()),
        conversation_reads: Arc::new(
            forge_server::transport::conversation::ConversationReadCache::new(fleet.workspace()),
        ),
        uploads: Arc::new(forge_server::transport::upload::Uploads::new(Err(
            "no uploads in this test".to_owned(),
        ))),
        live: Mutex::new(Live::new()),
        settings: forge_server::transport::settings_channel(),
        browser_host: None,
        branch_scans: Arc::new(forge_server::transport::wire::BranchScanCache::new()),
        heartbeat: Heartbeat::default(),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let updates = state.surface.subscribe_mirror();
    tokio::spawn(async move {
        let _ = serve(state, listener, updates).await;
    });
    format!("ws://{addr}/socket")
}

/// The client's transcript: every message the server said, in order.
async fn walk(script: &str, url: &str) -> Vec<Value> {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("walk.txt");
    std::fs::write(&path, script).expect("write the script");

    let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_forge-protocol-client"))
        .arg("--url")
        .arg(url)
        .arg("--script")
        .arg(&path)
        .arg("--seconds")
        .arg("3")
        .output()
        .await
        .expect("the client runs");
    assert!(
        output.status.success(),
        "the client exited cleanly: {}",
        String::from_utf8_lossy(&output.stderr),
    );

    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).expect("one message per line"))
        .collect()
}

fn of_kind<'a>(transcript: &'a [Value], kind: &str) -> Vec<&'a Value> {
    transcript
        .iter()
        .filter(|message| message.get("kind").and_then(Value::as_str) == Some(kind))
        .collect()
}

/// The walk the plan asks for: subscribe to the home and to a seat, and hear
/// a snapshot for each.
///
/// **The seat's attach re-sends the home only when it spent a mark**, and this
/// fleet carries none - so the walk sees the two reads and no third. Both
/// halves of that are pinned where the marks are, in `transport.rs`.
#[tokio::test]
async fn the_protocol_client_walks_the_whole_protocol() {
    let (url, _fleet) = a_server().await;
    let transcript =
        walk("subscribe home\nsubscribe session TestOrg/proj/orchestrator\n", &url).await;

    let snapshots = of_kind(&transcript, "snapshot");
    assert_eq!(
        snapshots.len(),
        2,
        "one snapshot per subscribe, and no home for an attach that spent nothing: {transcript:?}",
    );
    // The order is the contract: what was asked for, then the seat's own read.
    assert_eq!(
        snapshots[0]["subject"],
        Value::String("home".to_owned()),
        "the home answers first: {transcript:?}",
    );
    assert!(
        snapshots[1]["subject"].get("session").is_some(),
        "then the seat's own read: {transcript:?}",
    );
}

/// The models page's read: a subscription answered with the page's whole
/// view - the models in use and the speaking status, and nothing the
/// lifecycle removal took off the wire.
#[tokio::test]
async fn the_models_subject_answers_the_pages_read() {
    let (url, _fleet) = a_server().await;
    let transcript = walk("subscribe dictate_models\n", &url).await;

    let snapshot = of_kind(&transcript, "snapshot")
        .into_iter()
        .find(|message| message["subject"] == Value::String("dictate_models".to_owned()))
        .expect("the models subscription is answered with its snapshot");
    let data = &snapshot["data"];

    assert_eq!(data["enabled"], Value::Bool(true), "the fixture fleet runs dictation");
    assert_eq!(
        data["in_use"].as_array().map(Vec::len),
        Some(2),
        "both pinned models cross with the read: {data}",
    );
    assert_eq!(
        data["speaking"]["enabled"],
        Value::Bool(false),
        "the fixture fleet runs with [tts] off, and the reading still carries the speaking half: \
         {data}",
    );
    let mut keys: Vec<&str> =
        data.as_object().expect("an object").keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        ["enabled", "in_use", "models_dir", "speaking"],
        "the read carries only the trimmed status fields: {data}",
    );
}

/// The five fields Task 8b added, asserted as VALUES rather than as keys.
///
/// **The wire fixtures pin shape and normalise anything that moves** - paths,
/// and the build stamp, which carries the commit - so this walk is the only
/// place a real value can appear. A key that exists and is null would satisfy
/// a presence check and leave a client drawing a blank cell.
#[tokio::test]
async fn the_homes_glance_and_the_boards_rows_arrive_with_real_values() {
    let (url, _fleet) = a_server().await;
    let transcript = walk("subscribe home\n", &url).await;
    let home = of_kind(&transcript, "snapshot")
        .into_iter()
        .find(|message| message["subject"] == Value::String("home".to_owned()))
        .expect("the home snapshot");
    let row = &home["data"]["projects"][0];

    assert!(
        row["work"]["gate"].is_string(),
        "the row's working tree says something about itself: {}",
        row["work"],
    );
    assert!(
        home["data"]["fleet"].as_array().is_some_and(|fleet| !fleet.is_empty()),
        "the fleet glance crosses beside the projects: {}",
        home["data"]["fleet"],
    );
    assert!(row["would_bind"].is_boolean(), "the row says whether a spawn would bind: {row}");
    assert!(
        home["data"]["forge_version"].as_str().is_some_and(|version| !version.is_empty()),
        "the header carries the forge build that answered: {}",
        home["data"]["forge_version"],
    );
    assert!(
        home["data"]["dictate"]["enabled"].is_boolean(),
        "and dictate says whether it is on, rather than leaving it to be inferred: {}",
        home["data"]["dictate"],
    );

    // The board's own read (#2517): the rows the home used to carry, for the
    // project the subscription names (#3384).
    let board_transcript = walk("subscribe board TestOrg/proj\n", &url).await;
    let board = of_kind(&board_transcript, "snapshot")
        .into_iter()
        .find(|message| {
            message["subject"]
                == serde_json::json!({ "board": { "org": "TestOrg", "name": "proj" } })
        })
        .expect("the board snapshot");
    let board_row = &board["data"]["projects"][0];
    assert!(
        board_row["rows"].as_array().is_some_and(|rows| !rows.is_empty()),
        "the board's rows are a populated list, not an empty one: {}",
        board_row["rows"],
    );
    assert!(
        board_row["rows"][0]["worked_secs"].is_u64(),
        "and each row carries its worked time, so the client never derives it: {}",
        board_row["rows"][0],
    );
    assert!(
        board_row["rows"][0]["marks"]["ready"].is_boolean(),
        "and its marks, one boolean per fact: {}",
        board_row["rows"][0]["marks"],
    );
}

/// A small repository at `path`, with one committed file.
fn a_repo(path: &std::path::Path) {
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_COMMON_DIR")
            .arg("-C")
            .arg(path)
            .args(args)
            .output()
            .expect("run git");
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    std::fs::create_dir_all(path).expect("the repository directory");
    git(&["init", "-q"]);
    git(&["config", "user.email", "fixture@example.test"]);
    git(&["config", "user.name", "Fixture"]);
    git(&["config", "commit.gpgsign", "false"]);
    std::fs::write(path.join("lines.txt"), "alpha\nbeta\ngamma\n").expect("write");
    git(&["add", "-A"]);
    git(&["commit", "-qm", "base"]);
}

/// **The review page's between-hunk read**, end to end: one file's lines at
/// the seat's own revision, and a path the revision does not carry answering
/// as a refusal rather than as an empty read.
///
/// The page draws a diff's bounded hunks, so the lines between them are what
/// only this read can supply - and the two answers are drawn apart, which is
/// why both are driven here.
#[tokio::test]
async fn the_file_content_read_answers_the_seats_own_file() {
    let dir = tempfile::tempdir().expect("a directory");
    // The project's directory is `<config_dir>/<project>`, and it is built
    // BEFORE the fleet so the seat resolves into a real repository.
    a_repo(&dir.path().join("proj"));
    let fleet = Fleet::in_dir(dir.path(), &[("TestOrg", &["proj"])]).expect("the fleet builds");
    fleet.start("TestOrg", "proj").expect("the project starts");
    let url = serve_over(&fleet).await;

    let transcript = walk(
        "file_content TestOrg/proj/orchestrator lines.txt\n\
         file_content TestOrg/proj/orchestrator never.txt\n",
        &url,
    )
    .await;

    let answers = of_kind(&transcript, "file_content");
    assert_eq!(answers.len(), 2, "one answer per ask: {transcript:?}");
    assert_eq!(
        answers[0]["content"]["state"],
        Value::String("read".to_owned()),
        "the file the seat's tree carries reads: {transcript:?}",
    );
    assert_eq!(
        answers[0]["content"]["lines"],
        serde_json::json!(["alpha", "beta", "gamma"]),
        "with the file's own lines, in file order: {transcript:?}",
    );
    assert_eq!(answers[0]["content"]["truncated"], Value::Bool(false), "and nothing withheld");
    assert_eq!(
        answers[1]["content"]["state"],
        Value::String("failed".to_owned()),
        "a path the revision does not carry answers as its own refusal: {transcript:?}",
    );
    assert!(
        answers[1]["content"]["why"].as_str().is_some_and(|why| why.contains("never.txt")),
        "naming the file it could not read: {transcript:?}",
    );
}

/// A command that asked for an answer hears one, on the channel it is
/// watching - the path a client's thread-spawn and review flows depend on.
#[tokio::test]
async fn an_awaited_command_is_answered_with_a_reply() {
    let (url, _fleet) = a_server().await;
    let seat = r#"{"org":"TestOrg","project":"proj","label":"orchestrator"}"#;
    let script = format!(
        "ask {{\"submit_review\":{{\"project\":\"proj\",\"branch\":\"main\",\"summary\":null,\"thread_ids\":[],\"origin\":{seat}}}}}\n"
    );

    let transcript = walk(&script, &url).await;

    let replies = of_kind(&transcript, "reply");
    assert_eq!(replies.len(), 1, "the awaited command is answered once: {transcript:?}");
    assert_eq!(replies[0]["reply_to"], Value::from(1), "on the handle the client set");
    assert!(
        replies[0].get("body").is_some(),
        "and the body carries the answer, a refusal included: {}",
        replies[0],
    );
}
