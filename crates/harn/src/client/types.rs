use super::*;

pub(crate) async fn unattended_submit_conversation_ack(
    base_url: &str,
    conversation_id: &str,
    text: &str,
    source: &str,
) -> Result<CommandAck, ClientError> {
    tracing::debug!(%conversation_id, "client conversation command");
    let command = unattended_submit_command(new_command_id().as_str(), text, source);
    post_conversation_command(base_url, conversation_id, &command)
        .await
        .inspect_err(|err| log_client_failure("/v1/conversations/{id}/command", err))
}

/// Skill write target for CLI and HTTP clients.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum SkillTierArg {
    /// `$HARN_HOME/skills`
    User,
    /// `<workspace>/.harn/skills`
    Project,
}

impl SkillTierArg {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Project => "project",
        }
    }

    pub(crate) const fn to_proto(self) -> v1::SkillTier {
        match self {
            Self::User => v1::SkillTier::User,
            Self::Project => v1::SkillTier::Project,
        }
    }
}

impl std::str::FromStr for SkillTierArg {
    type Err = ();

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "user" => Ok(Self::User),
            "project" => Ok(Self::Project),
            _ => Err(()),
        }
    }
}

pub(super) enum ReadStop {
    One,
    Follow,
}

pub(super) struct AuthedClient {
    pub(super) inner: reqwest::Client,
}

impl AuthedClient {
    pub(super) fn get(
        &self,
        url: impl reqwest::IntoUrl,
    ) -> Result<reqwest::RequestBuilder, ClientError> {
        self.authed(self.inner.get(url))
    }

    pub(super) fn post(
        &self,
        url: impl reqwest::IntoUrl,
    ) -> Result<reqwest::RequestBuilder, ClientError> {
        self.authed(self.inner.post(url))
    }

    pub(super) fn put(
        &self,
        url: impl reqwest::IntoUrl,
    ) -> Result<reqwest::RequestBuilder, ClientError> {
        self.authed(self.inner.put(url))
    }

    pub(super) fn delete(
        &self,
        url: impl reqwest::IntoUrl,
    ) -> Result<reqwest::RequestBuilder, ClientError> {
        self.authed(self.inner.delete(url))
    }

    pub(super) fn authed(
        &self,
        builder: reqwest::RequestBuilder,
    ) -> Result<reqwest::RequestBuilder, ClientError> {
        let token = crate::server::auth::read_bearer()
            .map_err(|err| ClientError::Setup(err.to_string()))?;
        Ok(builder.header(reqwest::header::AUTHORIZATION, format!("Bearer {token}")))
    }
}
