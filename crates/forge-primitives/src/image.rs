//! Image-attachment wire-shape type, the block the CLI receives.

use serde::{Deserialize, Serialize};

/// A pending image attachment: base64-encoded data and its MIME type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageAttachment {
    pub data: String,
    pub mime_type: String,
}

impl ImageAttachment {
    /// The source object the model receives, payload included.
    ///
    /// The key order is the reference CLI's emitted order (`type`, `data`,
    /// `media_type`); `serde_json`'s `preserve_order` feature keeps it.
    pub(crate) fn source(&self) -> serde_json::Value {
        let mut source = serde_json::Map::new();
        source.insert("type".to_owned(), serde_json::Value::String("base64".to_owned()));
        source.insert("data".to_owned(), serde_json::Value::String(self.data.clone()));
        source.insert("media_type".to_owned(), serde_json::Value::String(self.mime_type.clone()));
        serde_json::Value::Object(source)
    }

    /// The content block the CLI receives, payload included.
    pub fn wire_block(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "image",
            "source": self.source(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// **The sender's block carries the payload.** A block without `data`
    /// still names an image, so the model reads a picture it was sent no bytes
    /// for - and nothing else in the suite reads this shape. The serialized
    /// byte order is pinned against the reference CLI's emission
    /// (`type`, `data`, `media_type`); `serde_json::Value` equality ignores
    /// key order, so the check compares the serialized string.
    #[test]
    fn the_wire_block_carries_the_base64_payload() {
        let image =
            ImageAttachment { data: "iVBORw0KGgo=".to_owned(), mime_type: "image/png".to_owned() };
        assert_eq!(
            serde_json::to_string(&image.wire_block()).unwrap(),
            r#"{"type":"image","source":{"type":"base64","data":"iVBORw0KGgo=","media_type":"image/png"}}"#,
            "the block the CLI receives keeps the payload it was sent, in the CLI's key order",
        );
    }
}
