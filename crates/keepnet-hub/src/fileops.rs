//! Shared plumbing for the file management endpoints (M4): sending an
//! `fs.write` request to a node and recording what happened in the audit
//! log. The endpoints live in `http::{fileops, trash, upload, text}`.

use crate::state::AppState;
use keepnet_proto::agent::write::{WriteRequest, WriteResponse};
use keepnet_proto::agent::{AgentRequest, AgentResponse, CAP_FS_WRITE};
use keepnet_proto::{ErrorBody, ErrorCode};

/// Sends one write request to the node's agent and waits for its result,
/// skipping the `Progress` keepalive frames. Errors: `node_offline` when
/// the agent isn't connected, `unsupported` when it lacks `fs.write`, and
/// whatever the agent answered.
pub async fn write_request(
    state: &AppState,
    node_id: &str,
    request: WriteRequest,
) -> Result<WriteResponse, ErrorBody> {
    let mut stream = state.agents.stream(node_id, AgentRequest::Write(request))?;
    loop {
        let (response, more) = stream.next().await?;
        match response {
            AgentResponse::Write(WriteResponse::Progress { .. }) if more => continue,
            AgentResponse::Write(w) => return Ok(w),
            other => {
                return Err(ErrorBody::new(
                    ErrorCode::Internal,
                    format!("unexpected answer to a write request: {other:?}"),
                ));
            }
        }
    }
}

/// True when the node is online and its agent supports `fs.write`.
pub fn node_writable(state: &AppState, node_id: &str) -> bool {
    state
        .agents
        .get(node_id)
        .is_some_and(|h| h.hello.capabilities.iter().any(|c| c == CAP_FS_WRITE))
}

/// The audit target for a path on a node: `node:/path`.
pub fn location(node: &str, path: &str) -> String {
    format!("{node}:{path}")
}

/// Records one file change. `result` is `ok` or the error code
/// (`permission_denied`, `read_only_path`, ...); failures put the error
/// message in the detail so "where did this go?" has an answer.
pub async fn audit_file(
    state: &AppState,
    action: &str,
    target: &str,
    result: Result<(), &ErrorBody>,
    detail: &str,
) {
    let (result, detail) = match result {
        Ok(()) => ("ok".to_string(), detail.to_string()),
        Err(e) => {
            let code = serde_json::to_value(e.code)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_else(|| "error".into());
            let detail = if detail.is_empty() {
                e.message.clone()
            } else {
                format!("{detail}; {}", e.message)
            };
            (code, detail)
        }
    };
    crate::audit::record(&state.db, "owner", action, target, &result, &detail).await;
}

#[cfg(test)]
mod tests {
    #[test]
    fn locations() {
        assert_eq!(
            super::location("node-a", "/srv/data/a"),
            "node-a:/srv/data/a"
        );
    }
}
