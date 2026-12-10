//! App-level error enum: the `forge` binary maps a boot failure carrying one
//! to an exit code and the words it prints before exiting.

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AppError {
    #[error("Agent bridge connection failed")]
    ConnectionFailed,
}

impl AppError {
    pub const CONNECTION_FAILED_EXIT_CODE: i32 = 22;

    pub fn exit_code(&self) -> i32 {
        match self {
            Self::ConnectionFailed => Self::CONNECTION_FAILED_EXIT_CODE,
        }
    }

    pub fn user_message(&self) -> &'static str {
        match self {
            Self::ConnectionFailed => {
                "Failed to establish or maintain the Agent SDK bridge connection."
            }
        }
    }
}
