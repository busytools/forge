//! What the tool tests need to read out of an output.
//!
//! A content block is text or an image rather than a text field, so a test
//! asserting on what a tool said reads the text through here. The panics are
//! the test's own failure to say which: reaching for text and finding a
//! picture is the wrong question, not a value to return.

use forge_tools::native::host::HostToolBlock;

/// The text of one block.
pub(crate) fn block_text(block: &HostToolBlock) -> &str {
    match block {
        HostToolBlock::Text(text) => text,
        HostToolBlock::Image { .. } => panic!("block_text: this block is an image"),
    }
}
