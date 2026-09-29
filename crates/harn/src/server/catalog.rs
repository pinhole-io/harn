//! Model list from the Harn gateway.
//!
//! Loopback clients can call `GET /v1/models`, the same as the other routes.
//! Harn reads `SUPERGLUE_GATEWAY_KEY` and calls the gateway. The key is not logged.
//! A huge catalog is cut at [`MAX_MODELS`]. The body is model ids.

use serde_json::Value;

/// Gateway catalog. The host is the running Harn gateway.
const GATEWAY_MODELS: &str = "https://gateway.myharn.sh/v1/models";

const GATEWAY_KEY: &str = "SUPERGLUE_GATEWAY_KEY";

/// Most ids returned by one catalog call.
pub(crate) const MAX_MODELS: usize = 512;

/// Keep valid, unique ids. Stop at [`MAX_MODELS`].
pub(crate) fn model_ids(entries: &[Value]) -> Vec<String> {
    let mut out = Vec::new();
    for entry in entries {
        if out.len() == MAX_MODELS {
            break;
        }
        let Some(id) = entry.get("id").and_then(Value::as_str) else {
            continue;
        };
        if !crate::config::valid_model(id) || out.iter().any(|seen| seen == id) {
            continue;
        }
        out.push(id.to_string());
    }
    out
}

/// Ids from a gateway `{"data":[...]}` body.
pub(crate) fn ids_from_catalog(body: &Value) -> Result<Vec<String>, &'static str> {
    let Some(entries) = body.get("data").and_then(Value::as_array) else {
        return Err("model catalog failed");
    };
    Ok(model_ids(entries))
}

/// Fetch the catalog. The error string is safe to log.
pub(crate) async fn fetch_model_ids() -> Result<Vec<String>, String> {
    let key = gateway_key().map_err(str::to_string)?;
    let http = superglue::http::HttpClient::new(superglue::http::ClientConfig::default())
        .map_err(|err| crate::fault::safe_error(&err))?;
    let authorization = format!("Bearer {key}");
    let bytes = match http
        .get_with_headers(
            GATEWAY_MODELS,
            Some(&[("authorization", authorization.as_str())]),
        )
        .await
    {
        Ok(bytes) => bytes,
        Err(err) => return Err(safe_gateway_error(&err, &key)),
    };
    let body: Value = match serde_json::from_slice(&bytes) {
        Ok(body) => body,
        Err(_) => return Err("model catalog failed".to_string()),
    };
    ids_from_catalog(&body).map_err(str::to_string)
}

fn gateway_key() -> Result<String, &'static str> {
    match std::env::var(GATEWAY_KEY) {
        Ok(key) => {
            let key = key.trim().to_string();
            if key.is_empty() {
                Err("gateway key is missing")
            } else {
                Ok(key)
            }
        }
        Err(_) => Err("gateway key is missing"),
    }
}

fn safe_gateway_error(err: &impl std::fmt::Display, key: &str) -> String {
    let cleaned = err.to_string().replace(key, "");
    crate::fault::safe_error(&cleaned)
}

#[cfg(test)]
mod tests {
    use super::{MAX_MODELS, ids_from_catalog, model_ids, safe_gateway_error};
    use serde_json::json;

    #[test]
    fn model_ids_skip_bad_names_and_cap() {
        let mut entries = vec![
            json!({"id": "openai:ok"}),
            json!({"id": "bad name"}),
            json!({"id": "openai:ok"}),
            json!({"no": "id"}),
        ];
        for n in 0..600 {
            entries.push(json!({"id": format!("openai:m{n}")}));
        }
        let ids = model_ids(&entries);
        assert_eq!(ids.first().map(String::as_str), Some("openai:ok"));
        assert_eq!(ids.len(), MAX_MODELS);
        assert!(ids.iter().all(|id| !id.contains(' ')));
    }

    #[test]
    fn catalog_body_uses_the_data_array() {
        let body = json!({"object": "list", "data": [{"id": "openai:luna"}]});
        let ids = match ids_from_catalog(&body) {
            Ok(ids) => ids,
            Err(err) => panic!("{err}"),
        };
        assert_eq!(ids, vec!["openai:luna".to_string()]);
        assert!(ids_from_catalog(&json!({})).is_err());
    }

    #[test]
    fn a_gateway_error_drops_the_key() {
        let line = safe_gateway_error(&"upstream rejected test-secret-value", "test-secret-value");
        assert!(!line.contains("test-secret-value"));
    }
}
