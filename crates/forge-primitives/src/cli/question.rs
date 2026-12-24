//! The `AskUserQuestion` tool's wire shape: the input the CLI accepts and
//! the answer fields the permission response carries back.
//!
//! The wire keys are the CLI's own: `multiSelect` is camelCase, options are
//! identified by `label` (not an id), and `answers` and `annotations` are
//! keyed by the question text. Forge's UI-side `question` module models the
//! same ask with its own ids; the mapping between the two lives at the app
//! boundary.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::cli::messages::Extras;

/// The sentinel answer that means "notes only".
pub const NOTES_ONLY: &str = "(notes only)";

/// The `AskUserQuestion` tool input.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AskQuestionInput {
    /// The questions to ask the user (1-4).
    pub questions: Vec<AskQuestion>,
    /// User answers collected by the permission component, keyed by the
    /// question text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answers: Option<AskAnswers>,
    /// Optional per-question annotations from the user, keyed by the
    /// question text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotations: Option<AskAnnotations>,
    /// Optional metadata for tracking and analytics.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<AskQuestionMetadata>,
    /// Free-form text the user typed instead of selecting a structured
    /// option, added to the input by the answer path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response: Option<String>,
    /// Set when the user asked for another round of questions.
    #[serde(default, rename = "followUp", skip_serializing_if = "Option::is_none")]
    pub follow_up: Option<bool>,
    /// Set when the dialog auto-resolved after this many milliseconds of
    /// idle.
    #[serde(default, rename = "afkTimeoutMs", skip_serializing_if = "Option::is_none")]
    pub afk_timeout_ms: Option<u64>,
    /// Fields of the input object the CLI strips, kept verbatim so a
    /// decode round-trips.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: Extras,
}

/// One question in an [`AskQuestionInput`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AskQuestion {
    /// The complete question to ask the user.
    pub question: String,
    /// A very short label displayed as a chip or tag.
    pub header: String,
    /// The available choices (2-4).
    pub options: Vec<AskQuestionOption>,
    /// Whether the user may select more than one option.
    #[serde(default, rename = "multiSelect")]
    pub multi_select: bool,
    /// Fields of the question object the CLI strips, kept verbatim so a
    /// decode round-trips.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: Extras,
}

/// One choice in an [`AskQuestion`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AskQuestionOption {
    /// The display text the user sees and selects.
    pub label: String,
    /// Explanation of what choosing this option means.
    pub description: String,
    /// Optional preview content rendered when the option is focused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
    /// Fields of the option object the CLI strips, kept verbatim so a
    /// decode round-trips.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: Extras,
}

/// A per-question answer: a single label or an array of labels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum AskAnswer {
    /// A single-select answer, a comma-joined multi-select answer, or the
    /// [`NOTES_ONLY`] sentinel.
    Single(String),
    /// A multi-select answer as the array of selected labels.
    Multiple(Vec<String>),
}

/// The answer map, keyed by the question text.
pub type AskAnswers = BTreeMap<String, AskAnswer>;

/// One question's annotation: the preview the user saw and any free-text
/// notes they added.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AskQuestionAnnotation {
    /// The preview content of the selected option, when the question used
    /// previews.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
    /// Free-text notes the user added to their selection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    /// Fields of the annotation object the CLI strips, kept verbatim so a
    /// decode round-trips.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: Extras,
}

/// The annotation map, keyed by the question text.
pub type AskAnnotations = BTreeMap<String, AskQuestionAnnotation>;

