//! Host-native tool wire shapes: the host declares its native tool catalogue
//! in the initialize control request and answers host_tool_call requests.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One host-native tool as the host declares it at initialize.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostToolDecl {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    /// Deferred behind ToolSearch: withheld from the wire until fetched.
    #[serde(default)]
    pub deferred: bool,
}

/// The `hostTools` field of the initialize control request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostToolsDeclaration {
    /// Instructions rendered in the environment instructions slot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    pub tools: Vec<HostToolDecl>,
}

/// One content block of a host tool call's answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HostToolContentBlock {
    Text {
        text: String,
    },
    Image {
        data: String,
        #[serde(rename = "mimeType")]
        mime_type: String,
    },
}

/// The `response` body of a host_tool_call control response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostToolReply {
    pub content: Vec<HostToolContentBlock>,
    #[serde(default)]
    pub is_error: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Absent `instructions` is omitted from the wire rather than written as
    /// `null`, and a set one rides as a string.
    #[test]
    fn host_tools_declaration_omits_absent_instructions() {
        let absent = HostToolsDeclaration { instructions: None, tools: Vec::new() };
        let wire = serde_json::to_value(&absent).expect("the declaration encodes");
        assert!(
            wire.get("instructions").is_none(),
            "an absent instructions field must be omitted, not null: {wire}"
        );
        let back: HostToolsDeclaration =
            serde_json::from_value(json!({ "tools": [] })).expect("an absent instructions decodes");
        assert_eq!(back.instructions, None);

        let present =
            HostToolsDeclaration { instructions: Some("x".to_owned()), tools: Vec::new() };
        let wire = serde_json::to_value(&present).expect("the declaration encodes");
        assert_eq!(wire["instructions"], "x");
    }

    /// A reply round-trips text and image blocks, with the image carrying
    /// the wire's camelCase `mimeType` key and `is_error` defaulting false.
    #[test]
    fn host_tool_reply_round_trips_text_and_image_blocks() {
        let reply = HostToolReply {
            content: vec![
                HostToolContentBlock::Text { text: "done".to_owned() },
                HostToolContentBlock::Image {
                    data: "AP8Q".to_owned(),
                    mime_type: "image/png".to_owned(),
                },
            ],
            is_error: false,
        };
        let wire = serde_json::to_value(&reply).expect("the reply encodes");
        assert_eq!(wire["content"][0], json!({ "type": "text", "text": "done" }));
        assert_eq!(
            wire["content"][1],
            json!({ "type": "image", "data": "AP8Q", "mimeType": "image/png" }),
        );
        let back: HostToolReply = serde_json::from_value(wire).expect("the reply decodes");
        assert_eq!(back, reply);

        let defaulted: HostToolReply = serde_json::from_value(json!({
            "content": [{ "type": "text", "text": "ok" }]
        }))
        .expect("is_error defaults");
        assert!(!defaulted.is_error);
    }
}
