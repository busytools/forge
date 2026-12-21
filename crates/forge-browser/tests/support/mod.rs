//! Pieces the browser-host integration tests share: staging the real bundle
//! and starting a host from it.
//!
//! **A fixture page uses `about:blank` frames, never an `srcdoc` iframe
//! inside a `data:` document**: CEF wedges on that pair and stops answering
//! CDP (measured on 154.5.0, kept through the 156.2 move).
//!
//! Each test file is its own crate, so this module is compiled per file and
//! a helper only one of them uses is not dead code worth chasing.

#![allow(dead_code, reason = "each test crate uses a different subset of these helpers")]
#![allow(unsafe_code, reason = "a test ends its own child with a signal")]
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use forge_browser::control::{HostEvent, parse};
use forge_browser::window::{Backlog, Cdp};

/// How long a fixture waits for a host to boot, paint and answer.
const BOUND: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(50);

/// The workspace root this test binary was built from.
pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The CEF distribution this workspace's build unpacked.
///
/// **Asked of `cef-dll-sys`, not found by walking**: the crate embeds the
/// `OUT_DIR` it unpacked into, so this is the framework the binary was linked
/// against even when the target tree still holds an older version's output.
pub fn cef_distribution() -> PathBuf {
    cef::sys::get_cef_dir().expect("the CEF distribution is not unpacked")
}

/// The app's executable: an installed bundle when one is named, otherwise a
/// scratch staging of the workspace's own binary.
pub fn host_executable(scratch: &Path) -> PathBuf {
    match std::env::var("FORGE_BROWSER_TEST_BUNDLE") {
        Ok(app) => Path::new(&app).join("Contents/MacOS/Forge Browser"),
        Err(_) => stage_bundle(scratch),
    }
}

