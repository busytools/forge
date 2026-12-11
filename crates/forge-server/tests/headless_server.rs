//! The headless server binary, run as a process: it boots the whole core
//! with no view, serves the socket, takes the single-instance lock and
//! prints completions.
//!
//! The binary IS the instrument: a test that reached the boot another way
//! would leave the thing a deployment actually runs unexercised.

// An integration test is a crate of its own, so clippy's test exemption does
// not reach it: the denied lints fire on a file that is entirely test code.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::fmt::Write as _;
use std::process::Stdio;
use std::time::Duration;

use serde_json::Value;

/// A wedge bound for a wait on the child's own delivery - the line it logs
/// once its socket is listening. The wait itself ends when the delivery
/// lands, so this is reached only by a stuck child or a delivery slower
/// still; `the_nextest_kill_stays_above_every_wait_stack` keeps the kill this
/// binary runs with above the largest stack, so the failure names its
/// property instead of dying as a bare timeout.
const WEDGE: Duration = Duration::from_secs(100);

/// The session spawn's own budget plus a settle margin, the same derivation
/// forge-workspace's `spawn_wait` uses: a wait shorter than the budget under
/// it fails a machine that is merely slow.
fn spawn_wait() -> Duration {
    forge_workspace::INIT_HANDSHAKE_TIMEOUT + Duration::from_secs(5)
}

/// A marker the mock writes once its spawn has run: the boot wave may hold
/// its own [`BOOT_WAVE_WAIT`] for the accounts before dispatching, and the
/// spawn then has [`spawn_wait`] of its own.
///
/// [`BOOT_WAVE_WAIT`]: forge_server::boot::BOOT_WAVE_WAIT
fn marker_wait() -> Duration {
    forge_server::boot::BOOT_WAVE_WAIT + spawn_wait()
}

/// A stop's own budget plus a settle margin. The workspace's `TEARDOWN_WAIT`
/// is `CLOSE_WAIT_TIMEOUT` plus 5 s, and the process then exits; this adds
/// the exit's own 5 s on top of that sum.
fn stop_wait() -> Duration {
    forge_workspace::CLOSE_WAIT_TIMEOUT + Duration::from_secs(10)
}

/// **The kill and the waits it has to clear live in two files and nothing
/// wires them together.** A budget that grows past the kill's sum would show
/// up only as a bare nextest timeout with no property named, so this reads
/// the override and checks the arithmetic its comment states.
#[test]
fn the_nextest_kill_stays_above_every_wait_stack() {
    let config =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.config/nextest.toml"))
            .expect("read the nextest config");
    let ours = config
        .split("[[profile.default.overrides]]")
        .find(|block| block.contains("binary(headless_server)"))
        .expect("the headless server override is present");
    let period: u64 = ours
        .split("period = \"")
        .nth(1)
        .and_then(|rest| rest.split('s').next())
        .and_then(|seconds| seconds.parse().ok())
        .expect("the override names its period in whole seconds");
    let after: u64 = ours
        .split("terminate-after = ")
        .nth(1)
        .and_then(|rest| rest.split(|char: char| !char.is_ascii_digit()).next())
        .and_then(|count| count.parse().ok())
        .expect("the override names its terminate-after");
    let kill = Duration::from_secs(period * after);

    // One entry per test that holds waits, in the shape it is written.
    let stacks = [
        // The stop scenario runs once per signal.
        (WEDGE + marker_wait() + stop_wait() + stop_wait()) * 2,
        // One marker, one stop, one descendant.
        WEDGE + marker_wait() + stop_wait() + stop_wait(),
        // The direct-signal test: the pid marker and the TERM trap.
        WEDGE + marker_wait() + marker_wait() + stop_wait() + stop_wait(),
        // Two sessions' markers and both descendants.
        WEDGE + marker_wait() + marker_wait() + stop_wait() + stop_wait() + stop_wait(),
        // Two boots around one walk.
        (WEDGE + stop_wait()) * 2 + Duration::from_secs(3),
        // Two listening waits around a refused boot.
        (WEDGE * 3) + stop_wait(),
        // The idle stop: one listening wait, one stop.
        WEDGE + stop_wait(),
    ];
    for stack in stacks {
        assert!(stack < kill, "a legitimate stack of {stack:?} must stay under the {kill:?} kill");
    }
    assert!(WEDGE < kill, "one listening wedge of {WEDGE:?} must stay under the {kill:?} kill");
}

/// Two ports the OS just handed out.
///
/// Both are bound at once before either is released, so they cannot be the
/// same number, and the window in which something else could take one is as
/// small as it gets.
fn two_free_ports() -> (u16, u16) {
    let first = std::net::TcpListener::bind("127.0.0.1:0").expect("first port");
    let second = std::net::TcpListener::bind("127.0.0.1:0").expect("second port");
    let pair =
        (first.local_addr().expect("addr").port(), second.local_addr().expect("addr").port());
    drop(first);
    drop(second);
    pair
}

