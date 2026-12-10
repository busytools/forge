//! Image-attachment wire-shape types + validation, shared between
//! forge-agent and a view.

use serde::{Deserialize, Serialize};

use crate::content::ContentBlock;
use crate::messages::Extras;

/// MIME types the Anthropic Vision API accepts as image attachments.
pub const SUPPORTED_IMAGE_MIME_TYPES: &[&str] =
    &["image/png", "image/jpeg", "image/gif", "image/webp"];

/// A pending image attachment: base64-encoded data and its MIME type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageAttachment {
    pub data: String,
    pub mime_type: String,
}

impl ImageAttachment {
    /// The source object the model receives, payload included.
    fn source(&self) -> serde_json::Value {
        let mut source = serde_json::Map::new();
        source.insert("type".to_owned(), serde_json::Value::String("base64".to_owned()));
        source.insert("media_type".to_owned(), serde_json::Value::String(self.mime_type.clone()));
        source.insert("data".to_owned(), serde_json::Value::String(self.data.clone()));
        serde_json::Value::Object(source)
    }

    /// The content block the CLI receives, payload included.
    pub fn wire_block(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "image",
            "source": self.source(),
        })
    }

    /// The content block a view draws.
    ///
    /// **The payload rides**, because the turn's attachment row opens onto the
    /// picture it draws - the same click-to-expand shape a tool result's image
    /// already crosses as. The block therefore costs what a tool result's image
    /// costs: its base64 is re-served with every read of the row, which is the
    /// price of a row that can show the picture at all.
    pub fn display_block(&self) -> ContentBlock {
        ContentBlock::Image { source: self.source(), extras: Extras::new() }
    }
}

/// The image blocks a prompt's attachments draw as: the ones the sender would
/// keep, in the order they were sent, each carrying its mime and its payload.
pub fn display_blocks(images: &[ImageAttachment]) -> Vec<ContentBlock> {
    images
        .iter()
        .filter(|image| validate_image(&image.data, &image.mime_type).is_ok())
        .map(ImageAttachment::display_block)
        .collect()
}

/// The bytes a base64 payload stands for: four characters carry three, and
/// padding is not a byte.
pub fn payload_bytes(data: &str) -> u64 {
    let padding = if data.ends_with("==") { 2 } else { u64::from(data.ends_with('=')) };
    (data.len() as u64 * 3 / 4).saturating_sub(padding)
}

/// Returns `true` if `mime_type` is a supported image MIME type.
pub fn is_supported_image_type(mime_type: &str) -> bool {
    SUPPORTED_IMAGE_MIME_TYPES.contains(&mime_type)
}

/// Returns `true` if `data` is non-empty, correctly padded, and decodes
/// as valid standard base64.
pub fn is_valid_base64(data: &str) -> bool {
    use base64::Engine as _;
    if data.is_empty() {
        return false;
    }
    let clean = data.trim();
    if !clean.len().is_multiple_of(4) {
        return false;
    }
    base64::engine::general_purpose::STANDARD.decode(clean).is_ok()
}

/// Validate an image attachment before sending to the API.
///
/// # Errors
///
/// Returns a human-readable description of the first failure: unsupported
/// MIME type or invalid base64.
pub fn validate_image(data: &str, mime_type: &str) -> Result<(), String> {
    if !is_supported_image_type(mime_type) {
        return Err(format!(
            "unsupported image type \"{mime_type}\"; expected one of: {}",
            SUPPORTED_IMAGE_MIME_TYPES.join(", ")
        ));
    }
    if !is_valid_base64(data) {
        return Err("image data is not valid base64".to_owned());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// **The sender's block carries the payload.** A block without `data`
    /// still names an image, so the model reads a picture it was sent no bytes
    /// for - and nothing else in the suite reads this shape.
    #[test]
    fn the_wire_block_carries_the_base64_payload() {
        let image =
            ImageAttachment { data: "iVBORw0KGgo=".to_owned(), mime_type: "image/png".to_owned() };
        assert_eq!(
            image.wire_block(),
            serde_json::json!({
                "type": "image",
                "source": {
                    "type": "base64",
                    "media_type": "image/png",
                    "data": "iVBORw0KGgo=",
                },
            }),
            "the block the CLI receives keeps the payload it was sent",
        );
    }

    /// **The display block carries it too**, because the turn's attachment
    /// row opens onto the picture the payload draws - the same click-to-expand
    /// shape a tool result's image already crosses as. A block stripped to its
    /// mime and size draws a line that opens onto nothing.
    #[test]
    fn the_display_block_carries_the_base64_payload() {
        let image =
            ImageAttachment { data: "iVBORw0KGgo=".to_owned(), mime_type: "image/png".to_owned() };
        let ContentBlock::Image { source, extras } = image.display_block() else {
            panic!("an image attachment's display block is an image");
        };
        assert_eq!(
            source,
            serde_json::json!({
                "type": "base64",
                "media_type": "image/png",
                "data": "iVBORw0KGgo=",
            }),
            "the block a view draws keeps the payload, for the picture its row opens",
        );
        assert!(extras.is_empty(), "and no measured size stands in for it");
    }
}
