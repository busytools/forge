//! What the family tests need to read back out of a tool output or a log.
//!
//! A content block is text or an image rather than a text field, so a test
//! asserting on what a tool said reads the text through here. The panics are
//! the test's own failure to say which: reaching for text and finding a
//! picture is the wrong question, not a value to return.

use crate::native::host::{HostToolBlock, HostToolOutput};

/// The text of `output`'s first block.
pub(crate) fn text_of(output: &HostToolOutput) -> &str {
    let Some(block) = output.blocks.first() else {
        panic!("text_of: the output carries no block at all");
    };
    block_text(block)
}

/// The text of one block.
pub(crate) fn block_text(block: &HostToolBlock) -> &str {
    match block {
        HostToolBlock::Text(text) => text,
        HostToolBlock::Image { .. } => panic!("block_text: this block is an image"),
    }
}

/// A tracing writer a test reads back to assert on what a log line carries.
#[derive(Clone, Default)]
pub(crate) struct LogCapture(pub(crate) std::sync::Arc<parking_lot::Mutex<Vec<u8>>>);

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

/// A capturing subscriber at `level` and the guard that keeps it installed
/// for the test's scope.
pub(crate) fn capture_logs(
    level: tracing::Level,
) -> (LogCapture, tracing::subscriber::DefaultGuard) {
    let capture = LogCapture::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(capture.clone())
        .with_max_level(level)
        .with_ansi(false)
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    (capture, guard)
}

/// Assert a captured log carries one warn line and `debug_repeats` debug
/// repeats for `event`.
pub(crate) fn assert_warn_once_in_log(log: &str, event: &str, debug_repeats: usize) {
    let level_lines = |level: &str| {
        log.lines().filter(|line| line.contains(level) && line.contains(event)).count()
    };
    assert_eq!(level_lines("WARN"), 1, "{event}: one warn line across the failures: {log}");
    assert_eq!(
        level_lines("DEBUG"),
        debug_repeats,
        "{event}: the repeats are reported at debug: {log}",
    );
}

/// Run `trigger` under a debug log capture and assert the once-per-process
/// warn line and its debug repeats for `event`, answering the captured log.
pub(crate) fn assert_warned_once_then_debug(
    event: &str,
    debug_repeats: usize,
    trigger: impl FnOnce(),
) -> String {
    let (capture, guard) = capture_logs(tracing::Level::DEBUG);
    trigger();
    drop(guard);
    let log = String::from_utf8_lossy(&capture.0.lock()).into_owned();
    assert_warn_once_in_log(&log, event, debug_repeats);
    log
}