/// A scratch home + config dir over one project.
///
/// The account is base-url'd at a dead local port, so its probe fails in
/// milliseconds instead of reaching a real endpoint from a test. The HOME
/// redirect is what keeps the durable store (and the single-instance lock)
/// inside the scratch tree rather than under the real one.
fn write_fixture(
    root: &std::path::Path,
    server_port: u16,
    gateway_port: u16,
) -> (std::path::PathBuf, std::path::PathBuf) {
    let home = root.join("home");
    let config = root.join("config");
    let project = root.join("project");
    std::fs::create_dir_all(config.join("forge")).expect("config dir");
    std::fs::create_dir_all(&home).expect("home dir");
    std::fs::create_dir_all(&project).expect("project dir");
    std::fs::write(
        config.join("forge/forge.toml"),
        format!(
            r#"
[[orgs]]
name = "Default"
accounts = ["Stub"]

[[orgs.projects]]
name = "forge"
path = "{}"

[[accounts]]
display_name = "Stub"
token = "t"
provider = "openrouter"
base_url = "http://127.0.0.1:9/api"
models = ["claude-sonnet-5"]

[server]
enabled = true
bind = "127.0.0.1"
port = {server_port}

[gateway]
port = {gateway_port}
"#,
            project.display(),
        ),
    )
    .expect("write forge.toml");
    (home, config)
}

/// The server binary over one scratch tree, logging to `log`.
///
/// **The log is named rather than defaulted**: the tests wait on the line the
/// binary writes once its socket is listening, and a restart in the same
/// scratch home must not read the previous run's line. The flag beats the
/// default path, so no test depends on where the host's data dir resolves.
fn server_command(
    home: &std::path::Path,
    config: &std::path::Path,
    log: &std::path::Path,
) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_forge"));
    command
        .arg("--log-file")
        .arg(log)
        // **The listening line must not depend on the developer's shell.** The
        // filter falls back to `RUST_LOG` when the flag is absent, so a
        // `RUST_LOG=warn` would hide the record every wait reads and turn
        // these tests into 100 s wedges naming the wrong thing.
        .arg("--log-filter")
        .arg("info,app.lifecycle=debug")
        .env_remove("RUST_LOG")
        .env("HOME", home)
        // The data dir too: on a Linux runner with XDG_DATA_HOME exported,
        // the store and the single-instance lock would resolve outside the
        // scratch tree and onto a live path.
        .env("XDG_DATA_HOME", home.join(".local").join("share"))
        .env("CLAUDE_CONFIG_DIR", config)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        // A panicking assertion must not leak a detached server against a
        // deleted tempdir.
        .kill_on_drop(true);
    command
}

/// Send a signal the way a system does, without linking a signal crate: the
/// `kill` the PATH resolves is the instrument.
async fn send_signal(pid: u32, signal: &str) {
    let status = tokio::process::Command::new("kill")
        .arg(signal)
        .arg(pid.to_string())
        .status()
        .await
        .expect("kill runs");
    assert!(status.success(), "kill {signal} {pid} lands: {status}");
}

/// SIGTERM, the stop a supervisor sends.
async fn terminate(pid: u32) {
    send_signal(pid, "-TERM").await;
}

/// SIGTERM to the process group `pid` leads: what a terminal close does.
///
/// `--` ends the options, so the group operand cannot be read as a signal or
/// a pid by a `kill` that parses differently from BSD's (procps on the Linux
/// runner does; ambiguous there means the signal goes somewhere else).
async fn terminate_group(pid: u32) {
    let status = tokio::process::Command::new("kill")
        .args(["-s", "TERM", "--", &format!("-{pid}")])
        .status()
        .await
        .expect("kill runs");
    assert!(status.success(), "kill -s TERM -- -{pid} lands: {status}");
}

/// How a spawn's wait ended.
enum Serving {
    /// The child announced its socket on the port asked for.
    Listening,
    /// The boot exited because its socket would not bind: another process
    /// took the port between [`two_free_ports`] releasing it and the child
    /// claiming it.
    BindFailed,
    /// The boot failed some other way; the string is the panic.
    Died(String),
}