fn stage_bundle(scratch: &Path) -> PathBuf {
    let script = repo_root().join("scripts/stage-browser-host.sh");
    let output = Command::new("bash")
        .arg(&script)
        .env("CEF_DIR", cef_distribution())
        .env("FORGE_BROWSER_BIN", env!("CARGO_BIN_EXE_forge-browser"))
        .env("FORGE_BROWSER_HOST_DIR", scratch)
        // **The test proves the layout, not the signature.** A runner with no
        // Developer ID would otherwise fail to stage at all, and a real
        // identity here would spend a timestamp round-trip per test.
        .env("FORGE_BROWSER_ADHOC", "1")
        .output()
        .expect("the staging script runs");
    assert!(
        output.status.success(),
        "the staging script failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    // The script stages the bundle under the version it built, so more than
    // one version can sit in the install dir without an install replacing a
    // running server's.
    scratch.join(env!("CARGO_PKG_VERSION")).join("Forge Browser.app/Contents/MacOS/Forge Browser")
}

/// A port nothing holds, chosen now and handed to the host.
pub fn free_port() -> u16 {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("a free port");
    listener.local_addr().expect("the bound address").port()
}

/// A host this test started: ended if the test fails before it does.
///
/// **A struct holding one declares it before the scratch dir its log lives
/// in**: fields drop in declaration order, and this type's drop reads the log
/// on the way out of a failing test.
pub struct Host {
    child: Child,
    log: PathBuf,
    /// The host's control lines, when the test reads them.
    events: Option<std::sync::Arc<std::sync::Mutex<Vec<String>>>>,
}

impl Host {
    /// Start a host from `exe`, with its stderr in `log` and `args` after
    /// the ones every test passes.
    pub fn start(
        exe: &Path,
        profile: &Path,
        port: u16,
        ring: &str,
        size: &str,
        args: &[String],
        log: &Path,
    ) -> Self {
        Self::launch(exe, profile, port, ring, size, args, log, false)
    }

    /// Start a host whose control lines the test reads, one per line.
    pub fn start_with_events(
        exe: &Path,
        profile: &Path,
        port: u16,
        ring: &str,
        size: &str,
        args: &[String],
        log: &Path,
    ) -> Self {
        Self::launch(exe, profile, port, ring, size, args, log, true)
    }

    fn launch(
        exe: &Path,
        profile: &Path,
        port: u16,
        ring: &str,
        size: &str,
        args: &[String],
        log: &Path,
        capture_events: bool,
    ) -> Self {
        let mut command = Command::new(exe);
        command
            .arg("--cef-host")
            .arg("--profile")
            .arg(profile)
            .arg("--port")
            .arg(port.to_string())
            .arg("--ring")
            .arg(ring)
            .arg("--size")
            .arg(size)
            .args(args)
            // **The pipe is the server's input path**, so a test can drive a
            // gesture the way the server does. A test that never writes
            // leaves it open and idle.
            .stdin(Stdio::piped())
            .stdout(if capture_events { Stdio::piped() } else { Stdio::null() })
            .stderr(Stdio::from(std::fs::File::create(log).expect("the host log")));
        let mut child = command.spawn().expect("the host starts");
        let events = child.stdout.take().map(|stdout| {
            let lines = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let sink = std::sync::Arc::clone(&lines);
            std::thread::spawn(move || {
                use std::io::BufRead as _;
                for line in std::io::BufReader::new(stdout).lines() {
                    let Ok(line) = line else { break };
                    sink.lock().expect("the event lines").push(line);
                }
            });
            lines
        });
        Self { child, log: log.to_path_buf(), events }
    }

    /// Every control line the host has written so far.
    pub fn events(&self) -> Vec<String> {
        self.events
            .as_ref()
            .map(|lines| lines.lock().expect("the event lines").clone())
            .unwrap_or_default()
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    pub fn try_wait(&mut self) -> Option<std::process::ExitStatus> {
        self.child.try_wait().expect("the child's status")
    }

    /// Write one pointer gesture on the host's own input pipe, exactly as
    /// the server does.
    pub fn input(&mut self, line: &str) {
        use std::io::Write as _;
        let stdin = self.child.stdin.as_mut().expect("the host's input pipe");
        writeln!(stdin, "{line}").expect("the input line is written");
        stdin.flush().expect("the input line is flushed");
    }

    pub fn log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    /// The host's own last words, read the way the service reads them.
    pub fn log_tail(&self) -> String {
        forge_browser::spawn::log_tail(&self.log)
    }

    /// End the host the way the server does, and wait for it to go.
    pub fn terminate(&mut self, bound: std::time::Duration) -> std::process::ExitStatus {
        // SAFETY: a plain signal to this test's own child.
        unsafe { libc::kill(i32::try_from(self.pid()).unwrap_or(i32::MAX), libc::SIGTERM) };
        let deadline = std::time::Instant::now() + bound;
        loop {
            if let Some(status) = self.try_wait() {
                return status;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the host did not exit within {bound:?} of SIGTERM (log: {})",
                self.log_tail()
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        // **A test that failed still has to say what the host was doing.**
        // The log names the wait that expired, and it dies with the scratch
        // dir the failing test never reaches, so the unwind is the one place
        // it can still reach the failure's output.
        if std::thread::panicking() {
            use std::io::Write as _;
            let tail = self.log_tail();
            let words = if tail.is_empty() {
                "the host log is empty".to_owned()
            } else {
                format!("the host log ends: {tail}")
            };
            let _ = writeln!(std::io::stderr(), "{words} ({})", self.log.display());
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// One host, one served page and one DevTools connection, ended together.
pub struct Live {
    pub host: Host,
    /// The scratch dir holding the profile and the host log; **alive for the
    /// test**, so the running host never loses its cache under it.
    pub _scratch: tempfile::TempDir,
    pub runtime: tokio::runtime::Runtime,
    pub cdp: Cdp,
    pub ring: String,
    /// The host's DevTools port and log, for reconnecting a page target.
    pub port: u16,
    pub log: PathBuf,
    pub page_port: u16,
    pub _server: std::thread::JoinHandle<()>,
}

impl Live {
    /// Start a host serving `body` at `/`, with a DevTools connection to its
    /// first page.
    pub fn start(body: &str) -> Self {
        Self::start_with_inner(body, body)
    }

    /// One host whose page embeds `inner` at `/inner`, for the frame-keying
    /// case.
    pub fn start_with_inner(main: &str, inner: &str) -> Self {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let scratch = tempfile::tempdir().expect("a temp dir");
        let exe = host_executable(scratch.path());
        let profile = scratch.path().join("profile");
        std::fs::create_dir_all(&profile).expect("the profile dir");
        let port = free_port();
        let ring = format!("/forge-live-test-{}-{n}", std::process::id());
        let log = scratch.path().join("host.log");
        let (page_port, server) = serve(main, inner);
        let host = Host::start_with_events(&exe, &profile, port, &ring, "800x600", &[], &log);
        // **A host with no viewer is paused.** The service unpauses the ring
        // when a viewer attaches, and a page that never paints never settles
        // its focus, so the test does the same.
        let mapped = wait_for_ring(&ring, &host, BOUND);
        mapped.pause(false);
        mapped.key();
        let page = wait_for_page(port, &log, BOUND);
        let runtime =
            tokio::runtime::Builder::new_current_thread().enable_all().build().expect("a runtime");
        let (cdp, _events) = runtime.block_on(connect(port, &format!("/devtools/page/{page}")));
        let mut live = Self {
            host,
            _scratch: scratch,
            runtime,
            cdp,
            ring,
            port,
            log,
            page_port,
            _server: server,
        };
        live.open_page();
        live
    }

    /// Bring the served page in. **A page target that closes between the
    /// attach and the navigation is the fresh session, not the host**: the
    /// connection is remade against the page the endpoint lists now, and the
    /// navigation retried.
    fn open_page(&mut self) {
        let url = format!("http://127.0.0.1:{}/", self.page_port);
        for attempt in 0..3 {
            let result = self.runtime.block_on(self.cdp.call(
                "Page.navigate",
                serde_json::json!({ "url": url }),
                None,
            ));
            if result.is_ok() {
                return;
            }
            let page = wait_for_page(self.port, &self.log, BOUND);
            let (cdp, _events) =
                self.runtime.block_on(connect(self.port, &format!("/devtools/page/{page}")));
            self.cdp = cdp;
            assert!(attempt < 2, "the page never navigated: {result:?}");
        }
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        let _ = self.host.terminate(Duration::from_secs(10));
        forge_browser::osr::Ring::unlink(&self.ring);
    }
}

/// A DevTools connection bounded like every other wait here, so a target that
/// accepts a socket and never upgrades names the failure instead of hanging.
pub async fn connect(port: u16, path: &str) -> (Cdp, forge_browser::window::Events) {
    tokio::time::timeout(
        Duration::from_secs(5),
        Cdp::connect_watch(port, path, Backlog::EveryEvent, None, ""),
    )
    .await
    .expect("the page's devtools endpoint answers")
    .expect("the page's devtools endpoint accepts")
}

/// The same bounded connection for callers that read a refusal as `None`.
pub async fn try_connect(port: u16, path: &str) -> Option<(Cdp, forge_browser::window::Events)> {
    match tokio::time::timeout(
        Duration::from_secs(5),
        Cdp::connect_watch(port, path, Backlog::EveryEvent, None, ""),
    )
    .await
    {
        Ok(Ok(pair)) => Some(pair),
        _ => None,
    }
}

/// Evaluate one expression and return its value.
pub async fn evaluate(cdp: &mut Cdp, expression: &str) -> serde_json::Value {
    let reply = cdp
        .call(
            "Runtime.evaluate",
            serde_json::json!({ "expression": expression, "returnByValue": true }),
            None,
        )
        .await
        .expect("the page evaluates");
    reply.pointer("/result/value").cloned().unwrap_or(serde_json::Value::Null)
}

/// The host's ring, once the host has mapped it.
pub fn wait_for_ring(name: &str, host: &Host, bound: Duration) -> forge_browser::osr::Ring {
    let deadline = Instant::now() + bound;
    loop {
        match forge_browser::osr::Ring::open(name) {
            Ok(ring) => return ring,
            Err(why) => {
                assert!(
                    Instant::now() < deadline,
                    "the host's ring never appeared: {why} (log: {})",
                    host.log(),
                );
                std::thread::sleep(POLL);
            }
        }
    }
}

/// The page targets the host's DevTools endpoint lists.
pub fn pages(port: u16) -> Vec<String> {
    let answer = http_get(&format!("http://127.0.0.1:{port}/json/list")).unwrap_or_default();
    let body = answer.split_once("\r\n\r\n").map(|(_, body)| body).unwrap_or_default();
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|parsed| parsed.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter(|entry| entry.get("type").and_then(serde_json::Value::as_str) == Some("page"))
        .filter_map(|entry| entry.get("id")?.as_str().map(str::to_owned))
        .collect()
}

/// Wait for the host to list exactly `want` page targets.
pub async fn wait_for_pages(port: u16, want: usize, bound: Duration) -> Vec<String> {
    let deadline = Instant::now() + bound;
    loop {
        let listed = pages(port);
        if listed.len() == want {
            return listed;
        }
        assert!(Instant::now() < deadline, "the browser lists {listed:?}, not {want} pages");
        tokio::time::sleep(POLL).await;
    }
}

/// The tab a popup was reported under, when the host has said so already.
pub fn created_tab(host: &Host, opener: u16) -> Option<u16> {
    host.events().iter().find_map(|line| match parse(line) {
        Some(HostEvent::TabCreated { tab, opener: Some(open), .. }) if open == opener => Some(tab),
        _ => None,
    })
}

/// **Click until the host reports a popup.** A gesture sent the instant a
/// document finishes loading can be dropped by the fresh renderer, so the
/// click is retried rather than assumed; the first one that opens a popup
/// ends the loop.
pub async fn click_until_popup(host: &mut Host, bound: Duration) -> u16 {
    let deadline = Instant::now() + bound;
    loop {
        click(host, 60, 60);
        let settle = Instant::now() + Duration::from_millis(800);
        loop {
            if let Some(tab) = created_tab(host, 1) {
                return tab;
            }
            if Instant::now() >= settle {
                break;
            }
            tokio::time::sleep(POLL).await;
        }
        assert!(Instant::now() < deadline, "the page's popup never opened (log: {})", host.log());
    }
}

/// The browser endpoint's websocket path, from the host's own `/json/version`.
pub fn browser_path(port: u16) -> Option<String> {
    let answer = http_get(&format!("http://127.0.0.1:{port}/json/version"))?;
    let body = answer.split_once("\r\n\r\n").map(|(_, body)| body)?;
    let parsed: serde_json::Value = serde_json::from_str(body).ok()?;
    let url = parsed.get("webSocketDebuggerUrl")?.as_str()?;
    let path = url.split(&format!(":{port}")).nth(1)?.to_owned();
    path.starts_with("/devtools/browser/").then_some(path)
}

/// The page's title, once it is one of `want`.
pub async fn wait_for_title(cdp: &mut Cdp, want: &[&str], bound: Duration) -> String {
    let deadline = Instant::now() + bound;
    loop {
        let title = evaluate(cdp, "document.title").await;
        if let Some(title) = title.as_str().filter(|title| want.contains(title)) {
            return title.to_owned();
        }
        assert!(Instant::now() < deadline, "the page never read {want:?}; it says {title:?}");
        tokio::time::sleep(POLL).await;
    }
}

/// Wait for the host's answer that `wanted` accepts, failing with what it
/// wrote otherwise. The deadline is the caller's, so priming and the answer
/// share one bound rather than each starting its own.
pub fn wait_event(
    host: &Host,
    wanted: impl Fn(&HostEvent) -> bool,
    deadline: Instant,
) -> HostEvent {
    loop {
        if let Some(event) =
            host.events().iter().filter_map(|line| parse(line)).find(|event| wanted(event))
        {
            return event;
        }
        assert!(
            Instant::now() < deadline,
            "the host never answered; it wrote {:?} (log: {})",
            host.events(),
            host.log(),
        );
        std::thread::sleep(POLL);
    }
}

/// Two pages, served over loopback: `/inner` answers the frame's document
/// and every other path answers the main one. **`data:` and `srcdoc` wedge
/// CEF**, so a live page is always an http one.
pub fn serve(main: &str, inner: &str) -> (u16, std::thread::JoinHandle<()>) {
    use std::io::{Read as _, Write as _};

    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("a page port");
    let port = listener.local_addr().expect("the address").port();
    let main = main.to_owned();
    let inner = inner.to_owned();
    let handle = std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut read = [0_u8; 2048];
            let taken = stream.read(&mut read).unwrap_or_default();
            let request = String::from_utf8_lossy(&read[..taken]);
            let body = if request.contains(" /inner") { &inner } else { &main };
            let answer = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: {}\r\n\
                 connection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(answer.as_bytes());
        }
    });
    (port, handle)
}

/// One full click, written the way the server writes it.
pub fn click(host: &mut Host, x: i32, y: i32) {
    for action in [
        forge_primitives::browser::MouseAction::Press,
        forge_primitives::browser::MouseAction::Release,
    ] {
        host.input(&forge_browser::input::host_line(&forge_browser::input::HostInput::Mouse {
            tab: 1,
            action,
            x,
            y,
            button: 0,
            clicks: 1,
            modifiers: forge_primitives::browser::InputModifiers::default(),
        }));
    }
}

/// Click the page at `at` until it has seen a pointer gesture.
///
/// **The first pointer event after a host starts is spent activating it, and
/// under load more than one can be**, so the page's own count is what says a
/// later click will land. **`at` must be the page itself**, which is checked
/// rather than assumed: a point off the page would otherwise be blamed on the
/// page. `deadline` bounds the devtools answers as well as the clicks, so a
/// connected but mute endpoint cannot outlive it.
pub async fn prime_clicks(
    host: &mut Host,
    cdp: &mut forge_browser::window::Cdp,
    at: (i32, i32),
    deadline: std::time::Instant,
) {
    let left = || {
        deadline
            .saturating_duration_since(std::time::Instant::now())
            .max(std::time::Duration::from_millis(100))
    };
    let setup = format!(
        "(() => {{ \
            const at = document.elementFromPoint({x}, {y}); \
            if (at !== document.body && at !== document.documentElement) {{ \
                return at ? at.tagName.toLowerCase() : 'nothing (off the page)'; \
            }} \
            window.__forge_downs = 0; \
            document.addEventListener('mousedown', () => {{ window.__forge_downs += 1; }}, true); \
            return null; \
        }})()",
        x = at.0,
        y = at.1,
    );
    let reply = tokio::time::timeout(
        left(),
        cdp.call(
            "Runtime.evaluate",
            serde_json::json!({ "expression": setup, "returnByValue": true }),
            None,
        ),
    )
    .await
    .expect("the devtools endpoint answers within the bound")
    .expect("the page takes the gesture counter");
    let refusal = reply.pointer("/result/value").and_then(serde_json::Value::as_str);
    assert!(
        refusal.is_none(),
        "the priming point ({}, {}) is not the blank page: {}",
        at.0,
        at.1,
        refusal.unwrap_or(""),
    );
    loop {
        assert!(
            std::time::Instant::now() < deadline,
            "no priming click reached the page at ({}, {}) (log: {})",
            at.0,
            at.1,
            host.log_tail()
        );
        click(host, at.0, at.1);
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        let reply = tokio::time::timeout(
            left(),
            cdp.call(
                "Runtime.evaluate",
                serde_json::json!({ "expression": "window.__forge_downs", "returnByValue": true }),
                None,
            ),
        )
        .await
        .expect("the devtools endpoint answers within the bound")
        .expect("the page answers its gesture count");
        if reply
            .pointer("/result/value")
            .and_then(serde_json::Value::as_u64)
            .is_some_and(|downs| downs > 0)
        {
            return;
        }
    }
}

/// One HTTP GET over a plain socket.
///
/// **A server that holds the socket open is an answer too**: the read is
/// bounded and stops as soon as the body is a whole JSON array, so
/// `/json/list` does not wait out the host.
pub fn http_get(url: &str) -> Option<String> {
    use std::io::{Read as _, Write as _};
    let rest = url.strip_prefix("http://")?;
    let (authority, path) = rest.split_once('/').map_or((rest, ""), |(a, p)| (a, p));
    let mut stream = std::net::TcpStream::connect(authority).ok()?;
    stream.set_read_timeout(Some(std::time::Duration::from_secs(2))).ok()?;
    stream
        .write_all(
            format!("GET /{path} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .ok()?;
    let mut answer = Vec::new();
    let mut chunk = [0_u8; 4096];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => answer.extend_from_slice(&chunk[..read]),
            Err(why) if why.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
        if let Some((_, body)) = String::from_utf8_lossy(&answer).split_once("\r\n\r\n")
            && body.trim_end().ends_with(']')
        {
            break;
        }
    }
    String::from_utf8(answer).ok()
}

/// The page target's DevTools id, once the host answers `/json/list`.
pub fn wait_for_page(port: u16, log: &Path, bound: std::time::Duration) -> String {
    let deadline = std::time::Instant::now() + bound;
    loop {
        if let Some(answer) = http_get(&format!("http://127.0.0.1:{port}/json/list"))
            && let Some((_, body)) = answer.split_once("\r\n\r\n")
            && let Ok(entries) = serde_json::from_str::<serde_json::Value>(body)
            && let Some(page) = entries
                .as_array()
                .and_then(|entries| {
                    entries.iter().find(|entry| {
                        entry.get("type").and_then(|kind| kind.as_str()) == Some("page")
                    })
                })
                .and_then(|page| page.get("id").and_then(|id| id.as_str()))
        {
            return page.to_owned();
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the host's page target never answered on port {port} (log: {})",
            forge_browser::spawn::log_tail(log),
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}
