//! `forge-primitives` - types-only crate shared across forge crates.
//!
//! The workspace base crate. Holds every wire-shape type that
//! crosses any forge-* crate boundary, with **no** logic, I/O, or
//! async. Other crates depend on this; this depends on nothing
//! forge-shaped.
//!
//! The one exception is the ask seam ([`AskSource`], [`AskSink`]): two
//! traits with no state, no I/O and no async, kept here because the host
//! and every ask source must both name them and this is the one crate both
//! depend on.
//!
//! Module map:
//!
//! - [`messages`] - top-level stream-json shapes (`Message`,
//!   `AssistantEnvelope`, `Usage`, `RateLimit*`, `StopReason`,
//!   task-lifecycle variants).
//! - [`content`] - wire-side `ContentBlock` (Text, Thinking, ToolUse,
//!   ToolResult, server-tool, Image).
//! - [`public_types`] - public wire types: `McpServer*`,
//!   `McpStatusResponse`, `ContextUsage*`, `SDKSessionInfo`,
//!   `SessionMessage*`, `Sandbox*`, `StreamEvent`.
//! - [`control`] - the control protocol: `ControlRequest`,
//!   `ControlRequestKind`, `ControlResponse*` and `AllowBehavior`.
//! - [`host_tools`] - the host-native tool seam's wire shapes: the
//!   initialize `hostTools` declaration and a `host_tool_call`'s reply.
//! - [`codec`] - stream-json line encode / decode (`DecodedLine`,
//!   `decode_dispatch`, `encode_user_prompt*`).
//! - [`mcp_protocol`] - the JSON-RPC 2.0 MCP types (`JsonRpcRequest`,
//!   `JsonRpcResponse`, `JsonRpcResult`, `McpError`, `ToolDescription`).
//! - [`hooks`] - hook event data (`HookKind`, `HookContext`, 23
//!   `*Input` structs, 22 `*HookSpecificOutput` wrappers plus
//!   `PermissionRequestDecisionOutput`, `HookDecision` and the initialize
//!   `hooks` payload).
//! - [`permissions`] - permission decision data (`PermissionDecision`,
//!   `ToolPermissionContext`, `PermissionUpdate*`, `Permission*`).
//! - [`permission`] - `PermissionMode`.
//! - [`options`] - option-config enums shared between the SDK's
//!   `Options` builder and consumers (`SystemPromptKind`).
//! - [`runtime`] - live runtime state: mode/model state, available
//!   commands/agents/models, retry classification, terminal reasons.
//! - [`image`] - `ImageAttachment` and the block the CLI receives.
//! - [`ask_question`] - the `AskUserQuestion` tool's wire shape: the
//!   question input, answers and annotations.
//! - [`transcript_rows`] - forge's own transcript rows: the delivery record
//!   and the display/stamp helpers a view reads off a row.
//! - [`transcript`] - `SessionHistory`, `ConversationHistory`,
//!   `TranscriptSpan`, `TranscriptAnchor`.
//! - [`attachments`] - clipboard validation and display helpers.
//! - [`runtime_view`] - subagent cards, monitor records, session lifecycle,
//!   machine turns.
//! - [`command`] - `Command` enum (UI → agent channel envelope) + IDs.
//! - [`ids`] - `SessionId`, `ToolUseId`.
//! - [`session_update`] - wire-side support types for streaming session events
//!   (tool-call envelopes and the diffs they carry).
//! - [`permission_interaction`] - the shapes one permission interaction
//!   is made of: the request the CLI raises, the options it offers, and
//!   the answer a person gives (distinct from the wire-side decisions in
//!   [`permissions`]).
//! - [`question`] - forge's UI-side `AskUserQuestion` request/response
//!   shapes (distinct from the wire shape in [`ask_question`]).
//! - [`mcp_ui_sync`] - MCP UI events (`McpOperationError`).
//! - [`session_meta`] - `PromptChunk`.
//! - [`project_key`] - `ProjectKey`, the canonical on-disk project
//!   identity.
//! - [`handoff`] - one session swap: the record the swap signal carries, the
//!   brief a successor is given, and the numbers kept for tuning the trigger.
//! - [`settings`] - the effective-config document a server pushes: the
//!   areas, every key's value, and when an edit to it takes effect.
//! - [`socket_frames`] - the socket's binary frame tags shared by the server
//!   and the shell.
//! - [`biometric`] - one device's enrolment as a view draws it, its purposes,
//!   and the opaque blob a release hands back.
//!
//! Add a type here when 2+ forge crates need it. Never reach for
//! cross-crate `pub use` chains as a substitute.

