//! Official MCP SDK adapter. Desktop state and effects remain owned by Server.
use super::{
    app_id,
    mcp_io::Lifecycle,
    problem,
    server::{Call, Factory, Server, Started},
    Reply,
};
use rmcp::{
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, CancelledNotificationParam,
        ContentBlock, Implementation, ListToolsResult, PaginatedRequestParams, ServerCapabilities,
        ServerConfig,
    },
    service::{NotificationContext, RequestContext},
    ErrorData, RoleServer, ServerHandler,
};
use serde_json::{json, Value};
use std::sync::Arc;

pub use super::mcp_io::{serve_io, MAX_INPUT_BYTES};

pub(super) struct Handler<F: Factory> {
    pub server: Arc<Server<F>>,
    pub lifecycle: Arc<Lifecycle>,
}

impl<F: Factory> ServerHandler for Handler<F> {
    fn get_info(&self) -> ServerConfig {
        let mut config = ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("dtw", env!("CARGO_PKG_VERSION")))
            .with_instructions("Read the dtw Skill before using exec. Find the target with apps and pass its app value to exec. Consult API.md for signatures and PATTERNS.md for examples as needed.");
        config.server_info.description = self.server.provider_id();
        config
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let mut result = ListToolsResult::default();
        result.tools = serde_json::from_value(tools()).expect("static DTW tool definitions");
        Ok(result)
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let projection: fn(Reply) -> Reply = if request.name == "apps" {
            std::convert::identity
        } else {
            super::projection::mcp_execution
        };
        #[cfg(test)]
        let projection = if request.name != "apps" && self.server.uses_atomic_test_surface() {
            super::projection::execution
        } else {
            projection
        };
        // Formatting is per delivery. Retransmitted request IDs still share the original execution.
        let json_output = context
            .meta
            .get("dev.caelis.dtw/output")
            .is_some_and(|value| value == "json");
        let result = |reply: Reply| {
            let returned_action =
                !json_output && super::projection::returns_protocol_receipt(&reply.data);
            let reply = projection(reply);
            result(reply, json_output, returned_action)
        };
        if context.ct.is_cancelled() || self.lifecycle.stopped.is_cancelled() {
            return Ok(result(problem(
                "cancelled",
                "Call cancelled before admission",
            )));
        }
        let id = context.id.into_json_value();
        let args = Value::Object(request.arguments.unwrap_or_default());
        let call = match self.server.begin(id, &request.name, args) {
            Started::Reply(reply) => return Ok(result(reply)),
            // Every duplicate waits for the same owner. Do not depend solely
            // on the SDK token: another duplicate can replace it for this ID.
            Started::InFlight(call) => {
                return tokio::select! {
                    _ = call.wait_finished() => Ok(result(self.server.completed_reply(&call))),
                    _ = context.ct.cancelled() => Ok(result(problem("cancelled", "Original call owns this response"))),
                };
            }
            Started::Call(call) => call,
        };
        let mut guard = CancelOnDrop {
            server: self.server.clone(),
            lifecycle: self.lifecycle.clone(),
            call: Some(call.clone()),
        };
        let server = self.server.clone();
        let token = context.ct.clone();
        let completed_call = call.clone();
        let mut worker = tokio::task::spawn_blocking(move || {
            if token.is_cancelled() {
                server.cancel_call(&call);
            }
            // Even pre-dispatch cancellation must settle the accepted record.
            server.run(&call)
        });
        let completed = tokio::select! {
            completed = &mut worker => completed,
            _ = context.ct.cancelled() => {
                guard.cancel().await;
                worker.await
            }
        };
        guard.call = None;
        match completed {
            // guard.cancel() may have settled shared cleanup after run()
            // produced its reply. Read the original record again, never return
            // that earlier running snapshot or replay the request.
            Ok(reply) if reply.data["status"] == "running" => {
                Ok(result(self.server.completed_reply(&completed_call)))
            }
            Ok(reply) => Ok(result(reply)),
            Err(_) => {
                self.lifecycle.fail(
                    "execution_panicked",
                    "Tool worker failed; original effects may be unknown",
                );
                Err(ErrorData::internal_error(
                    "Desktop execution failed; connection is closing",
                    None,
                ))
            }
        }
    }

    async fn on_cancelled(
        &self,
        notification: CancelledNotificationParam,
        _: NotificationContext<RoleServer>,
    ) {
        // A repeated RPC frame can replace rmcp's token for the ID. Forward
        // cancellation to the execution owner as well, never replay its work.
        if let Some(id) = notification.request_id {
            let server = self.server.clone();
            if tokio::task::spawn_blocking(move || server.cancel(&id.into_json_value()))
                .await
                .is_err()
            {
                self.lifecycle
                    .fail("shutdown_failed", "Cancellation cleanup panicked");
            }
        }
    }
}