/// Optional metadata carried with the ask.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AskQuestionMetadata {
    /// Identifier for the source of the question, when one is recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Fields of the metadata object the CLI strips, kept verbatim so a
    /// decode round-trips.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: Extras,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn option(label: &str, description: &str, preview: Option<&str>) -> AskQuestionOption {
        AskQuestionOption {
            label: label.to_owned(),
            description: description.to_owned(),
            preview: preview.map(str::to_owned),
            extras: Extras::new(),
        }
    }

    fn prompt(questions: Vec<AskQuestion>) -> AskQuestionInput {
        AskQuestionInput {
            questions,
            answers: None,
            annotations: None,
            metadata: None,
            response: None,
            follow_up: None,
            afk_timeout_ms: None,
            extras: Extras::new(),
        }
    }

    #[test]
    fn the_prompt_shape_round_trips_with_multi_select_true_and_false() {
        let input = prompt(vec![
            AskQuestion {
                question: "Which features do you want?".to_owned(),
                header: "Features".to_owned(),
                options: vec![
                    option("Auth", "Sign-in flow", Some("preview")),
                    option("Billing", "Invoices", None),
                ],
                multi_select: true,
                extras: Extras::new(),
            },
            AskQuestion {
                question: "Which library?".to_owned(),
                header: "Library".to_owned(),
                options: vec![
                    option("Serde", "Data formats", None),
                    option("Tokio", "Async runtime", None),
                ],
                multi_select: false,
                extras: Extras::new(),
            },
        ]);
        let value = serde_json::to_value(&input).expect("serialize");
        assert_eq!(
            value,
            json!({
                "questions": [
                    {
                        "question": "Which features do you want?",
                        "header": "Features",
                        "options": [
                            {"label": "Auth", "description": "Sign-in flow", "preview": "preview"},
                            {"label": "Billing", "description": "Invoices"}
                        ],
                        "multiSelect": true
                    },
                    {
                        "question": "Which library?",
                        "header": "Library",
                        "options": [
                            {"label": "Serde", "description": "Data formats"},
                            {"label": "Tokio", "description": "Async runtime"}
                        ],
                        "multiSelect": false
                    }
                ]
            })
        );
        let decoded: AskQuestionInput = serde_json::from_value(value).expect("deserialize");
        assert_eq!(decoded, input);
        assert!(decoded.questions[0].multi_select);
        assert!(!decoded.questions[1].multi_select);
    }

    #[test]
    fn a_single_label_answer_round_trips() {
        let input: AskQuestionInput = serde_json::from_value(json!({
            "questions": [{
                "question": "Pick one?",
                "header": "Pick",
                "options": [
                    {"label": "A", "description": "first"},
                    {"label": "B", "description": "second"}
                ],
                "multiSelect": false
            }],
            "answers": {"Pick one?": "A"}
        }))
        .expect("deserialize");
        assert_eq!(
            input.answers.as_ref().and_then(|answers| answers.get("Pick one?")),
            Some(&AskAnswer::Single("A".to_owned()))
        );
        let value = serde_json::to_value(&input).expect("serialize");
        assert_eq!(value["answers"], json!({"Pick one?": "A"}));
        let decoded: AskQuestionInput = serde_json::from_value(value).expect("deserialize");
        assert_eq!(decoded, input);
    }

    #[test]
    fn a_multi_label_answer_round_trips() {
        let input: AskQuestionInput = serde_json::from_value(json!({
            "questions": [{
                "question": "Pick any?",
                "header": "Pick",
                "options": [
                    {"label": "A", "description": "first"},
                    {"label": "B", "description": "second"}
                ],
                "multiSelect": true
            }],
            "answers": {"Pick any?": ["A", "B"]}
        }))
        .expect("deserialize");
        assert_eq!(
            input.answers.as_ref().and_then(|answers| answers.get("Pick any?")),
            Some(&AskAnswer::Multiple(vec!["A".to_owned(), "B".to_owned()]))
        );
        let value = serde_json::to_value(&input).expect("serialize");
        assert_eq!(value["answers"], json!({"Pick any?": ["A", "B"]}));
        let decoded: AskQuestionInput = serde_json::from_value(value).expect("deserialize");
        assert_eq!(decoded, input);

        // The CLI also joins a multi-select answer into a comma-separated
        // string; that is an ordinary single-string value on the wire.
        let joined: AskQuestionInput = serde_json::from_value(json!({
            "questions": [{
                "question": "Pick any?",
                "header": "Pick",
                "options": [
                    {"label": "A", "description": "first"},
                    {"label": "B", "description": "second"}
                ],
                "multiSelect": true
            }],
            "answers": {"Pick any?": "A, B"}
        }))
        .expect("deserialize");
        assert_eq!(
            joined.answers.as_ref().and_then(|answers| answers.get("Pick any?")),
            Some(&AskAnswer::Single("A, B".to_owned()))
        );
    }

    #[test]
    fn a_notes_only_or_empty_answer_round_trips() {
        let input: AskQuestionInput = serde_json::from_value(json!({
            "questions": [{
                "question": "Pick one?",
                "header": "Pick",
                "options": [
                    {"label": "A", "description": "first"},
                    {"label": "B", "description": "second"}
                ],
                "multiSelect": false
            }],
            "answers": {"Pick one?": "(notes only)"},
            "annotations": {
                "Pick one?": {"preview": "shown", "notes": "I will decide later."}
            }
        }))
        .expect("deserialize");
        assert_eq!(
            input.answers.as_ref().and_then(|answers| answers.get("Pick one?")),
            Some(&AskAnswer::Single(NOTES_ONLY.to_owned()))
        );
        assert_eq!(
            input.annotations.as_ref().and_then(|annotations| annotations.get("Pick one?")),
            Some(&AskQuestionAnnotation {
                preview: Some("shown".to_owned()),
                notes: Some("I will decide later.".to_owned()),
                extras: Extras::new(),
            })
        );
        let value = serde_json::to_value(&input).expect("serialize");
        assert_eq!(value["answers"], json!({"Pick one?": "(notes only)"}));
        assert_eq!(
            value["annotations"],
            json!({"Pick one?": {"preview": "shown", "notes": "I will decide later."}})
        );
        let decoded: AskQuestionInput = serde_json::from_value(value).expect("deserialize");
        assert_eq!(decoded, input);

        let empty: AskQuestionInput = serde_json::from_value(json!({
            "questions": [{
                "question": "Pick one?",
                "header": "Pick",
                "options": [
                    {"label": "A", "description": "first"},
                    {"label": "B", "description": "second"}
                ],
                "multiSelect": false
            }],
            "answers": {}
        }))
        .expect("deserialize");
        assert!(empty.answers.as_ref().expect("answers").is_empty());
        let value = serde_json::to_value(&empty).expect("serialize");
        assert_eq!(value["answers"], json!({}));
        let decoded: AskQuestionInput = serde_json::from_value(value).expect("deserialize");
        assert_eq!(decoded, empty);
    }

    #[test]
    fn unknown_question_and_option_fields_round_trip() {
        let input: AskQuestionInput = serde_json::from_value(json!({
            "questions": [{
                "question": "Pick one?",
                "header": "Pick",
                "options": [
                    {"label": "A", "description": "first", "extra_option": 1},
                    {"label": "B", "description": "second"}
                ],
                "multiSelect": false,
                "extra_question": ["kept"]
            }]
        }))
        .expect("deserialize");
        let value = serde_json::to_value(&input).expect("serialize");
        assert_eq!(value["questions"][0]["extra_question"], json!(["kept"]));
        assert_eq!(value["questions"][0]["options"][0]["extra_option"], json!(1));
        let decoded: AskQuestionInput = serde_json::from_value(value).expect("deserialize");
        assert_eq!(decoded, input);
    }

    #[test]
    fn unknown_top_level_annotation_and_metadata_fields_round_trip() {
        let input: AskQuestionInput = serde_json::from_value(json!({
            "questions": [{
                "question": "Pick one?",
                "header": "Pick",
                "options": [
                    {"label": "A", "description": "first"},
                    {"label": "B", "description": "second"}
                ],
                "multiSelect": false
            }],
            "answers": {"Pick one?": "A"},
            "annotations": {"Pick one?": {"notes": "kept", "extra_annotation": true}},
            "metadata": {"source": "remember", "extra_metadata": {"trace": 1}},
            "extra_top_level": ["kept"]
        }))
        .expect("deserialize");
        let value = serde_json::to_value(&input).expect("serialize");
        assert_eq!(value["extra_top_level"], json!(["kept"]));
        assert_eq!(value["annotations"]["Pick one?"]["extra_annotation"], json!(true));
        assert_eq!(value["metadata"]["extra_metadata"], json!({"trace": 1}));
        let decoded: AskQuestionInput = serde_json::from_value(value).expect("deserialize");
        assert_eq!(decoded, input);
    }

    #[test]
    fn the_answer_fields_round_trip_under_their_wire_names() {
        let input = AskQuestionInput {
            questions: Vec::new(),
            answers: None,
            annotations: None,
            metadata: Some(AskQuestionMetadata {
                source: Some("remember".to_owned()),
                extras: Extras::new(),
            }),
            response: Some("use X".to_owned()),
            follow_up: Some(true),
            afk_timeout_ms: Some(5000),
            extras: Extras::new(),
        };
        let value = serde_json::to_value(&input).expect("serialize");
        assert_eq!(
            value,
            json!({
                "questions": [],
                "metadata": {"source": "remember"},
                "response": "use X",
                "followUp": true,
                "afkTimeoutMs": 5000
            })
        );
        let decoded: AskQuestionInput = serde_json::from_value(value).expect("deserialize");
        assert_eq!(decoded, input);
    }
}
