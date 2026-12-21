//! The document family's production facade: the workspace's own read and
//! parked ask, behind the seam the moved tool calls. The tool and its seam
//! live in `forge_tools::documents`; the mock and the tool tests live there
//! too.

use std::sync::Arc;

use async_trait::async_trait;
use forge_primitives::SessionSlot;
use forge_primitives::document::DocumentHandOffEnding;
use forge_tools::documents::facade::DocumentFacade;

use crate::workspace::Workspace;

/// Production impl: the workspace's own read and parked ask.
pub struct ProdDocumentFacade {
    workspace: std::sync::Weak<Workspace>,
}

impl ProdDocumentFacade {
    pub fn from_workspace(workspace: &Arc<Workspace>) -> Arc<dyn DocumentFacade> {
        Arc::new(Self { workspace: Arc::downgrade(workspace) })
    }
}

#[async_trait]
impl DocumentFacade for ProdDocumentFacade {
    async fn hand_off(
        &self,
        seat: &SessionSlot,
        path: &str,
        reviewable: bool,
        reason: &str,
    ) -> Result<(String, DocumentHandOffEnding), String> {
        let Some(workspace) = self.workspace.upgrade() else {
            return Err("the workspace went away before the document was handed".to_owned());
        };
        workspace.hand_off_document(seat, path, reviewable, reason).await
    }
}
