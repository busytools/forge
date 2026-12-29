//! System One decision-model client: typed questions in, probabilities
//! out. One endpoint and one model per `[systemone]` config section.
//!
//! A leaf, but for `forge-tools`: [`tools`] is the crate's own host-native
//! tool family - the decision tools, the facade trait, and that trait's
//! production implementation (the workspace constructs it over the
//! boot-built client). The host-tool seam is the one thing the family
//! crosses on.

pub mod client;
pub mod config;
pub mod error;
#[cfg(test)]
pub(crate) mod test_support;
pub mod tools;
pub mod wire;

pub use client::SystemOneClient;
pub use config::{SystemOneConfig, SystemOneSection};
pub use error::SystemOneError;
pub use wire::{Answer, AskOutcome, NoulCriteria, Question, Usage};