struct CancelOnDrop<F: Factory> {
    server: Arc<Server<F>>,
    lifecycle: Arc<Lifecycle>,
    call: Option<Arc<Call<F::Provider>>>,
}
impl<F: Factory> CancelOnDrop<F> {
    async fn cancel(&self) {
        if let Some(call) = self.call.clone() {
            let server = self.server.clone();
            if tokio::task::spawn_blocking(move || server.cancel_call(&call))
                .await
                .is_err()
            {
                self.lifecycle
                    .fail("shutdown_failed", "Cancellation cleanup panicked");
            }
        }
    }
}
impl<F: Factory> Drop for CancelOnDrop<F> {
    fn drop(&mut self) {
        if let Some(call) = self.call.take() {
            let server = self.server.clone();
            let lifecycle = self.lifecycle.clone();
            tokio::task::spawn_blocking(move || {
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    server.cancel_call(&call)
                }))
                .is_err()
                {
                    lifecycle.fail("shutdown_failed", "Dropped handler cleanup panicked");
                }
            });
        }
    }
}

fn result(mut reply: Reply, json_output: bool, returned_action: bool) -> CallToolResponse {
    // Capture the typed ledger projection before lists move out of the model-facing text header.
    let action_summary = reply.data["execution_id"]
        .as_str()
        .zip(reply.data["effects"].as_object())
        .map(|(execution_id, effects)| json!({"execution_id":execution_id, "effects":effects}));
    let text = if json_output {
        None
    } else {
        super::model_output::render(&mut reply.data, returned_action)
    };
    let mut result = match text {
        Some(text) => CallToolResult::success(vec![ContentBlock::text(text)]),
        None => CallToolResult::structured(reply.data),
    };
    result.is_error = Some(reply.is_error);
    if let Some(summary) = action_summary {
        result
            .meta
            .get_or_insert_default()
            .insert("dev.caelis.dtw/action-summary".into(), summary);
    }
    if let Some(image) = reply.image {
        result
            .content
            .push(ContentBlock::image(image.as_ref().clone(), "image/png"));
    }
    result.into()
}

pub fn tools() -> Value {
    let serial="Serialize apps/exec on one connection, including reads. busy queues nothing. Wait for settlement. Never replay unknown dispatch.";
    let read = json!({"readOnlyHint":true,"destructiveHint":false,"idempotentHint":true,"openWorldHint":true});
    json!([
        {"name":"apps","description":format!("Find installed or running desktop apps by name or identifier. Copy the returned app value into exec to inspect or operate that app. For another page pass next as offset and copy snapshot with the same query and state. {serial}"),"inputSchema":{"type":"object","properties":{"query":{"type":"string","maxLength":256},"state":{"type":"string","enum":["all","running","stopped"]},"offset":{"type":"integer","minimum":0},"snapshot":{"type":"string","minLength":1,"maxLength":128},"limit":{"type":"integer","minimum":1,"maximum":100}},"additionalProperties":false},"annotations":read},
        {"name":"exec","description":format!("Run one app script. Await each step. Use await app.look() to inspect, await app.click(id) to act. On macOS, click an editor then await app.typeText('text') in the same script. Omit return for the updated view. Use await app.capture() for pixels. Screenshots can resize automatically. Use coordinates relative to the returned image. Read the dtw Skill for usage. {serial}"),
            "inputSchema":{"type":"object","additionalProperties":false,"properties":{"app":app_id::schema(),"source":{"type":"string","minLength":1,"maxLength":65536,"description":"Async JavaScript function body; await app operations sequentially. No imports, filesystem, network or process APIs."}},"required":["app","source"]},
            "annotations":{"readOnlyHint":false,"destructiveHint":true,"idempotentHint":false,"openWorldHint":true}}
    ])
}

#[test]
fn both_tools_explain_serial_access() {
    for tool in tools().as_array().unwrap() {
        let description = tool["description"].as_str().unwrap();
        for phrase in [
            "Serialize apps/exec",
            "including reads",
            "busy queues nothing",
            "Never replay unknown dispatch",
        ] {
            assert!(description.contains(phrase));
        }
    }
}