/// Wait until the server logs that its socket is listening on `port`, or
/// report how it ended.
///
/// **The child's own record is the signal.** The binary writes
/// `server_socket_listening` with the bound address once the listener is
/// up, so the wait ends on that line instead of the test dialing the port
/// in a loop; the port is matched in the line so a boot that announced
/// another address cannot pass.
async fn wait_for_serving(
    port: u16,
    log: &std::path::Path,
    server: &mut tokio::process::Child,
) -> Serving {
    let deadline = std::time::Instant::now() + WEDGE;
    let bound = format!(":{port}");
    loop {
        if let Ok(Some(status)) = server.try_wait() {
            let stderr = drain_stderr(server).await;
            if stderr.contains("the socket could not bind") {
                return Serving::BindFailed;
            }
            return Serving::Died(format!("the server exited before binding ({status}): {stderr}"));
        }
        let announced = std::fs::read_to_string(log).is_ok_and(|text| {
            text.lines()
                .any(|line| line.contains("server_socket_listening") && line.contains(&bound))
        });
        if announced {
            return Serving::Listening;
        }
        if std::time::Instant::now() > deadline {
            drop(server.kill().await);
            let stderr = drain_stderr(server).await;
            return Serving::Died(format!(
                "the server never announced its socket listening on {port} within {WEDGE:?} \
                 (log {}): {stderr}",
                log.display()
            ));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The scratch paths a fixture writes for one server launch.
struct Scratch {
    home: std::path::PathBuf,
    config: std::path::PathBuf,
    /// The PATH prefix holding the mock binaries, when the fixture writes
    /// any.
    bin: Option<std::path::PathBuf>,
}

/// Spawn the server until it announces its socket, retrying a lost bind.
///
/// The port pair comes from [`two_free_ports`], which releases its listeners
/// before the child binds; another test's pick can take one in that window.
/// A boot that exits without binding is that lost race rather than the
/// property under test, so it is retried on a fresh pair. Any other failure
/// is the boot's own and panics with it.
async fn spawn_serving(
    ports: impl Fn() -> (u16, u16),
    scratch: impl Fn(u16, u16) -> Scratch,
    configure: impl Fn(&mut tokio::process::Command),
) -> (tokio::process::Child, u16, Scratch) {
    for _ in 0..3 {
        let (port, gateway) = ports();
        let written = scratch(port, gateway);
        let log = written.home.join("server.log");
        let mut command = server_command(&written.home, &written.config, &log);
        if let Some(bin) = &written.bin {
            command.env(
                "PATH",
                format!("{}:{}", bin.display(), std::env::var("PATH").expect("PATH is set")),
            );
        }
        configure(&mut command);
        let mut server = command.spawn().expect("the server spawns");
        match wait_for_serving(port, &log, &mut server).await {
            Serving::Listening => return (server, port, written),
            Serving::BindFailed => {
                let _ = server.kill().await;
                let _ = server.wait().await;
            }
            Serving::Died(why) => panic!("{why}"),
        }
    }
    panic!("the server exited before binding on three fresh port pairs");
}

/// Whatever the server wrote to stderr, for a failure's message.
async fn drain_stderr(server: &mut tokio::process::Child) -> String {
    use tokio::io::AsyncReadExt as _;
    let Some(mut stderr) = server.stderr.take() else { return String::new() };
    let mut bytes = Vec::new();
    let _ = stderr.read_to_end(&mut bytes).await;
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Walk the socket with the protocol client, one JSON message per line.
///
/// The instrument a person runs, not a hand-rolled client: the same binary
/// `protocol.rs` drives, so what this test hears is what a client hears.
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

/// A scratch tree whose declared projects start at boot, over a mock engine
/// binary on PATH: the boot wave spawns a live session per project, and each
/// session's child leaves a sleeper whose pid lands in that project's marker.
///
/// The mock is the SDK's own lingering fixture under every name production
/// can spawn - `claude-headless` for the built-in engine, `claude` for the
/// CLI - so one script describes the shape for both layers.
fn write_session_fixture(
    root: &std::path::Path,
    server_port: u16,
    gateway_port: u16,
    projects: &[(&str, &std::path::Path, Option<&str>)],
    child_term_marker: &std::path::Path,
) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
    let home = root.join("home");
    let config = root.join("config");
    let bin = root.join("bin");
    std::fs::create_dir_all(config.join("forge")).expect("config dir");
    std::fs::create_dir_all(&home).expect("home dir");
    std::fs::create_dir_all(&bin).expect("bin dir");
    let mock = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../forge-sdk/tests/fixtures/mock_claude_lingering.sh"
    );
    for name in ["claude-headless", "claude"] {
        std::fs::copy(mock, bin.join(name)).expect("install the mock engine binary");
    }
    let mut blocks = String::new();
    for (name, marker, close_delay) in projects {
        let path = root.join(format!("project-{name}"));
        std::fs::create_dir_all(&path).expect("project dir");
        let mut env = format!("FORGE_TEST_ORPHAN_MARKER = \"{}\"", marker.display());
        if let Some(delay) = close_delay {
            let _ = write!(env, ", FORGE_TEST_CLOSE_DELAY = \"{delay}\"");
        }
        let _ = write!(
            blocks,
            "\n[[orgs.projects]]\nname = \"{name}\"\npath = \"{}\"\n\
             model = \"claude-sonnet-5\"\nenv = {{ {env} }}\n",
            path.display(),
        );
    }
    std::fs::write(
        config.join("forge/forge.toml"),
        format!(
            r#"
[env]
FORGE_TEST_CHILD_TERM_MARKER = "{child_marker}"
FORGE_TEST_CHILD_PID_MARKER = "{child_marker}.pid"

[[orgs]]
name = "Default"
accounts = ["Stub"]
{blocks}
[[accounts]]
display_name = "Stub"
token = "t"
provider = "openrouter"
base_url = "http://127.0.0.1:9/api"
models = ["claude-sonnet-5"]

[server]
enabled = true
bind = "127.0.0.1"
port = {server_port}

[gateway]
port = {gateway_port}
"#,
            child_marker = child_term_marker.display(),
            blocks = blocks,
        ),
    )
    .expect("write forge.toml");
    // **The boot derives its wave from the store**, and a scratch store
    // starts empty, so each project's lead is seeded open here. The row
    // carries no id: the boot mints one, which is what a first open does.
    #[cfg(target_os = "macos")]
    let app_support = home.join("Library").join("Application Support").join("forge");
    #[cfg(not(target_os = "macos"))]
    let app_support = home.join(".local").join("share").join("forge");
    std::fs::create_dir_all(app_support.join("stores")).expect("stores dir");
    let db =
        forge_workspace::store::Db::open(&forge_workspace::store::path_for(&app_support, &config))
            .expect("open the scratch store");
    for (name, _, _) in projects {
        forge_workspace::store::sessions::put(
            &db,
            &forge_workspace::store::sessions::SessionRecord {
                org: "Default".to_owned(),
                project: (*name).to_owned(),
                // The row the previous build wrote for a project seat: the
                // boot's reserved-label migration re-keys it, and the wave
                // opens it.
                label: "lead".to_owned(),
                session_id: None,
                charter: None,
                kick: None,
                resume_kick: None,
                interactive: None,
                seat_state: Some(forge_workspace::store::sessions::SeatState::Idle),
                is_git_repo: None,
                mcp_families: None,
                cwd: None,
                engine: None,
            },
        )
        .expect("seed the project's open lead");
    }
    drop(db);
    (home, config, bin)
}

/// The pid the session's mock child wrote, or a failure naming the tree.
async fn wait_for_marker_pid(marker: &std::path::Path) -> u32 {
    let deadline = std::time::Instant::now() + marker_wait();
    loop {
        if let Ok(text) = std::fs::read_to_string(marker)
            && let Ok(pid) = text.trim().parse()
        {
            return pid;
        }
        assert!(
            std::time::Instant::now() <= deadline,
            "the session's child never wrote its descendant's pid to {} within {:?}",
            marker.display(),
            marker_wait(),
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Wait for a file the mock child writes, or answer false once `bound`
/// passes. Each caller hands the budget for its own step: the pid marker is
/// written by the spawn and carries [`marker_wait`], while the TERM trap
/// fires as the signal lands and carries [`stop_wait`] like every other
/// signal-driven step.
async fn wait_for_file(path: &std::path::Path, bound: Duration) -> bool {
    let deadline = std::time::Instant::now() + bound;
    while std::time::Instant::now() < deadline {
        if path.exists() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    path.exists()
}

/// Read the pid's own state; a zombie is gone, not surviving.
fn is_running(pid: u32) -> bool {
    let out = std::process::Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "stat="])
        .output()
        .expect("ps runs");
    let stat = String::from_utf8_lossy(&out.stdout);
    let stat = stat.trim();
    !stat.is_empty() && !stat.starts_with('Z')
}

async fn wait_until_gone(pid: u32) -> bool {
    let deadline = std::time::Instant::now() + stop_wait();
    while std::time::Instant::now() < deadline {
        if !is_running(pid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    !is_running(pid)
}

/// A pid this test owns, killed by number when it ends however it ends.
struct Orphan(u32);

impl Drop for Orphan {
    fn drop(&mut self) {
        let _ = std::process::Command::new("kill").args(["-KILL", &self.0.to_string()]).status();
    }
}

/// A stop signal takes the session's descendants with it. SIGTERM is the
/// supervisor's stop; SIGHUP is a terminal closing, whose default
/// disposition kills forge with no unwinding at all.
#[tokio::test]
async fn a_stop_signal_takes_the_sessions_descendants_with_it() {
    for signal in ["-TERM", "-HUP"] {
        assert_stop_leaves_no_descendant(signal).await;
    }
}

async fn assert_stop_leaves_no_descendant(signal: &str) {
    let dir = tempfile::tempdir().expect("tempdir");
    let marker = dir.path().join("session.pid");
    let child_marker = dir.path().join("child-term");
    let (mut server, _port, _) = spawn_serving(
        two_free_ports,
        |port, gateway| {
            let (home, config, bin) = write_session_fixture(
                dir.path(),
                port,
                gateway,
                &[("forge", &marker, None)],
                &child_marker,
            );
            Scratch { home, config, bin: Some(bin) }
        },
        |_| {},
    )
    .await;

    // The control: a session is live and its descendant is running before
    // the stop, so a pass below cannot come from a session that never was.
    let pid = wait_for_marker_pid(&marker).await;
    let _orphan = Orphan(pid);
    assert!(is_running(pid), "the session's descendant must be running before {signal}: pid {pid}");

    send_signal(server.id().expect("the server has a pid while it runs"), signal).await;
    let exit = tokio::time::timeout(stop_wait(), server.wait())
        .await
        .expect("the server finishes its stop within the deadline")
        .expect("the server is reaped");
    assert!(exit.success(), "the {signal} stop exits clean: {exit}");

    assert!(
        wait_until_gone(pid).await,
        "a descendant outlived the server's {signal} stop: pid {pid}"
    );
}

/// A signal to forge's own process group no longer reaches a session's
/// tools: the child sits in a group of its own, so only the teardown's
/// group kill ends it. The child marks TERM, so one that took the signal
/// directly would leave the marker even though the tree still dies.
#[tokio::test]
async fn a_group_stop_signal_does_not_reach_the_session_tools() {
    let dir = tempfile::tempdir().expect("tempdir");
    let marker = dir.path().join("session.pid");
    let child_marker = dir.path().join("child-term");
    let (mut server, _port, _) = spawn_serving(
        two_free_ports,
        |port, gateway| {
            let (home, config, bin) = write_session_fixture(
                dir.path(),
                port,
                gateway,
                &[("forge", &marker, None)],
                &child_marker,
            );
            Scratch { home, config, bin: Some(bin) }
        },
        // Its own group, so the signal below is aimed at forge's group alone
        // and never at the test's.
        |command| {
            command.process_group(0);
        },
    )
    .await;

    let pid = wait_for_marker_pid(&marker).await;
    let _orphan = Orphan(pid);
    assert!(is_running(pid), "the session's descendant must be running before the stop: pid {pid}");

    let server_pid = server.id().expect("the server has a pid while it runs");
    terminate_group(server_pid).await;
    let exit = tokio::time::timeout(stop_wait(), server.wait())
        .await
        .expect("the server finishes its stop within the deadline")
        .expect("the server is reaped");

    assert!(exit.success(), "the group's stop exits clean: {exit}");
    assert!(
        !child_marker.exists(),
        "the session child took forge's group signal directly: {} exists",
        child_marker.display()
    );
    assert!(
        wait_until_gone(pid).await,
        "the descendant outlived the group's stop even though only the teardown should reach it: \
         pid {pid}"
    );
}

/// Two live sessions, one stop: both trees go, and the stop finishes well
/// inside one teardown budget. That the budget is SHARED rather than
/// restarted per session is pinned where it can be felt - the workspace's
/// `a_shutdown_spends_one_budget_across_every_session` times two silent
/// sessions against one injected deadline.
#[tokio::test]
async fn one_stop_takes_two_sessions_down() {
    let dir = tempfile::tempdir().expect("tempdir");
    let alpha = dir.path().join("alpha.pid");
    let beta = dir.path().join("beta.pid");
    let child_marker = dir.path().join("child-term");
    // Beta closes slowly, so a drain that awaited only one session would
    // exit with beta's tree still running.
    let projects: [(&str, &std::path::Path, Option<&str>); 2] =
        [("alpha", &alpha, None), ("beta", &beta, Some("3"))];
    let (mut server, _port, _) = spawn_serving(
        two_free_ports,
        |port, gateway| {
            let (home, config, bin) =
                write_session_fixture(dir.path(), port, gateway, &projects, &child_marker);
            Scratch { home, config, bin: Some(bin) }
        },
        |_| {},
    )
    .await;

    // The control: both sessions are live, each with its own descendant.
    let alpha_pid = wait_for_marker_pid(&alpha).await;
    let _alpha_orphan = Orphan(alpha_pid);
    let beta_pid = wait_for_marker_pid(&beta).await;
    let _beta_orphan = Orphan(beta_pid);
    assert!(
        is_running(alpha_pid) && is_running(beta_pid),
        "both sessions' descendants must be running before the stop: {alpha_pid}, {beta_pid}"
    );

    let started = std::time::Instant::now();
    terminate(server.id().expect("the server has a pid while it runs")).await;
    let exit = tokio::time::timeout(stop_wait(), server.wait())
        .await
        .expect("the server finishes its stop within the deadline")
        .expect("the server is reaped");
    let elapsed = started.elapsed();
    assert!(exit.success(), "the stop exits clean with two sessions live: {exit}");

    assert!(
        wait_until_gone(alpha_pid).await && wait_until_gone(beta_pid).await,
        "both sessions' trees die with the stop: {alpha_pid}, {beta_pid}"
    );
    // `stop_wait` is the workspace's one `TEARDOWN_WAIT` plus the exit's
    // margin: passing it means the drain spent one shared budget, not one per
    // session.
    assert!(elapsed < stop_wait(), "the stop finishes inside one stop budget: {elapsed:?}");
}

/// The positive control for the marker: SIGTERM sent straight at the
/// session's child must leave it. It is what makes the group test's "no
/// marker" a reading of the trap rather than of a script that never writes
/// one.
#[tokio::test]
async fn a_termination_sent_straight_at_the_child_marks_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let marker = dir.path().join("session.pid");
    let child_marker = dir.path().join("child-term");
    let (mut server, _port, _) = spawn_serving(
        two_free_ports,
        |port, gateway| {
            let (home, config, bin) = write_session_fixture(
                dir.path(),
                port,
                gateway,
                &[("forge", &marker, None)],
                &child_marker,
            );
            Scratch { home, config, bin: Some(bin) }
        },
        |_| {},
    )
    .await;

    let descendant = wait_for_marker_pid(&marker).await;
    let _orphan = Orphan(descendant);
    let pid_marker = dir.path().join("child-term.pid");
    let marker_bound = marker_wait();
    assert!(
        wait_for_file(&pid_marker, marker_bound).await,
        "the fixture never wrote its own pid within {marker_bound:?}"
    );
    let child_pid: u32 = std::fs::read_to_string(&pid_marker)
        .expect("read the child's pid")
        .trim()
        .parse()
        .expect("the child wrote a pid");

    send_signal(child_pid, "-TERM").await;

    let trap_bound = stop_wait();
    assert!(
        wait_for_file(&child_marker, trap_bound).await,
        "the child's TERM trap did not fire within {trap_bound:?} of a signal sent straight at \
         it, so the group test's absent marker would prove nothing"
    );

    terminate(server.id().expect("the server has a pid while it runs")).await;
    let exit = tokio::time::timeout(stop_wait(), server.wait())
        .await
        .expect("the server finishes its stop within the deadline")
        .expect("the server is reaped");
    assert!(exit.success(), "the stop exits clean after the direct signal: {exit}");
}

/// The boot stands alone: the binary binds the socket, greets a client and
/// answers the home read - with no view anywhere in the process - and
/// the stop a system sends releases what the boot took.
#[tokio::test]
async fn headless_boot_serves_the_home_and_stops_clean() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (mut server, port, Scratch { home, config, bin: _ }) = spawn_serving(
        two_free_ports,
        |port, gateway| {
            let (home, config) = write_fixture(dir.path(), port, gateway);
            Scratch { home, config, bin: None }
        },
        |_| {},
    )
    .await;

    // **The boot installs every shipped skill.** The write is the boot's own
    // act, so the binary is the only instrument that proves it happens; the
    // expected bytes are whatever the installer writes into a scratch tree.
    let scratch = tempfile::tempdir().expect("tempdir");
    for shipped in forge_workspace::shipped_skills() {
        forge_workspace::install_skill(scratch.path(), shipped).expect("install the shipped skill");
        for (name, contents) in shipped.files {
            let expected =
                std::fs::read(forge_workspace::skill_dir(scratch.path(), shipped.name).join(name))
                    .expect("read the shipped skill");
            assert_eq!(expected, contents.as_bytes(), "the installer writes the asset");
            let installed = config.join("skills").join(shipped.name).join(name);
            assert_eq!(
                std::fs::read(&installed)
                    .unwrap_or_else(|_| panic!("the boot installs {}/{name}", shipped.name)),
                expected,
                "{}/{name} is the shipped one, byte for byte",
                shipped.name,
            );
        }
    }

    let url = format!("ws://127.0.0.1:{port}/socket");
    let transcript = walk("subscribe home\n", &url).await;

    let greeting = transcript.first().expect("the greeting lands first");
    assert_eq!(greeting["kind"], "greeting", "the socket greets a client: {transcript:?}");
    assert!(greeting["version"].is_u64(), "the greeting states the protocol: {greeting}");
    assert!(
        greeting["forge_version_short"].as_str().is_some_and(|version| !version.is_empty()),
        "and the build that answered: {greeting}",
    );

    let home_snapshot = transcript
        .iter()
        .find(|message| message["kind"] == "snapshot" && message["subject"] == "home")
        .expect("the home subscription is answered");
    let projects =
        home_snapshot["data"]["projects"].as_array().expect("projects crosses as a list");
    assert!(
        projects.iter().any(|row| row["project"]["name"] == "forge"),
        "with the project the fixture declares, not an empty roster: {home_snapshot}",
    );

    // SIGTERM takes the same path Ctrl-C does: shutdown, then a clean exit.
    // The lock's release is the property a long-lived headless run leans on,
    // so it is asserted rather than assumed - by the next boot taking it.
    let holder = server.id().expect("the server has a pid while it runs");
    terminate(holder).await;
    let status = tokio::time::timeout(stop_wait(), server.wait())
        .await
        .expect("the server is reaped within the stop budget")
        .expect("the server is reaped");
    assert!(status.success(), "the signal path exits clean: {status}");

    let log_again = home.join("server-again.log");
    let mut again =
        server_command(&home, &config, &log_again).spawn().expect("the server boots again");
    wait_for_serving(port, &log_again, &mut again).await;
    terminate(again.id().expect("the restarted server has a pid")).await;
    let status = tokio::time::timeout(stop_wait(), again.wait())
        .await
        .expect("the restarted server is reaped within the stop budget")
        .expect("the restarted server is reaped");
    assert!(status.success(), "and stops clean in turn: {status}");
}

/// **The contract pin for #3050: a server nobody has connected to exits on
/// SIGTERM.** The fixture seeds no session and this test never dials the
/// socket, so the boot is all that runs. It is green before and after the
/// bounded drain - the negative proof is
/// `boot::the_runtime_close_answers_on_its_grace_with_a_blocking_task_parked`
/// - but the shape the issue measured is pinned here against the real
/// binary, so a stop that holds an idle server open fails at the instrument
/// a deployment runs.
#[tokio::test]
async fn an_idle_server_with_no_client_exits_on_sigterm() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (mut server, _port, _) = spawn_serving(
        two_free_ports,
        |port, gateway| {
            let (home, config) = write_fixture(dir.path(), port, gateway);
            Scratch { home, config, bin: None }
        },
        |_| {},
    )
    .await;

    terminate(server.id().expect("the server has a pid while it runs")).await;
    // The timeout is the bound the test holds the stop to; the property is
    // the exit, and its status is the clean-stop half.
    let exit = tokio::time::timeout(stop_wait(), server.wait())
        .await
        .expect("the server finishes its stop within the deadline")
        .expect("the server is reaped");
    assert!(exit.success(), "an idle server exits clean on SIGTERM: {exit}");
}

/// One shipped file's bytes, for comparing what the boot wrote.
fn shipped_file(skill: &str, name: &str) -> Vec<u8> {
    forge_workspace::shipped_skills()
        .iter()
        .find(|shipped| shipped.name == skill)
        .and_then(|shipped| shipped.files.iter().find(|(file, _)| *file == name))
        .map(|(_, contents)| contents.as_bytes().to_vec())
        .expect("the shipped skill carries the file")
}

/// **The upgrade path is the real first boot.** Handoff's bytes did not
/// change in this release, so its install is `Unchanged`; a loop that took
/// that as the end of the job would leave the wizard uninstalled in every
/// existing config dir while every fresh-dir test stayed green.
#[tokio::test]
async fn the_boot_installs_the_wizard_over_an_existing_handoff_skill() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (mut server, _port, Scratch { home: _, config, bin: _ }) = spawn_serving(
        two_free_ports,
        |port, gateway| {
            let (home, config) = write_fixture(dir.path(), port, gateway);
            let handoff = forge_workspace::shipped_skills()
                .iter()
                .find(|skill| skill.name == "forge-handoff")
                .expect("handoff ships");
            forge_workspace::install_skill(&config, handoff).expect("pre-install handoff");
            Scratch { home, config, bin: None }
        },
        |_| {},
    )
    .await;

    let wizard = config.join("skills").join("forge-wizard");
    assert_eq!(
        std::fs::read(wizard.join("SKILL.md")).expect("the wizard lands over an unchanged handoff"),
        shipped_file("forge-wizard", "SKILL.md"),
        "the wizard's skill file is the shipped one",
    );
    assert_eq!(
        std::fs::read(wizard.join("template.sh")).expect("the wizard's template lands"),
        shipped_file("forge-wizard", "template.sh"),
    );
    assert_eq!(
        std::fs::read(config.join("skills").join("forge-handoff").join("SKILL.md"))
            .expect("handoff stays installed"),
        shipped_file("forge-handoff", "SKILL.md"),
        "handoff's installed bytes are untouched",
    );

    let holder = server.id().expect("the server has a pid while it runs");
    terminate(holder).await;
    let _ = tokio::time::timeout(stop_wait(), server.wait()).await;
}

/// **One skill's failure is its own line.** A handoff poisoned into a
/// directory must not stop the wizard from installing, and the boot must
/// still come up and serve.
#[tokio::test]
async fn a_poisoned_handoff_skill_does_not_stop_the_wizard() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (mut server, port, Scratch { home: _, config, bin: _ }) = spawn_serving(
        two_free_ports,
        |port, gateway| {
            let (home, config) = write_fixture(dir.path(), port, gateway);
            std::fs::create_dir_all(config.join("skills").join("forge-handoff").join("SKILL.md"))
                .expect("poison handoff");
            Scratch { home, config, bin: None }
        },
        |_| {},
    )
    .await;

    let wizard = config.join("skills").join("forge-wizard");
    assert_eq!(
        std::fs::read(wizard.join("SKILL.md")).expect("the other skill still installs"),
        shipped_file("forge-wizard", "SKILL.md"),
    );
    assert!(wizard.join("template.sh").exists(), "the whole wizard installs");

    let url = format!("ws://127.0.0.1:{port}/socket");
    let transcript = walk("subscribe home\n", &url).await;
    assert!(
        transcript
            .iter()
            .any(|message| message["kind"] == "snapshot" && message["subject"] == "home"),
        "the boot still serves: {transcript:?}",
    );

    let holder = server.id().expect("the server has a pid while it runs");
    terminate(holder).await;
    let _ = tokio::time::timeout(stop_wait(), server.wait()).await;
}

/// **A failed install is one line, and it says what the failure leaves
/// behind.** The wizard's template poisoned into a directory makes its
/// install fail; handoff still installs, the boot still serves, and the log
/// names the wizard's own consequence rather than handoff's.
#[tokio::test]
async fn a_failed_wizard_install_is_logged_with_its_consequence() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (mut server, _port, Scratch { home, config, bin: _ }) = spawn_serving(
        two_free_ports,
        |port, gateway| {
            let (home, config) = write_fixture(dir.path(), port, gateway);
            std::fs::create_dir_all(config.join("skills").join("forge-wizard").join("template.sh"))
                .expect("poison the wizard's template");
            Scratch { home, config, bin: None }
        },
        |_| {},
    )
    .await;

    assert_eq!(
        std::fs::read(config.join("skills").join("forge-handoff").join("SKILL.md"))
            .expect("handoff still installs"),
        shipped_file("forge-handoff", "SKILL.md"),
    );

    // **The log is read after the stop**, when the appender has flushed;
    // the install line is written at boot but the file lags it.
    let holder = server.id().expect("the server has a pid while it runs");
    terminate(holder).await;
    let _ = tokio::time::timeout(stop_wait(), server.wait()).await;
    let log = std::fs::read_to_string(home.join("server.log")).expect("read the server log");
    assert!(
        log.contains("\"event_name\":\"wizard_skill_install_failed\""),
        "the failed install is logged: {log}",
    );
    assert!(
        log.contains(
            "\"consequence\":\"the skill may be missing or partly updated until a later boot writes it\""
        ),
        "the wizard's own consequence is stated: {log}",
    );
}

