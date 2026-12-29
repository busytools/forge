//! Host-native tool transport: the host declares its native tool catalogue in
//! the initialize control request and answers `host_tool_call` requests.

use serde_json::Value;

pub use forge_primitives::host_tools::{
    HostToolContentBlock, HostToolDecl, HostToolReply, HostToolsDeclaration,
};

/// Build a single-text reply (`is_error` false).
pub fn reply_text(text: impl Into<String>) -> HostToolReply {
    HostToolReply {
        content: vec![HostToolContentBlock::Text { text: text.into() }],
        is_error: false,
    }
}

/// Build a single-text error reply (`is_error` true).
pub fn reply_error(text: impl Into<String>) -> HostToolReply {
    HostToolReply {
        content: vec![HostToolContentBlock::Text { text: text.into() }],
        is_error: true,
    }
}

/// The host's native tool catalogue and dispatch for one session.
#[async_trait::async_trait]
pub trait HostToolProvider: Send + Sync {
    /// The catalogue declared in the initialize control request, borrowed
    /// from the provider so a session's declaration is built once.
    fn declaration(&self) -> &HostToolsDeclaration;

    /// Answer one call. Every call answers: return an `is_error` reply for a
    /// tool failure rather than an error.
    async fn call(&self, name: &str, input: Value) -> HostToolReply;
}
