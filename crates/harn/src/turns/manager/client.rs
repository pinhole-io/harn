use super::*;

impl ConversationManager {
    /// Create a conversation rooted at `workspace` when the editor supplied one.
    pub(crate) async fn create_with_client(
        &self,
        visibility: ConversationVisibility,
        origin: ConversationOrigin,
        workspace: Option<PathBuf>,
        offer: ClientOffer,
    ) -> Result<Arc<TurnHub>, ConversationManagerError> {
        self.ensure_enabled()?;
        if !offer.mcp.is_empty() && !self.delegate_client {
            return Err(ConversationManagerError::Invalid);
        }
        let workspace = workspace.unwrap_or_else(|| PathBuf::from(&self.cwd));
        let cwd = workspace.to_string_lossy().into_owned();
        let mut runtimes = self.runtimes.lock().await;
        if self.occupied(&runtimes).await >= MAX_LOADED_CONVERSATIONS {
            return Err(ConversationManagerError::Capacity);
        }
        let mut session = if self.durable {
            Conversation::disk_with_origin(&self.root, &cwd, visibility, origin)
        } else {
            Conversation::memory_with_origin(&cwd, visibility, origin)
        };
        session
            .persist_header()
            .map_err(|_| ConversationManagerError::Build)?;
        let id = session.id().to_string();
        let runtime = self
            .build_runtime(session_handle(session), &HARN, &workspace, &offer)
            .await
            .map_err(|_| ConversationManagerError::Build)?;
        runtimes.insert(id, Arc::clone(&runtime));
        Ok(runtime)
    }

    /// Load a conversation and attach editor capabilities when the runtime is idle.
    pub(crate) async fn open_with_client(
        &self,
        id: &str,
        offer: ClientOffer,
    ) -> Result<Arc<TurnHub>, ConversationManagerError> {
        self.ensure_enabled()?;
        if !valid_conversation_id(id) {
            return Err(ConversationManagerError::NotFound);
        }
        if !offer.mcp.is_empty() && !self.delegate_client {
            return Err(ConversationManagerError::Invalid);
        }
        let runtimes = self.runtimes.lock().await;
        if let Some(runtime) = runtimes.get(id).cloned() {
            if !offer.attaches() {
                return Ok(runtime);
            }
            drop(runtimes);
            if !runtime.is_idle().await {
                return Err(ConversationManagerError::Busy);
            }
            self.runtimes.lock().await.remove(id);
            runtime.shutdown().await;
        } else {
            drop(runtimes);
        }
        if let Some(runtime) = self.runtimes.lock().await.get(id).cloned() {
            return Ok(runtime);
        }
        let session = Conversation::load_any(&self.root, id)
            .or_else(|| Conversation::load_by_id(&self.root, &self.cwd, id))
            .ok_or(ConversationManagerError::NotFound)?;
        let workspace = self.workspace_of(&session)?;
        self.reserve_runtime(id).await?;
        let runtime = match self
            .build_runtime(session_handle(session), &HARN, &workspace, &offer)
            .await
        {
            Ok(runtime) => runtime,
            Err(_) => {
                self.release_runtime(id).await;
                return Err(ConversationManagerError::Build);
            }
        };
        self.publish_runtime(id.to_string(), Arc::clone(&runtime))
            .await;
        Ok(runtime)
    }
}
