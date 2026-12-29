//! What the tool tests need to read out of an output.
//!
//! A content block is text or an image rather than a text field, so a test
//! asserting on what a tool said reads the text through here. The panics are
//! the test's own failure to say which: reaching for text and finding a
//! picture is the wrong question, not a value to return.

use forge_tools::native::host::{HostToolBlock, HostToolOutput};

/// The text of `output`'s first block.
pub(crate) fn text_of(output: &HostToolOutput) -> &str {
    let Some(block) = output.blocks.first() else {
        panic!("text_of: the output carries no block at all");
    };
    match block {
        HostToolBlock::Text(text) => text,
        HostToolBlock::Image { .. } => panic!("text_of: this block is an image"),
    }
}