/// One forge per config dir, headless included: the second boot is refused
/// in the holder's own words.
#[tokio::test]
async fn a_second_instance_is_refused_with_the_holders_pid() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (mut first, port, Scratch { home, config, bin: _ }) = spawn_serving(
        two_free_ports,
        |port, gateway| {
            let (home, config) = write_fixture(dir.path(), port, gateway);
            Scratch { home, config, bin: None }
        },
        |_| {},
    )
    .await;
    let holder = first.id().expect("the first server has a pid while it runs");

    let log_second = home.join("server-second.log");
    let second = tokio::time::timeout(WEDGE, server_command(&home, &config, &log_second).output())
        .await
        .expect("the refused boot answers within the wedge")
        .expect("the second boot runs");
    assert!(!second.status.success(), "the second boot is refused rather than served");
    let refusal = String::from_utf8_lossy(&second.stderr);
    assert!(
        refusal.contains("already running on this config dir"),
        "the refusal says why: {refusal}",
    );
    assert!(
        refusal.contains(&holder.to_string()),
        "and names the holder (PID {holder}): {refusal}",
    );

    // SIGKILL frees the lock too: the flock lives with the process, so the
    // next boot takes it rather than being refused.
    drop(first.kill().await);
    let _ = tokio::time::timeout(stop_wait(), first.wait())
        .await
        .expect("the killed server is reaped within the stop budget")
        .expect("the first server is reaped");

    let log_third = home.join("server-third.log");
    let mut third = server_command(&home, &config, &log_third).spawn().expect("a third boot runs");
    wait_for_serving(port, &log_third, &mut third).await;
    terminate(third.id().expect("the third server has a pid")).await;
    let status = tokio::time::timeout(stop_wait(), third.wait())
        .await
        .expect("the third server is reaped within the stop budget")
        .expect("the third server is reaped");
    assert!(status.success(), "and it stops clean: {status}");
}