pub mod account;
pub mod ask_question;
pub mod asks;
pub mod attachments;
pub mod background;
pub mod biometric;
pub mod browser;
pub mod call_output;
pub mod client;
pub mod cloud;
pub mod codec;
pub mod command;
pub mod content;
pub mod control;
pub mod cron;
pub mod document;
pub mod error;
pub mod git;
pub mod git_diff;
pub mod gotify;
pub mod handoff;
pub mod hooks;
pub mod host_tools;
pub mod ids;
pub mod image;
pub mod mcp_protocol;
pub mod mcp_ui_sync;
pub mod messages;
pub mod options;
pub mod permission;
pub mod permission_interaction;
pub mod permissions;
pub mod project_key;
pub mod public_types;
pub mod question;
pub mod review;
pub mod runtime;
pub mod runtime_view;
pub mod server;
pub mod session_meta;
pub mod session_slot;
pub mod session_update;
pub mod settings;
pub mod slack;
pub mod socket_frames;
pub mod tasks;
pub mod terminal;
pub mod threads;
pub mod token_usage;
pub mod transcript;
pub mod transcript_rows;
pub mod turn_error;
pub mod usage;
pub mod vault;

pub use account::ForgeAccountIdentity;
pub use ask_question::{
    AskAnnotations, AskAnswer, AskAnswers, AskQuestion, AskQuestionAnnotation, AskQuestionInput,
    AskQuestionMetadata, AskQuestionOption, NOTES_ONLY,
};
pub use asks::{Ask, AskSink, AskSource, PendingAsk, PendingInteractionKind};
pub use attachments::{
    SUPPORTED_IMAGE_MIME_TYPES, display_blocks, is_supported_image_type, is_valid_base64,
    payload_bytes, validate_image,
};
pub use call_output::CallOutput;
pub use client::ClientConfig;
pub use command::AgentCommand;
pub use content::ContentBlock;
pub use cron::{CronEntry, CronId, CronKind};
pub use error::AppError;
pub use gotify::{GotifyConfig, GotifyMessage, GotifySubscription};
pub use handoff::{
    HandoffBrief, HandoffCycle, HandoffGitState, HandoffReason, HandoffRecord, HandoffSection,
    HandoffSuccessor,
};
pub use hooks::{
    BaseHookInput, HookContext, HookDecision, HookKind, NotificationInput, PermissionRequestInput,
    PostToolUseFailureInput, PostToolUseInput, PreCompactInput, PreToolUseHookSpecificOutput,
    PreToolUseInput, StopInput, SubagentContext, SubagentStartInput, SubagentStopInput,
    UserPromptSubmitHookSpecificOutput, UserPromptSubmitInput,
};
pub use ids::{SessionId, ToolUseId};
pub use image::ImageAttachment;
pub use mcp_ui_sync::McpOperationError;
pub use messages::StopHookInfo;
pub use messages::WorkflowProgressEvent;
pub use messages::outbound::{
    AssistantFrame, CacheCreationUsage, ResultFrame, ServerToolUseUsage, StreamEventFrame,
    UsageCount, UsageDetails, UsageFrame, UserContent, UserFrame, UserMessageFrame,
};
pub use messages::{
    AssistantEnvelope, AssistantMessageError, Message, RateLimitInfo, RateLimitStatus,
    RateLimitType, StopReason, TaskNotificationStatus, TaskUsage, Usage, UserEnvelope,
    names_a_dispatch,
};
pub use options::SystemPromptKind;
pub use permission::PermissionMode;
pub use permission_interaction::{
    PermissionDisplay, PermissionOption, PermissionOutcome, PermissionRequest,
};
pub use permissions::{
    PermissionBehavior, PermissionDecision, PermissionRuleValue, PermissionUpdate,
    PermissionUpdateDestination, ToolPermissionContext,
};
pub use project_key::ProjectKey;
pub use public_types::{
    ContextUsageResponse, McpServerConfig, McpServerConnectionStatus, McpServerInfo,
    McpServerStatus, McpSetServersResponse, McpStatusResponse, McpToolAnnotations, McpToolInfo,
    SDKSessionInfo, SessionMessage, SessionMessageKind, StreamEvent,
};
pub use question::{
    QuestionAnnotation, QuestionOption, QuestionOutcome, QuestionPrompt, QuestionRequest,
};
pub use review::{
    ReviewAnchor, ReviewAuthor, ReviewComment, ReviewSet, ReviewSide, ReviewStatus, ReviewThread,
};
pub use runtime::{
    ApiRetryError, ApiRetryUpdate, AvailableAgent, AvailableCommand, AvailableModel, CurrentModel,
    EffortLevel, ModeInfo, ModeState, RuntimeSessionState, TerminalReason,
};
pub use runtime_view::{MonitorRecord, MonitorStatus, SessionLifecycleState};
pub use server::{DEFAULT_SERVER_PORT, ServerConfig};
pub use session_meta::PromptChunk;
pub use session_slot::SessionSlot;
pub use session_update::{ToolCall, ToolCallContent, ToolCallLocation, ToolCallStatus, ToolKind};
pub use settings::{
    EditKind, EffectClass, SettingKind, SettingsArea, SettingsDocument, SettingsEdit,
    SettingsEditOp, SettingsEditRequest, SettingsKey,
};
pub use tasks::{Task, TaskId, TaskStatus};
pub use threads::{
    FORGE_THREAD_TAG_PREFIX, ORCHESTRATOR_LABEL, ThreadLiveness, ThreadStatus, thread_tag,
};
pub use transcript::{ConversationHistory, SessionHistory, TranscriptAnchor, TranscriptSpan};
pub use turn_error::TurnErrorClass;
