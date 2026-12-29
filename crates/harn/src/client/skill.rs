use super::event_format::one_line;
use super::*;

/// List skill ids and descriptions.
pub async fn fetch_skills(base_url: &str) -> Result<String, ClientError> {
    tracing::debug!(path = "/v1/skills", "client request");
    let url = endpoint(base_url, "/v1/skills")?;
    let response = short_client()?
        .get(url)?
        .header("accept", PROTOBUF_CONTENT_TYPE)
        .send()
        .await
        .map_err(request_error)?;
    let (status, bytes) = read_limited(response, harn_protocol::MAX_FRAME_LEN).await?;
    if !status.is_success() {
        return Err(status_error(status.as_u16(), &bytes));
    }
    let list = decode_message::<v1::SkillList>(&bytes)?;
    if list.skills.is_empty() {
        return Ok("No skills".to_string());
    }
    Ok(list
        .skills
        .into_iter()
        .map(|skill| {
            let tier = skill_tier_label(skill.tier);
            if skill.description.is_empty() {
                format!("/{}  [{tier}]", one_line(&skill.id))
            } else {
                format!(
                    "/{}  {}  [{tier}]",
                    one_line(&skill.id),
                    one_line(&skill.description)
                )
            }
        })
        .collect::<Vec<_>>()
        .join("\n"))
}

/// Print one skill body and tier.
pub async fn fetch_skill(base_url: &str, id: &str) -> Result<String, ClientError> {
    let path = format!("/v1/skills/{}", encode_path_segment(id));
    tracing::debug!(path = %path, "client request");
    let url = endpoint(base_url, &path)?;
    let response = short_client()?
        .get(url)?
        .header("accept", PROTOBUF_CONTENT_TYPE)
        .send()
        .await
        .map_err(request_error)?;
    let (status, bytes) = read_limited(response, harn_protocol::MAX_FRAME_LEN).await?;
    if !status.is_success() {
        return Err(status_error(status.as_u16(), &bytes));
    }
    let detail = decode_message::<v1::SkillDetail>(&bytes)?;
    Ok(format!(
        "id={} tier={}\ndescription={}\n\n{}",
        one_line(&detail.id),
        skill_tier_label(detail.tier),
        one_line(&detail.description),
        detail.body.trim_end()
    ))
}

/// Create or replace a skill at one tier.
pub async fn put_skill(
    base_url: &str,
    id: &str,
    tier: SkillTierArg,
    description: &str,
    body: &str,
) -> Result<String, ClientError> {
    let path = format!("/v1/skills/{}", encode_path_segment(id));
    tracing::debug!(path = %path, "client request");
    let url = endpoint(base_url, &path)?;
    let request = v1::SkillUpsert {
        description: description.to_string(),
        body: body.to_string(),
        tier: tier.to_proto() as i32,
    };
    let response = short_client()?
        .put(url)?
        .header("content-type", PROTOBUF_CONTENT_TYPE)
        .header("accept", PROTOBUF_CONTENT_TYPE)
        .body(request.encode_to_vec())
        .send()
        .await
        .map_err(request_error)?;
    let (status, bytes) = read_limited(response, harn_protocol::MAX_FRAME_LEN).await?;
    if !status.is_success() {
        return Err(status_error(status.as_u16(), &bytes));
    }
    let result = decode_message::<v1::SkillWriteResult>(&bytes)?;
    Ok(format!(
        "saved={} tier={}",
        result.saved,
        skill_tier_label(result.tier)
    ))
}

/// Delete a skill at one tier.
pub async fn delete_skill(
    base_url: &str,
    id: &str,
    tier: SkillTierArg,
) -> Result<String, ClientError> {
    let path = format!(
        "/v1/skills/{}?tier={}",
        encode_path_segment(id),
        tier.as_str()
    );
    tracing::debug!(path = %path, "client request");
    let url = endpoint(base_url, &path)?;
    let response = short_client()?
        .delete(url)?
        .send()
        .await
        .map_err(request_error)?;
    let (status, bytes) = read_limited(response, harn_protocol::MAX_FRAME_LEN).await?;
    if status.as_u16() == 204 {
        return Ok(format!(
            "deleted id={} tier={}",
            one_line(id),
            tier.as_str()
        ));
    }
    if !status.is_success() {
        return Err(status_error(status.as_u16(), &bytes));
    }
    Ok(format!(
        "deleted id={} tier={}",
        one_line(id),
        tier.as_str()
    ))
}

pub(super) fn skill_tier_label(tier: i32) -> &'static str {
    if tier == v1::SkillTier::User as i32 {
        "user"
    } else if tier == v1::SkillTier::Project as i32 {
        "project"
    } else {
        "builtin"
    }
}

pub(super) fn encode_path_segment(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            _ => {
                use std::fmt::Write as _;
                let _ = write!(out, "%{byte:02X}");
            }
        }
    }
    out
}

/// Print the active session id, leaf, and entry count.
pub async fn fetch_session(base_url: &str) -> Result<String, ClientError> {
    tracing::debug!(path = "/v1/session", "client request");
    let url = endpoint(base_url, "/v1/session")?;
    let response = short_client()?
        .get(url)?
        .header("accept", PROTOBUF_CONTENT_TYPE)
        .send()
        .await
        .map_err(request_error)?;
    let (status, bytes) = read_limited(
        response,
        usize::try_from(crate::plugins::sessions::MAX_SESSION_BYTES).unwrap_or(usize::MAX),
    )
    .await?;
    if !status.is_success() {
        return Err(status_error(status.as_u16(), &bytes));
    }
    let snapshot = decode_message::<v1::SessionSnapshot>(&bytes)?;
    Ok(format!(
        "session_id={} leaf_id={} entries={}",
        one_line(&snapshot.id),
        one_line(&snapshot.leaf_id),
        snapshot.entries.len()
    ))
}
