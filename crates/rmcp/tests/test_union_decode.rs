#![allow(deprecated)]

use rmcp::model::{
    CacheScope, CallToolResult, CancelledNotificationParam, ClientJsonRpcMessage,
    ClientNotification, ClientRequest, ClientResult, ContentBlock, CreateMessageResult,
    CreateTaskResult, CustomNotification, CustomRequest, CustomResult, DiscoverResult,
    ElicitResult, ElicitationAction, EmptyResult, Extensions, GetPromptResult, GetSkillResult,
    GetTaskResult, InitializeResult, InputRequiredResult, ListPromptsResult,
    ListResourceTemplatesResult, ListResourcesResult, ListRootsResult, ListSkillsResult,
    ListToolsResult, LoggingMessageNotificationParam, NotificationMetaObject, ProgressToken,
    PromptMessage, ReadResourceResult, RequestMetaObject, ResourceContents,
    ResourceUpdatedNotificationParam, Role, SamplingMessage, ServerJsonRpcMessage,
    ServerNotification, ServerRequest, ServerResult, SubscriptionsAcknowledgedNotificationParams,
    SubscriptionsListenResult, SubscriptionsListenResultMeta, Task, TaskAckResult, TaskStatus,
    TaskStatusNotificationParams, TextContent,
};
use serde_json::{Value, json};

fn assert_roundtrip<T>(value: &T)
where
    T: serde::Serialize + serde::de::DeserializeOwned + std::fmt::Debug,
{
    let serialized = serde_json::to_string(value).expect("serialize");
    let decoded: T = serde_json::from_str(&serialized).expect("deserialize");
    assert_eq!(
        serde_json::to_value(&decoded).expect("to_value decoded"),
        serde_json::to_value(value).expect("to_value original"),
        "roundtrip mismatch for wire: {serialized}"
    );
}

fn request_extensions(msg: &ClientRequest) -> Option<&Extensions> {
    match msg {
        ClientRequest::PingRequest(r) => Some(&r.extensions),
        ClientRequest::InitializeRequest(r) => Some(&r.extensions),
        ClientRequest::DiscoverRequest(r) => Some(&r.extensions),
        ClientRequest::CompleteRequest(r) => Some(&r.extensions),
        ClientRequest::SetLevelRequest(r) => Some(&r.extensions),
        ClientRequest::GetPromptRequest(r) => Some(&r.extensions),
        ClientRequest::ListPromptsRequest(r) => Some(&r.extensions),
        ClientRequest::ListResourcesRequest(r) => Some(&r.extensions),
        ClientRequest::ListResourceTemplatesRequest(r) => Some(&r.extensions),
        ClientRequest::ReadResourceRequest(r) => Some(&r.extensions),
        ClientRequest::SubscriptionsListenRequest(r) => Some(&r.extensions),
        ClientRequest::SubscribeRequest(r) => Some(&r.extensions),
        ClientRequest::UnsubscribeRequest(r) => Some(&r.extensions),
        ClientRequest::CallToolRequest(r) => Some(&r.extensions),
        ClientRequest::ListToolsRequest(r) => Some(&r.extensions),
        ClientRequest::GetTaskRequest(r) => Some(&r.extensions),
        ClientRequest::UpdateTaskRequest(r) => Some(&r.extensions),
        ClientRequest::CancelTaskRequest(r) => Some(&r.extensions),
        ClientRequest::ListSkillsRequest(r) => Some(&r.extensions),
        ClientRequest::GetSkillRequest(r) => Some(&r.extensions),
        ClientRequest::ReadResourceDirectoryRequest(r) => Some(&r.extensions),
        ClientRequest::CustomRequest(r) => Some(&r.extensions),
        _ => None,
    }
}

fn has_req_meta(ext: Option<&Extensions>) -> bool {
    ext.is_some_and(|e| e.get::<RequestMetaObject>().is_some())
}

