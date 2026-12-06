//! Agent credential authentication (`Authorization: Bearer kac_<id>.<secret>`).

use crate::error::{ApiErr, ApiResult};
use crate::state::Shared;
use crate::util::{ct_eq, sha256_hex};
use axum::http::{HeaderMap, header};
use keepnet_proto::ErrorCode;
use rusqlite::OptionalExtension;

/// An authenticated, non-revoked node.
#[derive(Debug, Clone)]
pub struct NodeAuth {
    pub id: String,
    pub name: String,
}

pub const CREDENTIAL_PREFIX: &str = "kac_";

pub fn bearer(headers: &HeaderMap) -> Option<&str> {
    let v = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = v.split_once(' ')?;
    scheme
        .eq_ignore_ascii_case("bearer")
        .then(|| token.trim())
        .filter(|t| !t.is_empty())
}

/// Builds a credential string for a node id and secret.
pub fn make_credential(node_id: &str, secret: &str) -> String {
    format!("{CREDENTIAL_PREFIX}{node_id}.{secret}")
}

/// Checks the bearer credential against the stored hash. Unknown, malformed
/// and revoked credentials all answer the same 401.
pub async fn authenticate(state: &Shared, headers: &HeaderMap) -> ApiResult<NodeAuth> {
    let denied = || ApiErr::new(ErrorCode::Unauthorized, "invalid agent credential");
    let credential = bearer(headers).ok_or_else(denied)?;
    let rest = credential
        .strip_prefix(CREDENTIAL_PREFIX)
        .ok_or_else(denied)?;
    let (node_id, _secret) = rest.split_once('.').ok_or_else(denied)?;
    let node_id = node_id.to_string();
    let query_id = node_id.clone();
    let presented = sha256_hex(credential);
    let row: Option<(String, String, Option<i64>)> = state
        .db
        .call(move |c| {
            c.query_row(
                "SELECT name, credential_hash, revoked_at FROM nodes WHERE id = ?1",
                [&query_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
        })
        .await?;
    match row {
        Some((name, hash, None)) if ct_eq(&hash, &presented) => Ok(NodeAuth { id: node_id, name }),
        _ => Err(denied()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bearer_parsing() {
        let mut h = HeaderMap::new();
        assert!(bearer(&h).is_none());
        h.insert(header::AUTHORIZATION, "Bearer kac_x.y".parse().unwrap());
        assert_eq!(bearer(&h), Some("kac_x.y"));
        h.insert(header::AUTHORIZATION, "bearer  tok ".parse().unwrap());
        assert_eq!(bearer(&h), Some("tok"));
        h.insert(header::AUTHORIZATION, "Basic abc".parse().unwrap());
        assert!(bearer(&h).is_none());
        assert_eq!(make_credential("id", "s"), "kac_id.s");
    }
}
