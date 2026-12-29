//! Host-native tool seam: a family of engine-registered native tools.

use std::sync::Arc;

use base64::Engine as _;
use futures::future::BoxFuture;
use serde_json::Value;

/// One tool as the host declares it to the engine.
#[derive(Debug, Clone, PartialEq)]
pub struct HostToolSpec {
    /// The tool name the model calls.
    pub name: String,
    /// The description the model reads.
    pub description: String,
    /// The JSON Schema of the tool's arguments.
    pub input_schema: Value,
    /// Deferred behind ToolSearch: the family declares the flag and the
    /// workspace's catalogue carries it through, with a test pinning every
    /// declared forge tool deferred.
    pub deferred: bool,
}

/// One content block of a host tool's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostToolBlock {
    /// A text block.
    Text(String),
    /// An image's bytes and the mime type they are in.
    Image { mime_type: String, data: Vec<u8> },
}

/// A host tool call's answer.
#[derive(Debug, Clone, PartialEq)]
pub struct HostToolOutput {
    /// The answer's content blocks, in order.
    pub blocks: Vec<HostToolBlock>,
    /// Whether the call failed.
    pub is_error: bool,
}

impl HostToolOutput {
    /// A successful single-text-block output.
    pub fn text(s: impl Into<String>) -> Self {
        Self { blocks: vec![HostToolBlock::Text(s.into())], is_error: false }
    }

    /// A failed single-text-block output.
    pub fn error(s: impl Into<String>) -> Self {
        Self { blocks: vec![HostToolBlock::Text(s.into())], is_error: true }
    }

    /// The reply the host sends over the control channel: text blocks pass
    /// through, and an image's bytes cross base64-encoded as the wire's
    /// `image` content block carries them.
    pub fn into_reply(self) -> forge_primitives::host_tools::HostToolReply {
        let content = self
            .blocks
            .into_iter()
            .map(|block| match block {
                HostToolBlock::Text(text) => {
                    forge_primitives::host_tools::HostToolContentBlock::Text { text }
                }
                HostToolBlock::Image { mime_type, data } => {
                    forge_primitives::host_tools::HostToolContentBlock::Image {
                        data: base64::engine::general_purpose::STANDARD.encode(data),
                        mime_type,
                    }
                }
            })
            .collect();
        forge_primitives::host_tools::HostToolReply { content, is_error: self.is_error }
    }
}

/// The deleted-record envelope shared by delete-returning families.
pub fn removed_record(removed: &Value) -> Value {
    serde_json::json!({ "status": "deleted", "removed": removed })
}

/// One family of host-native tools.
///
/// The host dispatches each declared name to the provider that declared it
/// (the first registered provider when more than one declares the same
/// name), handing it the owned input, and never probes later providers.
/// [`HostToolProvider::call`] answers `None` when this provider does not
/// claim the name, and the host answers unknown. A family must still name
/// every tool it answers in [`HostToolProvider::tools`], because that list
/// is what the host declares to the engine.
pub trait HostToolProvider: Send + Sync {
    /// Every tool this family offers, in the order it should be declared.
    fn tools(&self) -> Vec<HostToolSpec>;

    /// Answer one call. `None` means this provider does not claim the name
    /// and the host answers unknown; the host does not offer the name to
    /// another provider.
    fn call<'a>(
        &'a self,
        name: &'a str,
        input: Value,
    ) -> BoxFuture<'a, Option<Result<HostToolOutput, String>>>;
}

/// One tool with its own shape: what it is called, what the model reads,
/// the arguments it takes, and the call.
///
/// A host-side family that keeps its tools in this crate's own modules
/// implements this; [`ToolList`] turns a set of them into one
/// [`HostToolProvider`] the host composes.
pub trait HostTool: Send + Sync {
    /// The tool name the model calls.
    fn name(&self) -> &str;
    /// The description the model reads.
    fn description(&self) -> &str;
    /// The JSON Schema of the tool's arguments.
    fn input_schema(&self) -> Value;
    /// Answer one call.
    fn call(&self, input: Value) -> BoxFuture<'_, HostToolOutput>;
}

