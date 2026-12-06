//! Shared plumbing for the file management endpoints (M4): sending an
//! `fs.write` request to a node and recording what happened in the audit
//! log. The endpoints live in `http::{fileops, trash, upload, text}`.

use crate::error::{ApiErr, ApiResult};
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

/// Runs a file change to the end even when the browser goes away. axum drops
/// a handler's future when the client disconnects (closed tab, proxy
/// timeout), and dropping a pending agent request cancels it on the node: a
/// big delete or cross-drive move would stop halfway, with no audit row and
/// no pins or recent updates. Every handler that changes files therefore
/// runs its whole change (all items of a batch, the audit rows, the library
/// updates) in a task of its own and only waits for the answer here; if the
/// wait is dropped, the task carries on. Reads, previews and upload chunk
/// pulls don't use this: cancelling those is what we want.
///
/// The task ends when the agent answers (or its connection closes, which
/// fails the pending request). It is counted in the hub's
/// [`WorkTracker`](crate::work::WorkTracker), so a clean shutdown waits for
/// it (see `RunningHub::shutdown`) before it closes the node connections;
/// once a shutdown has begun, no new change starts (answer: `cancelled`).
/// The tracker is the one of the hub serving the request ([`scope_work`]);
/// a call outside a request just spawns.
pub async fn detached<T, F>(work: F) -> ApiResult<T>
where
    T: Send + 'static,
    F: std::future::Future<Output = ApiResult<T>> + Send + 'static,
{
    let spawned = match CURRENT_WORK.try_with(Clone::clone) {
        Ok(tracker) => tracker.spawn(work),
        Err(_) => Some(tokio::spawn(work)),
    };
    let Some(task) = spawned else {
        return Err(ApiErr::new(
            ErrorCode::Cancelled,
            "The hub is shutting down, so the change didn't start. Try again once it is back.",
        ));
    };
    match task.await {
        Ok(result) => result,
        Err(e) => {
            tracing::error!("a file change task failed: {e}");
            Err(ApiErr::new(
                ErrorCode::Internal,
                "the file change stopped unexpectedly",
            ))
        }
    }
}

tokio::task_local! {
    /// The tracker of the hub a request belongs to; see [`scope_work`].
    static CURRENT_WORK: crate::work::WorkTracker;
}

/// Middleware: makes the hub's work tracker visible to [`detached`] for the
/// whole request, so every handler that changes files is counted without
/// passing the state around.
pub async fn scope_work(
    axum::extract::State(state): axum::extract::State<crate::state::Shared>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    CURRENT_WORK.scope(state.work.clone(), next.run(req)).await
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
    audit_file_to(state, action, target, result, detail, None).await;
}

/// [`audit_file`] for a rename, move or copy: `dest` is where the item went
/// (`node:/wire/path`), kept only when the change succeeded.
pub async fn audit_file_to(
    state: &AppState,
    action: &str,
    target: &str,
    result: Result<(), &ErrorBody>,
    detail: &str,
    dest: Option<&str>,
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
    let dest = dest.filter(|_| result == "ok");
    crate::audit::record_with_dest(&state.db, "owner", action, target, &result, &detail, dest)
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::work::WorkTracker;

    #[tokio::test]
    async fn detached_work_is_counted_and_refused_after_the_tracker_closes() {
        let tracker = WorkTracker::new();
        let (release, gate) = tokio::sync::oneshot::channel::<()>();
        let counted = tracker.clone();
        let running = CURRENT_WORK.scope(tracker.clone(), async move {
            detached(async move {
                assert_eq!(counted.running(), 1, "the change is counted");
                let _ = gate.await;
                Ok(5)
            })
            .await
        });
        let running = tokio::spawn(running);
        while tracker.running() == 0 {
            tokio::task::yield_now().await;
        }
        tracker.close();
        // Nothing new starts once the shutdown has begun.
        let refused = CURRENT_WORK
            .scope(tracker.clone(), detached(async { Ok(1) }))
            .await;
        assert_eq!(refused.unwrap_err().code(), ErrorCode::Cancelled);
        // What was running still finishes, and is no longer counted.
        release.send(()).unwrap();
        assert_eq!(running.await.unwrap().unwrap(), 5);
        assert!(tracker.wait_idle(std::time::Duration::from_secs(5)).await);
    }

    #[tokio::test]
    async fn detached_outside_a_request_just_runs() {
        assert_eq!(detached(async { Ok(3) }).await.unwrap(), 3);
    }

    #[test]
    fn locations() {
        assert_eq!(
            super::location("node-a", "/srv/data/a"),
            "node-a:/srv/data/a"
        );
    }
}
