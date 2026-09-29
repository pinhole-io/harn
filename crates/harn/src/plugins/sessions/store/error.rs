/// Failure while reading or writing a session. Client text stays static.
#[derive(Debug, thiserror::Error)]
pub(crate) enum SessionError {
    /// The entry id is not in this session.
    #[error("entry not found")]
    NotFound,
    /// The file is at `MAX_SESSION_BYTES`.
    #[error("session file is full")]
    TooLarge,
    /// A line could not be parsed. Further appends are refused.
    #[error("session file is corrupt")]
    Corrupt,
    /// Compaction has no older messages to replace.
    #[error("nothing to compact")]
    NothingToCompact,
    /// The file could not be written.
    #[error("failed to store the session")]
    Store,
}

impl SessionError {
    /// Short reason safe to store on the event bus.
    pub(crate) fn client_reason(&self) -> &'static str {
        match self {
            Self::NotFound => "entry not found",
            Self::TooLarge => "session file is full",
            Self::Corrupt => "session file is corrupt",
            Self::NothingToCompact => "nothing to compact",
            Self::Store => "failed to store the session",
        }
    }
}
