//! Voice host-native tools - speak one utterance to the person listening to this seat
//! (`voice__say`).
//!
//! The tool is always offered, including when `[tts]` is switched off: an
//! agent's words become speech through it, never through the chat it writes,
//! and a disabled engine answers the refusal from the tool rather than
//! vanishing.

use std::sync::Arc;

use forge_tools::native::host::{HostTool, HostToolOutput};
use futures::future::BoxFuture;
use serde_json::Value;

use crate::SessionSlot;
use crate::mcp::HostToolSet;
use crate::voice::{SayError, VoiceService};

/// Attach `voice__say` to an existing [`HostToolSet`].
pub(crate) fn add_tools(
    builder: HostToolSet,
    voice: Arc<VoiceService>,
    slot: SessionSlot,
) -> HostToolSet {
    builder.tool(Say { voice, slot })
}

struct Say {
    voice: Arc<VoiceService>,
    slot: SessionSlot,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    text: String,
}

impl HostTool for Say {
    fn name(&self) -> &'static str {
        "voice__say"
    }

    fn description(&self) -> &'static str {
        "Speak one utterance to the person listening to this seat. While a listener is present, \
         call this with the substance of each user-facing message, phrased for the ear rather \
         than read from the page. Use it for anything they should hear; the text you write in \
         the chat is not spoken. Returns `spoken: queued` when the first audio renders, or `no \
         listener` when no client has voice on for this seat."
    }

    fn input_schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "text": {
                    "type": "string",
                    "description": "One utterance, typically a sentence or a short paragraph.",
                },
            },
            "required": ["text"],
            "additionalProperties": false,
        })
    }

    fn call(&self, input: Value) -> BoxFuture<'_, HostToolOutput> {
        Box::pin(async move {
            let Args { text } = match serde_json::from_value(input) {
                Ok(args) => args,
                Err(error) => {
                    return HostToolOutput::error(format!("invalid arguments: {error}"));
                }
            };
            if text.trim().is_empty() {
                return HostToolOutput::error("nothing to say: the utterance is empty");
            }
            match self.voice.say(&self.slot, text).await {
                Ok(()) => HostToolOutput::text("spoken: queued"),
                Err(SayError::NoListener) => HostToolOutput::text("no listener"),
                Err(error) => HostToolOutput::error(error.to_string()),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use forge_primitives::SessionSlot;
    use forge_tools::native::host::{HostTool, HostToolBlock, HostToolOutput};
    use forge_tts::Chunk;

    use super::Say;
    use crate::voice::{AudioSink, NoteDispatch, VoiceService, VoiceSettings};

    fn slot() -> SessionSlot {
        SessionSlot::new("Org", "project", "orchestrator")
    }

    struct SilentSink;
    impl AudioSink for SilentSink {
        fn push(&self, _seat: &SessionSlot, _chunk: Chunk) {}
    }

    struct SilentNotes;
    impl NoteDispatch for SilentNotes {
        fn note(&self, _seat: &SessionSlot, _text: &str) {}
    }

    fn service() -> Arc<VoiceService> {
        let loader = Arc::new(|| Err("no model loads in this test".to_owned()));
        Arc::new(VoiceService::new(
            loader,
            VoiceSettings::default(),
            Arc::new(SilentSink) as Arc<dyn AudioSink>,
            Arc::new(SilentNotes) as Arc<dyn NoteDispatch>,
        ))
    }

    async fn say(text: &str) -> HostToolOutput {
        Say { voice: service(), slot: slot() }.call(serde_json::json!({ "text": text })).await
    }

    #[tokio::test]
    async fn a_say_with_no_listener_answers_no_listener() {
        let output = say("Hello.").await;
        assert!(!output.is_error, "no listener is an answer, not a failure: {output:?}");
        let HostToolBlock::Text(text) = &output.blocks[0] else {
            panic!("the answer is a line of text");
        };
        assert_eq!(text, "no listener");
    }

    #[tokio::test]
    async fn an_empty_text_is_refused() {
        let output = say("   ").await;
        assert!(output.is_error, "an empty utterance is refused");
        let HostToolBlock::Text(text) = &output.blocks[0] else {
            panic!("the refusal is a line of text");
        };
        assert_eq!(text, "nothing to say: the utterance is empty");
    }

    #[test]
    fn the_description_carries_the_conversational_rule() {
        let description = Say { voice: service(), slot: slot() }.description().to_owned();
        assert!(
            description.contains(
                "While a listener is present, call this with the substance of each user-facing \
                 message, phrased for the ear rather than read from the page."
            ),
            "the tool description carries the voice-mode rule: {description}",
        );
    }
}