#[test]
fn client_request_all_variants_and_out_of_order_params() {
    let cases: Vec<(&str, Value, &str)> = vec![
        ("ping", json!({}), "ping"),
        (
            "initialize",
            json!({
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": { "name": "test-client", "version": "1.0.0" }
            }),
            "initialize",
        ),
        ("server/discover", json!({}), "server/discover"),
        (
            "completion/complete",
            json!({
                "ref": { "type": "ref/prompt", "name": "greeting" },
                "argument": { "name": "who", "value": "world" }
            }),
            "completion/complete",
        ),
        (
            "logging/setLevel",
            json!({ "level": "info" }),
            "logging/setLevel",
        ),
        ("prompts/get", json!({ "name": "hello" }), "prompts/get"),
        ("prompts/list", json!({ "cursor": "c1" }), "prompts/list"),
        ("resources/list", json!({}), "resources/list"),
        (
            "resources/templates/list",
            json!({ "cursor": "c2" }),
            "resources/templates/list",
        ),
        (
            "resources/read",
            json!({ "uri": "file:///a.txt" }),
            "resources/read",
        ),
        (
            "subscriptions/listen",
            json!({ "notifications": {} }),
            "subscriptions/listen",
        ),
        (
            "resources/subscribe",
            json!({ "uri": "file:///a.txt" }),
            "resources/subscribe",
        ),
        (
            "resources/unsubscribe",
            json!({ "uri": "file:///a.txt" }),
            "resources/unsubscribe",
        ),
        (
            "tools/call",
            json!({ "name": "sum", "arguments": { "a": 1, "b": 2 } }),
            "tools/call",
        ),
        ("tools/list", json!({ "cursor": "t1" }), "tools/list"),
        ("tasks/get", json!({ "taskId": "task-1" }), "tasks/get"),
        (
            "tasks/update",
            json!({ "taskId": "task-1", "inputResponses": {} }),
            "tasks/update",
        ),
        (
            "tasks/cancel",
            json!({ "taskId": "task-1" }),
            "tasks/cancel",
        ),
        ("skills/list", json!({}), "skills/list"),
        (
            "skills/get",
            json!({ "uri": "file:///sk/SKILL.md" }),
            "skills/get",
        ),
        (
            "resources/directory/read",
            json!({ "uri": "file:///dir" }),
            "resources/directory/read",
        ),
        ("custom/echo", json!({ "msg": "hi", "n": 7 }), "custom/echo"),
    ];

    for (method, params, expected_method) in cases {
        // Standard order: method before params, with _meta
        let in_order = json!({
            "method": method,
            "params": {
                "_meta": { "progressToken": 1 }
            }
        });
        let mut merged = params.clone();
        if let Some(obj) = merged.as_object_mut() {
            obj.insert("_meta".to_owned(), json!({ "progressToken": 1 }));
        }
        let wire_in = json!({ "method": method, "params": merged });
        let req_in: ClientRequest =
            serde_json::from_value(wire_in).unwrap_or_else(|e| panic!("in-order {method}: {e}"));
        assert_eq!(req_in.method(), expected_method);
        if expected_method != "custom/echo" {
            assert!(
                !matches!(req_in, ClientRequest::CustomRequest(_)),
                "expected typed variant for {method}, got CustomRequest"
            );
        }
        assert!(has_req_meta(request_extensions(&req_in)));

        // Out-of-order: params before method
        let wire_out = json!({ "params": params, "method": method });
        let req_out: ClientRequest = serde_json::from_value(wire_out)
            .unwrap_or_else(|e| panic!("out-of-order {method}: {e}"));
        assert_eq!(req_out.method(), expected_method);
        if expected_method != "custom/echo" {
            assert!(
                !matches!(req_out, ClientRequest::CustomRequest(_)),
                "expected typed variant for out-of-order {method}, got CustomRequest"
            );
        }
        assert_roundtrip(&req_out);

        // Absent params
        let wire_absent = json!({ "method": method });
        let req_absent: ClientRequest = serde_json::from_value(wire_absent)
            .unwrap_or_else(|e| panic!("absent params {method}: {e}"));
        assert_eq!(req_absent.method(), expected_method);
        let _ = in_order;
    }

    // Malformed out-of-order `params` before `method` preserves full params in CustomRequest
    let malformed_ooo: ClientRequest = serde_json::from_value(json!({
        "params": { "name": "hi", "arguments": 5 },
        "method": "tools/call"
    }))
    .unwrap();
    match malformed_ooo {
        ClientRequest::CustomRequest(CustomRequest { method, params, .. }) => {
            assert_eq!(method, "tools/call");
            let p = params.expect("preserved malformed params");
            assert_eq!(p["name"], json!("hi"));
            assert_eq!(p["arguments"], json!(5));
        }
        other => panic!("expected CustomRequest fallback, got {other:?}"),
    }

    // Non-object params rejected
    assert!(
        serde_json::from_value::<ClientRequest>(json!({
            "method": "tools/call",
            "params": [1, 2, 3]
        }))
        .is_err()
    );

    // Duplicate method or params rejected
    assert!(
        serde_json::from_str::<ClientRequest>(r#"{"method":"tools/list","method":"tools/list"}"#)
            .is_err()
    );
    assert!(
        serde_json::from_str::<ClientRequest>(r#"{"method":"tools/list","params":{},"params":{}}"#)
            .is_err()
    );
}

#[test]
fn server_request_all_variants() {
    let wire_ping: ServerRequest = serde_json::from_value(json!({
        "method": "ping",
        "params": { "_meta": { "k": "v" } }
    }))
    .unwrap();
    assert!(matches!(wire_ping, ServerRequest::PingRequest(_)));

    let wire_roots: ServerRequest = serde_json::from_value(json!({
        "params": { "_meta": { "k": "v" } },
        "method": "roots/list"
    }))
    .unwrap();
    assert!(matches!(wire_roots, ServerRequest::ListRootsRequest(_)));

    let wire_create: ServerRequest = serde_json::from_value(json!({
        "method": "sampling/createMessage",
        "params": {
            "messages": [{ "role": "user", "content": { "type": "text", "text": "hi" } }],
            "maxTokens": 64
        }
    }))
    .unwrap();
    assert!(matches!(
        wire_create,
        ServerRequest::CreateMessageRequest(_)
    ));

    let wire_elicit: ServerRequest = serde_json::from_value(json!({
        "params": { "mode": "form", "message": "Enter name", "requestedSchema": { "type": "object", "properties": {} } },
        "method": "elicitation/create"
    }))
    .unwrap();
    assert!(matches!(wire_elicit, ServerRequest::ElicitRequest(_)));
    assert_roundtrip(&wire_elicit);

    let wire_custom: ServerRequest = serde_json::from_value(json!({
        "method": "server/custom",
        "params": { "flag": true }
    }))
    .unwrap();
    assert!(matches!(
        wire_custom,
        ServerRequest::CustomRequest(CustomRequest { ref method, .. }) if method == "server/custom"
    ));
    assert_roundtrip(&wire_custom);
}

#[test]
fn notifications_all_variants_and_edge_cases() {
    // ClientNotification: progress with float-form token and optional fields
    let prog: ClientNotification = serde_json::from_value(json!({
        "method": "notifications/progress",
        "params": {
            "progressToken": 42,
            "progress": 10,
            "total": 100,
            "message": "halfway",
            "_meta": { "extra": true }
        }
    }))
    .unwrap();
    match &prog {
        ClientNotification::ProgressNotification(n) => {
            assert_eq!(
                n.params.progress_token.0,
                rmcp::model::NumberOrString::Number(42)
            );
            assert_eq!(n.params.progress, 10.0);
            assert_eq!(n.params.total, Some(100.0));
            assert_eq!(n.params.message.as_deref(), Some("halfway"));
            assert!(n.extensions.get::<NotificationMetaObject>().is_some());
        }
        other => panic!("expected ProgressNotification, got {other:?}"),
    }
    assert_roundtrip(&prog);

    // Out-of-order params before method for progress
    let prog_ooo: ClientNotification = serde_json::from_value(json!({
        "params": { "progressToken": "tok", "progress": 0.5, "total": null },
        "method": "notifications/progress"
    }))
    .unwrap();
    assert!(matches!(
        prog_ooo,
        ClientNotification::ProgressNotification(_)
    ));
    assert_roundtrip(&prog_ooo);

    // Malformed progress falls back losslessly to CustomNotification
    let prog_bad: ClientNotification = serde_json::from_value(json!({
        "method": "notifications/progress",
        "params": { "progressToken": "tok", "progress": "not-a-number" }
    }))
    .unwrap();
    match prog_bad {
        ClientNotification::CustomNotification(CustomNotification { method, params, .. }) => {
            assert_eq!(method, "notifications/progress");
            let p = params.unwrap();
            assert_eq!(p["progress"], json!("not-a-number"));
            assert_eq!(p["progressToken"], json!("tok"));
        }
        other => panic!("expected CustomNotification fallback, got {other:?}"),
    }

    // Non-object notification params rejected
    assert!(
        serde_json::from_value::<ClientNotification>(json!({
            "method": "notifications/progress",
            "params": [1, 2]
        }))
        .is_err()
    );

    // Other ClientNotification variants
    let cancelled: ClientNotification = serde_json::from_value(json!({
        "method": "notifications/cancelled",
        "params": { "requestId": 7, "reason": "timeout" }
    }))
    .unwrap();
    assert!(matches!(
        cancelled,
        ClientNotification::CancelledNotification(_)
    ));
    assert_roundtrip(&cancelled);

    let initialized: ClientNotification = serde_json::from_value(json!({
        "method": "notifications/initialized"
    }))
    .unwrap();
    assert!(matches!(
        initialized,
        ClientNotification::InitializedNotification(_)
    ));

    let roots_changed: ClientNotification = serde_json::from_value(json!({
        "method": "notifications/roots/list_changed",
        "params": { "_meta": { "src": "client" } }
    }))
    .unwrap();
    assert!(matches!(
        roots_changed,
        ClientNotification::RootsListChangedNotification(_)
    ));

    // ServerNotification variants
    let s_prog: ServerNotification = serde_json::from_value(json!({
        "method": "notifications/progress",
        "params": { "progressToken": "s1", "progress": 3 }
    }))
    .unwrap();
    assert!(matches!(
        s_prog,
        ServerNotification::ProgressNotification(_)
    ));

    let s_log: ServerNotification = serde_json::from_value(json!({
        "method": "notifications/message",
        "params": { "level": "warning", "data": { "code": 42 } }
    }))
    .unwrap();
    assert!(matches!(
        s_log,
        ServerNotification::LoggingMessageNotification(_)
    ));
    assert_roundtrip(&s_log);

    let s_res: ServerNotification = serde_json::from_value(json!({
        "method": "notifications/resources/updated",
        "params": { "uri": "file:///a.txt" }
    }))
    .unwrap();
    assert!(matches!(
        s_res,
        ServerNotification::ResourceUpdatedNotification(_)
    ));
    assert_roundtrip(&s_res);

    for (method, check) in [
        (
            "notifications/resources/list_changed",
            (|n: &ServerNotification| {
                matches!(n, ServerNotification::ResourceListChangedNotification(_))
            }) as fn(&ServerNotification) -> bool,
        ),
        (
            "notifications/tools/list_changed",
            |n: &ServerNotification| {
                matches!(n, ServerNotification::ToolListChangedNotification(_))
            },
        ),
        (
            "notifications/prompts/list_changed",
            |n: &ServerNotification| {
                matches!(n, ServerNotification::PromptListChangedNotification(_))
            },
        ),
    ] {
        let decoded: ServerNotification =
            serde_json::from_value(json!({ "method": method })).unwrap();
        assert!(check(&decoded), "failed for {method}");
        assert_roundtrip(&decoded);
    }

    let s_ack: ServerNotification = serde_json::from_value(json!({
        "method": "notifications/subscriptions/acknowledged",
        "params": {
            "notifications": { "toolsListChanged": true },
            "_meta": { "io.modelcontextprotocol/subscriptionId": "sub-1" }
        }
    }))
    .unwrap();
    assert!(matches!(
        s_ack,
        ServerNotification::SubscriptionsAcknowledgedNotification(_)
    ));
    assert_roundtrip(&s_ack);

    let s_task: ServerNotification = serde_json::from_value(json!({
        "method": "notifications/tasks",
        "params": {
            "taskId": "t-1",
            "status": "working",
            "createdAt": "2026-01-01T00:00:00Z",
            "lastUpdatedAt": "2026-01-01T00:00:01Z"
        }
    }))
    .unwrap();
    assert!(matches!(
        s_task,
        ServerNotification::TaskStatusNotification(_)
    ));
    assert_roundtrip(&s_task);

    let s_custom: ServerNotification = serde_json::from_value(json!({
        "method": "notifications/custom",
        "params": { "x": 1 }
    }))
    .unwrap();
    assert!(matches!(
        s_custom,
        ServerNotification::CustomNotification(_)
    ));

    // Sanity check types compile
    let _ = CancelledNotificationParam::new(Some(rmcp::model::NumberOrString::Number(1)), None);
    let _ = LoggingMessageNotificationParam::new(rmcp::model::LoggingLevel::Info, json!({}));
    let _ = ResourceUpdatedNotificationParam::new("file:///x");
    let _ = SubscriptionsAcknowledgedNotificationParams::new(Default::default());
    let _ = TaskStatusNotificationParams::new(rmcp::model::DetailedTask::new(
        Task::new(
            "t",
            TaskStatus::Working,
            "2026-01-01T00:00:00Z",
            "2026-01-01T00:00:01Z",
        ),
        rmcp::model::TaskPayload::Working,
    ));
}

#[test]
fn client_result_all_variants_and_precedence() {
    let roots: ClientResult = serde_json::from_value(json!({
        "roots": [{ "uri": "file:///repo", "name": "repo" }]
    }))
    .unwrap();
    assert!(matches!(roots, ClientResult::ListRootsResult(_)));
    assert_roundtrip(&roots);

    let elicit: ClientResult = serde_json::from_value(json!({
        "action": "accept",
        "content": { "name": "Ada" },
        "_meta": { "k": "v" }
    }))
    .unwrap();
    assert!(matches!(elicit, ClientResult::ElicitResult(_)));
    assert_roundtrip(&elicit);

    let sampling: ClientResult = serde_json::from_value(json!({
        "role": "assistant",
        "content": { "type": "text", "text": "hello" },
        "model": "m1",
        "stopReason": "endTurn"
    }))
    .unwrap();
    assert!(
        matches!(sampling, ClientResult::CreateMessageResult(_)),
        "got: {sampling:?}"
    );
    assert_roundtrip(&sampling);

    let empty: ClientResult = serde_json::from_value(json!({})).unwrap();
    assert!(matches!(empty, ClientResult::EmptyResult(EmptyResult {})));
    assert_roundtrip(&empty);

    let custom: ClientResult = serde_json::from_value(json!({ "unknown": 123 })).unwrap();
    assert!(matches!(
        custom,
        ClientResult::CustomResult(CustomResult(Value::Object(_)))
    ));
    assert_roundtrip(&custom);

    let scalar_custom: ClientResult = serde_json::from_value(json!("raw")).unwrap();
    assert!(matches!(
        scalar_custom,
        ClientResult::CustomResult(CustomResult(Value::String(ref s))) if s == "raw"
    ));
}

#[test]
fn server_result_all_20_variants_and_precedence() {
    // 1. DiscoverResult
    let discover: ServerResult = serde_json::from_value(json!({
        "resultType": "complete",
        "supportedVersions": ["2025-11-25"],
        "capabilities": {},
        "ttlMs": 1000,
        "cacheScope": "public"
    }))
    .unwrap();
    assert!(matches!(discover, ServerResult::DiscoverResult(_)));
    assert_roundtrip(&discover);

    // 2. InitializeResult
    let init: ServerResult = serde_json::from_value(json!({
        "protocolVersion": "2025-11-25",
        "capabilities": { "tools": {} },
        "serverInfo": { "name": "srv", "version": "1.0" },
        "instructions": "welcome"
    }))
    .unwrap();
    assert!(matches!(init, ServerResult::InitializeResult(_)));
    assert_roundtrip(&init);

    // 3. CompleteResult
    let complete: ServerResult = serde_json::from_value(json!({
        "completion": { "values": ["a", "b"], "hasMore": false }
    }))
    .unwrap();
    assert!(matches!(complete, ServerResult::CompleteResult(_)));
    assert_roundtrip(&complete);

    // 4. GetPromptResult
    let prompt: ServerResult = serde_json::from_value(json!({
        "description": "greeting",
        "messages": [{ "role": "user", "content": { "type": "text", "text": "hi" } }]
    }))
    .unwrap();
    assert!(matches!(prompt, ServerResult::GetPromptResult(_)));
    assert_roundtrip(&prompt);

    // 5. ListPromptsResult
    let prompts: ServerResult = serde_json::from_value(json!({
        "prompts": [{ "name": "p1" }],
        "nextCursor": "c2",
        "ttlMs": 500,
        "cacheScope": ""
    }))
    .unwrap();
    match &prompts {
        ServerResult::ListPromptsResult(r) => assert_eq!(r.cache_scope, None),
        other => panic!("expected ListPromptsResult, got {other:?}"),
    }
    assert_roundtrip(&prompts);

    // 6. ListResourcesResult
    let resources: ServerResult = serde_json::from_value(json!({
        "resources": [{ "uri": "file:///a", "name": "a" }]
    }))
    .unwrap();
    assert!(matches!(resources, ServerResult::ListResourcesResult(_)));
    assert_roundtrip(&resources);

    // 7. ListResourceTemplatesResult
    let templates: ServerResult = serde_json::from_value(json!({
        "resourceTemplates": [{ "uriTemplate": "file:///{id}", "name": "f" }]
    }))
    .unwrap();
    assert!(matches!(
        templates,
        ServerResult::ListResourceTemplatesResult(_)
    ));
    assert_roundtrip(&templates);

    // 8. ReadResourceResult (text, blob, and malformed fallback)
    let read_text: ServerResult = serde_json::from_value(json!({
        "contents": [{ "uri": "file:///a.txt", "mimeType": "text/plain", "text": "hello" }]
    }))
    .unwrap();
    assert!(matches!(read_text, ServerResult::ReadResourceResult(_)));
    assert_roundtrip(&read_text);

    let read_blob: ServerResult = serde_json::from_value(json!({
        "contents": [{ "uri": "file:///a.bin", "mimeType": "application/octet-stream", "blob": "AQID" }]
    }))
    .unwrap();
    assert!(matches!(read_blob, ServerResult::ReadResourceResult(_)));
    assert_roundtrip(&read_blob);

    let read_bad: ServerResult = serde_json::from_value(json!({
        "contents": [{ "uri": "file:///bad", "text": "a", "blob": "b" }]
    }))
    .unwrap();
    assert!(matches!(read_bad, ServerResult::CustomResult(_)));

    // 9. SubscriptionsListenResult
    let sub: ServerResult = serde_json::from_value(json!({
        "resultType": "complete",
        "_meta": { "io.modelcontextprotocol/subscriptionId": "sub-99" }
    }))
    .unwrap();
    assert!(matches!(sub, ServerResult::SubscriptionsListenResult(_)));
    assert_roundtrip(&sub);

    // 10. ListToolsResult (valid + malformed fallback)
    let tools: ServerResult = serde_json::from_value(json!({
        "tools": [{
            "name": "t1",
            "description": "desc",
            "inputSchema": { "type": "object" },
            "annotations": { "readOnlyHint": true }
        }]
    }))
    .unwrap();
    assert!(matches!(tools, ServerResult::ListToolsResult(_)));
    assert_roundtrip(&tools);

    let tools_bad: ServerResult = serde_json::from_value(json!({
        "tools": [
            { "name": "t0", "inputSchema": { "type": "object" } },
            { "name": "t1", "inputSchema": 42 }
        ]
    }))
    .unwrap();
    assert!(matches!(tools_bad, ServerResult::CustomResult(_)));

    // 11. ListSkillsResult
    let skills: ServerResult = serde_json::from_value(json!({
        "skills": [{
            "uri": "file:///sk/SKILL.md",
            "frontmatter": { "name": "sk", "description": "a skill" },
            "resources": "dynamic"
        }]
    }))
    .unwrap();
    assert!(matches!(skills, ServerResult::ListSkillsResult(_)));
    assert_roundtrip(&skills);

    // 12. GetSkillResult
    let skill: ServerResult = serde_json::from_value(json!({
        "skill": {
            "uri": "file:///sk/SKILL.md",
            "frontmatter": { "name": "sk", "description": "a skill" },
            "resources": "dynamic"
        }
    }))
    .unwrap();
    assert!(matches!(skill, ServerResult::GetSkillResult(_)));
    assert_roundtrip(&skill);

    // 13. ElicitResult
    let elicit: ServerResult = serde_json::from_value(json!({
        "action": "accept",
        "content": { "answer": "yes" }
    }))
    .unwrap();
    assert!(matches!(elicit, ServerResult::ElicitResult(_)));
    assert_roundtrip(&elicit);

    // 14. CreateTaskResult
    let create_task: ServerResult = serde_json::from_value(json!({
        "resultType": "task",
        "taskId": "task-1",
        "status": "working",
        "createdAt": "2026-01-01T00:00:00Z",
        "lastUpdatedAt": "2026-01-01T00:00:01Z",
        "pollIntervalMs": 250
    }))
    .unwrap();
    assert!(matches!(create_task, ServerResult::CreateTaskResult(_)));
    assert_roundtrip(&create_task);

    // 15. GetTaskResult
    let get_task: ServerResult = serde_json::from_value(json!({
        "resultType": "complete",
        "taskId": "task-1",
        "status": "completed",
        "createdAt": "2026-01-01T00:00:00Z",
        "lastUpdatedAt": "2026-01-01T00:00:02Z",
        "result": { "content": [{ "type": "text", "text": "done" }] }
    }))
    .unwrap();
    assert!(matches!(get_task, ServerResult::GetTaskResult(_)));
    assert_roundtrip(&get_task);

    // 16. CallToolResult (all content block variants + structuredContent + malformed fallback)
    let call_tool: ServerResult = serde_json::from_value(json!({
        "content": [
            { "type": "text", "text": "hello" },
            { "type": "image", "data": "AQ==", "mimeType": "image/png" },
            { "type": "audio", "data": "Ag==", "mimeType": "audio/wav" },
            { "type": "resource", "resource": { "uri": "file:///a", "text": "body" } },
            { "type": "resource_link", "uri": "file:///b", "name": "b" }
        ],
        "structuredContent": { "ok": true },
        "isError": false
    }))
    .unwrap();
    assert!(matches!(call_tool, ServerResult::CallToolResult(_)));
    assert_roundtrip(&call_tool);

    // 17. InputRequiredResult
    let input_req: ServerResult = serde_json::from_value(json!({
        "resultType": "input_required",
        "requestState": "state-xyz",
        "_meta": { "step": 1 }
    }))
    .unwrap();
    assert!(matches!(input_req, ServerResult::InputRequiredResult(_)));
    assert_roundtrip(&input_req);

    // 18. TaskAckResult
    let ack: ServerResult = serde_json::from_value(json!({
        "resultType": "complete",
        "_meta": { "ack": true }
    }))
    .unwrap();
    assert!(matches!(ack, ServerResult::TaskAckResult(_)));
    assert_roundtrip(&ack);

    // SubscriptionsListenResult preserves additional _meta entries such as serverInfo.
    let sub_end: ServerResult = serde_json::from_value(json!({
        "resultType": "complete",
        "_meta": {
            "io.modelcontextprotocol/subscriptionId": 7,
            "io.modelcontextprotocol/serverInfo": {
                "name": "tools-only-server",
                "version": "1.0.0"
            }
        }
    }))
    .unwrap();
    let ServerResult::SubscriptionsListenResult(ref sub_res) = sub_end else {
        panic!("expected SubscriptionsListenResult, got {sub_end:?}");
    };
    assert_eq!(
        sub_res.meta.server_info(),
        Some(rmcp::model::Implementation::new(
            "tools-only-server",
            "1.0.0",
        ))
    );
    assert_roundtrip(&sub_end);

    // 19. EmptyResult
    let empty: ServerResult = serde_json::from_value(json!({})).unwrap();
    assert!(matches!(empty, ServerResult::EmptyResult(EmptyResult {})));
    assert_roundtrip(&empty);

    // 20. CustomResult (unknown key, duplicate key, non-object)
    let dup: ServerResult =
        serde_json::from_str(r#"{"resultType":"complete","tools":[],"tools":[]}"#).unwrap();
    assert!(matches!(dup, ServerResult::CustomResult(_)));

    let dup_content: ServerResult = serde_json::from_str(
        r#"{"content":[{"type":"text","text":"a"}],"content":[{"type":"text","text":"b"}]}"#,
    )
    .unwrap();
    assert!(matches!(dup_content, ServerResult::CustomResult(_)));

    let bare_num: ServerResult = serde_json::from_str("123").unwrap();
    assert!(matches!(
        bare_num,
        ServerResult::CustomResult(CustomResult(ref v)) if *v == json!(123)
    ));

    // Full ServerJsonRpcMessage roundtrip
    let msg = ServerJsonRpcMessage::response(
        ServerResult::CallToolResult(CallToolResult::success(vec![ContentBlock::Text(
            TextContent::new("ok"),
        )])),
        rmcp::model::NumberOrString::Number(7),
    );
    assert_roundtrip(&msg);

    let req_msg = ClientJsonRpcMessage::request(
        ClientRequest::ListToolsRequest(rmcp::model::ListToolsRequest::with_param(
            rmcp::model::PaginatedRequestParams::default().with_cursor(Some("c".into())),
        )),
        rmcp::model::NumberOrString::Number(8),
    );
    assert_roundtrip(&req_msg);

    // Sanity check all result struct types compile
    let _ = CacheScope::Public;
    let _ = DiscoverResult::new(vec![], Default::default());
    let _ = InitializeResult::new(Default::default());
    let _ = rmcp::model::CompleteResult::new(
        rmcp::model::CompletionInfo::with_all_values(vec![]).unwrap(),
    );
    let _ = GetPromptResult::new(vec![PromptMessage::new_text(Role::User, "hi")]);
    let _ = ListPromptsResult::with_all_items(vec![]);
    let _ = ListResourcesResult::with_all_items(vec![]);
    let _ = ListResourceTemplatesResult::with_all_items(vec![]);
    let _ = ReadResourceResult::new(vec![ResourceContents::text("hi", "file:///a")]);
    let _ = SubscriptionsListenResult::new(SubscriptionsListenResultMeta::new(
        rmcp::model::NumberOrString::Number(1),
    ));
    let _ = ListToolsResult::with_all_items(vec![]);
    let _ = ListSkillsResult::with_all_items(vec![]);
    let _ = GetSkillResult::new(rmcp::model::Skill::new(
        "file:///s",
        rmcp::model::SkillFrontmatter::new("s", "d"),
        rmcp::model::SkillResources::Dynamic,
    ));
    let _ = ElicitResult::new(ElicitationAction::Accept);
    let _ = CreateTaskResult::new(Task::new(
        "t",
        TaskStatus::Working,
        "2026-01-01T00:00:00Z",
        "2026-01-01T00:00:00Z",
    ));
    let _ = GetTaskResult::new(rmcp::model::DetailedTask::new(
        Task::new(
            "t",
            TaskStatus::Working,
            "2026-01-01T00:00:00Z",
            "2026-01-01T00:00:00Z",
        ),
        rmcp::model::TaskPayload::Working,
    ));
    let _ = InputRequiredResult::new(None, Some("st".into()));
    let _ = TaskAckResult::new();
    let _ = ListRootsResult::new(vec![]);
    let _ = CreateMessageResult::new(SamplingMessage::new(Role::Assistant, "hi"), "m".into());
    let _ = ProgressToken(rmcp::model::NumberOrString::Number(1));
}