/// **A refusing gate exits the process non-zero**, through the real binary.
/// The `?` at the boot site is what carries the gate's failure out: without
/// it the boot continues and serves behind a gate that said no.
#[tokio::test]
async fn a_refusing_startup_gate_exits_the_process_non_zero() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().expect("tempdir");
    let (port, gateway) = two_free_ports();
    let (home, config) = write_fixture(dir.path(), port, gateway);
    let script = dir.path().join("forge-startup-gate.sh");
    std::fs::write(&script, "#!/bin/sh\nexit 7\n").expect("write the gate");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let path = config.join("forge/forge.toml");
    let raw = std::fs::read_to_string(&path).expect("read forge.toml");
    std::fs::write(
        &path,
        raw.replace(
            "[server]\nenabled = true",
            &format!("[server]\nenabled = true\nstartup_gate = \"{}\"", script.display()),
        ),
    )
    .expect("add the gate");

    let log = home.join("server.log");
    let boot = tokio::time::timeout(WEDGE, server_command(&home, &config, &log).output())
        .await
        .expect("the refused boot answers within the wedge")
        .expect("the boot runs");

    assert!(!boot.status.success(), "a refusing gate fails the process: {}", boot.status);
    let stderr = String::from_utf8_lossy(&boot.stderr);
    assert!(
        stderr.contains("startup_gate") && stderr.contains("exited 7"),
        "the exit names the gate and its code: {stderr}",
    );
    let logged = std::fs::read_to_string(&log).expect("the tracing log");
    assert!(
        logged.contains("startup_gate_failed") && logged.contains("exit_code"),
        "the tracing record names the failure: {logged}",
    );
}

