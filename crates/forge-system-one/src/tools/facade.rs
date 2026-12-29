//! `SystemOneFacade` - the seam between the systemone tools and the
//! boot-built decision client. Production holds the client directly
//! (asking needs nothing else of a host); the mock records calls
//! and answers canned outcomes for tool tests.

use std::sync::Arc;

use crate::{AskOutcome, Question, SystemOneClient, SystemOneError};

/// The systemone tools' view: one question, one typed answer.
#[async_trait::async_trait]
pub trait SystemOneFacade: Send + Sync {
    async fn ask(
        &self,
        state: serde_json::Value,
        question: Question,
    ) -> Result<AskOutcome, SystemOneError>;
}

/// Production facade: straight to the boot-built client.
pub struct ProdSystemOneFacade {
    client: Arc<SystemOneClient>,
}

impl ProdSystemOneFacade {
    pub fn new(client: Arc<SystemOneClient>) -> Self {
        Self { client }
    }

    pub fn into_arc(self) -> Arc<dyn SystemOneFacade> {
        Arc::new(self)
    }
}

#[async_trait::async_trait]
impl SystemOneFacade for ProdSystemOneFacade {
    async fn ask(
        &self,
        state: serde_json::Value,
        question: Question,
    ) -> Result<AskOutcome, SystemOneError> {
        self.client.ask(&state, &question).await
    }
}

/// A facade for a workspace with no `[systemone]` section: the family still
/// advertises its tools, and every call answers the not-configured refusal.
#[derive(Default)]
pub struct UnavailableSystemOne;

impl UnavailableSystemOne {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait::async_trait]
impl SystemOneFacade for UnavailableSystemOne {
    async fn ask(
        &self,
        _state: serde_json::Value,
        _question: Question,
    ) -> Result<AskOutcome, SystemOneError> {
        Err(SystemOneError::NotConfigured)
    }
}

#[cfg(any(test, feature = "testing"))]
#[derive(Default)]
pub struct MockSystemOneFacade {
    pub result: parking_lot::Mutex<Option<Result<AskOutcome, SystemOneError>>>,
    pub calls: parking_lot::Mutex<Vec<(serde_json::Value, Question)>>,
}

#[cfg(any(test, feature = "testing"))]
impl MockSystemOneFacade {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn into_arc(self) -> Arc<dyn SystemOneFacade> {
        Arc::new(self)
    }
}

#[cfg(any(test, feature = "testing"))]
#[async_trait::async_trait]
impl SystemOneFacade for MockSystemOneFacade {
    async fn ask(
        &self,
        state: serde_json::Value,
        question: Question,
    ) -> Result<AskOutcome, SystemOneError> {
        self.calls.lock().push((state, question));
        self.result.lock().clone().unwrap_or_else(default_outcome)
    }
}

#[cfg(any(test, feature = "testing"))]
fn default_outcome() -> Result<AskOutcome, SystemOneError> {
    Ok(AskOutcome {
        model: "test-model".to_owned(),
        answer: crate::Answer::Noul { noul: 0.5 },
        usage: Some(crate::Usage { input_tokens: 1, output_tokens: 1, cost: None }),
    })
}