/// A provider over a fixed list of [`HostTool`]s, matched by name.
pub struct ToolList {
    /// The tools this list answers, in the order they are declared.
    pub tools: Vec<Arc<dyn HostTool>>,
}

impl ToolList {
    /// A provider answering every tool in `tools`.
    pub fn new(tools: Vec<Arc<dyn HostTool>>) -> Self {
        Self { tools }
    }
}

impl HostToolProvider for ToolList {
    fn tools(&self) -> Vec<HostToolSpec> {
        self.tools
            .iter()
            .map(|tool| HostToolSpec {
                name: tool.name().to_owned(),
                description: tool.description().to_owned(),
                input_schema: tool.input_schema(),
                deferred: true,
            })
            .collect()
    }

    fn call<'a>(
        &'a self,
        name: &'a str,
        input: Value,
    ) -> BoxFuture<'a, Option<Result<HostToolOutput, String>>> {
        Box::pin(async move {
            let tool = self.tools.iter().find(|tool| tool.name() == name)?;
            Some(Ok(tool.call(input).await))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Text passes through whole and the failure flag rides the reply.
    #[test]
    fn a_text_output_becomes_a_text_reply() {
        let reply = HostToolOutput::text("done").into_reply();
        assert_eq!(
            reply,
            forge_primitives::host_tools::HostToolReply {
                content: vec![forge_primitives::host_tools::HostToolContentBlock::Text {
                    text: "done".to_owned(),
                }],
                is_error: false,
            },
        );
        assert!(HostToolOutput::error("nope").into_reply().is_error);
    }

    /// An image's bytes cross base64-encoded in the wire's own image block,
    /// with the mime type beside them.
    #[test]
    fn an_image_output_becomes_a_base64_image_reply() {
        let output = HostToolOutput {
            blocks: vec![
                HostToolBlock::Text("see below".to_owned()),
                HostToolBlock::Image {
                    mime_type: "image/png".to_owned(),
                    data: vec![0x00, 0xff, 0x10],
                },
            ],
            is_error: false,
        };
        let reply = output.into_reply();
        assert_eq!(
            reply.content,
            vec![
                forge_primitives::host_tools::HostToolContentBlock::Text {
                    text: "see below".to_owned(),
                },
                forge_primitives::host_tools::HostToolContentBlock::Image {
                    data: "AP8Q".to_owned(),
                    mime_type: "image/png".to_owned(),
                },
            ],
        );
    }

    struct Echo {
        name: &'static str,
        answer: &'static str,
    }

    impl HostTool for Echo {
        fn name(&self) -> &str {
            self.name
        }

        fn description(&self) -> &'static str {
            "an echo for the dispatch test"
        }

        fn input_schema(&self) -> Value {
            json!({ "type": "object", "properties": {} })
        }

        fn call(&self, _input: Value) -> BoxFuture<'_, HostToolOutput> {
            Box::pin(async move { HostToolOutput::text(self.answer) })
        }
    }

    /// The list advertises each tool deferred and answers only the names it
    /// carries, handing the claimed one its input.
    #[tokio::test]
    async fn a_tool_list_answers_only_its_own_names() {
        let list = ToolList::new(vec![
            Arc::new(Echo { name: "a__one", answer: "first" }) as Arc<dyn HostTool>,
            Arc::new(Echo { name: "b__two", answer: "second" }),
        ]);

        let specs = list.tools();
        assert_eq!(
            specs.iter().map(|spec| spec.name.as_str()).collect::<Vec<_>>(),
            ["a__one", "b__two"],
        );
        assert!(specs.iter().all(|spec| spec.deferred), "every spec is deferred");

        let claimed = list
            .call("b__two", json!({}))
            .await
            .expect("the second tool owns this name")
            .expect("the echo answers");
        assert_eq!(claimed, HostToolOutput::text("second"));
        assert!(list.call("nobody__owns_this", json!({})).await.is_none());
    }
}