/// **A port another process took between the pick and the bind is retried.**
/// [`two_free_ports`] releases its listeners before the child binds, so a
/// whole-workspace nextest run can lose that race; the boot's own bind
/// failure must read as a lost pick, not as the property under test.
#[tokio::test]
async fn a_lost_port_is_retried_on_a_fresh_pair() {
    let dir = tempfile::tempdir().expect("tempdir");
    let held = std::net::TcpListener::bind("127.0.0.1:0").expect("hold a port");
    let held_port = held.local_addr().expect("addr").port();
    let picks = std::cell::Cell::new(0_u8);
    let (mut server, port, _) = spawn_serving(
        || {
            picks.set(picks.get() + 1);
            if picks.get() == 1 {
                // The gateway must still be a real port: the config refuses
                // 0 because the gateway's number is fixed, not OS-assigned.
                let (_, gateway) = two_free_ports();
                (held_port, gateway)
            } else {
                two_free_ports()
            }
        },
        |port, gateway| {
            let (home, config) = write_fixture(dir.path(), port, gateway);
            Scratch { home, config, bin: None }
        },
        |_| {},
    )
    .await;

    assert_ne!(port, held_port, "the retry binds a fresh port rather than the lost one");
    terminate(server.id().expect("the server has a pid while it runs")).await;
    let _ = tokio::time::timeout(stop_wait(), server.wait())
        .await
        .expect("the retried server is reaped within the stop budget")
        .expect("the retried server is reaped");
}

/// The hidden completion flag survives the move: `scripts/install.sh` calls
/// it on the binary this crate now ships.
#[tokio::test]
async fn generate_completion_survives_on_the_server_binary() {
    let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_forge"))
        .arg("--generate-completion")
        .arg("zsh")
        .output()
        .await
        .expect("the completion run starts");
    assert!(
        output.status.success(),
        "the completion run exits cleanly: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    let script = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        script.lines().next(),
        Some("#compdef forge"),
        "the script's first line names the command exactly, `forgex` included: {script}",
    );
}
