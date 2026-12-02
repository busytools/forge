//! The SIGCHLD wake cannot block inside the signal handler.
//!
//! `alacritty_terminal` registers SIGCHLD through signal-hook's self-pipe for
//! every PTY it opens. The registration used to probe the pipe with a
//! zero-length `send` and, when the socket accepted it, skip setting
//! O_NONBLOCK; macOS then let the handler's one-byte `send` block on a full
//! AF_UNIX stream. SIGCHLD is process-directed, so every delivery that found
//! a full pipe parked another thread inside the handler and the server froze.
//!
//! What this covers: the pipe the handler writes to, filled until the socket
//! refuses bytes, and the signal raised on a thread whose handler is that
//! writer. It does not spawn a PTY or force the kernel to deliver SIGCHLD to
//! an arbitrary thread; that delivery is what turned one blocked handler into
//! a frozen process, and a handler that cannot block is its precondition.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::io::{ErrorKind, Write};
use std::os::unix::net::UnixStream;
use std::sync::mpsc;
use std::time::Duration;

use signal_hook::consts::SIGCHLD;
use signal_hook::low_level::{pipe, raise, unregister};

/// Fill the socket's send buffer until it refuses another byte, then put the
/// descriptor back in the blocking mode alacritty leaves it in before
/// registration.
fn fill(sender: &UnixStream) {
    sender.set_nonblocking(true).expect("a non-blocking sender");
    let mut writer = sender;
    let chunk = [0u8; 4096];
    loop {
        match writer.write(&chunk) {
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::WouldBlock => break,
            Err(error) => panic!("filling the signal socket failed: {error}"),
        }
    }
    sender.set_nonblocking(false).expect("a blocking sender again");
}

#[test]
fn the_wake_end_is_non_blocking_by_construction() {
    let (_reader, sender) = UnixStream::pair().expect("a socket pair");
    let probe = sender.try_clone().expect("a duplicate of the wake fd");
    fill(&sender);

    let id = pipe::register(SIGCHLD, sender).expect("SIGCHLD registered");
    let flags = rustix::fs::fcntl_getfl(&probe).expect("the wake fd's flags");
    unregister(id);

    assert!(
        flags.contains(rustix::fs::OFlags::NONBLOCK),
        "the wake end of the signal self-pipe is still blocking, so a full pipe parks the handler"
    );
}

#[test]
fn raising_sigchld_into_a_full_pipe_returns() {
    let (reader, sender) = UnixStream::pair().expect("a socket pair");
    fill(&sender);

    let id = pipe::register(SIGCHLD, sender).expect("SIGCHLD registered");

    let (done_tx, done_rx) = mpsc::channel();
    let raiser = std::thread::spawn(move || {
        for _ in 0..16 {
            raise(SIGCHLD).expect("a raised SIGCHLD");
        }
        let _ = done_tx.send(());
    });

    let returned = done_rx.recv_timeout(Duration::from_secs(5)).is_ok();
    if !returned {
        // The handler is parked in its wake and holds the registry's read
        // lock, so unregistering would block too. Closing the read end fails
        // that send with EPIPE (SIGPIPE is ignored), which lets the raising
        // thread and then the unregister through.
        drop(reader);
    }
    raiser.join().expect("the raising thread");
    unregister(id);

    assert!(returned, "the SIGCHLD handler is parked on a full signal self-pipe");
}
