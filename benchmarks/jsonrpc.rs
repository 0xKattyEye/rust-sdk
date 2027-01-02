use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use rmcp::model::{ClientJsonRpcMessage, JsonRpcMessage, ServerJsonRpcMessage};
use rmcp::serde::de::{Deserialize, Deserializer, IgnoredAny, MapAccess, Visitor};
use std::fmt;

struct BorrowedRequest<'a> {
    #[allow(dead_code)]
    method: &'a str,
}

impl<'de: 'a, 'a> Deserialize<'de> for BorrowedRequest<'a> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V<'a>(std::marker::PhantomData<&'a ()>);
        impl<'de: 'a, 'a> Visitor<'de> for V<'a> {
            type Value = BorrowedRequest<'a>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("borrowed request")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut method = None;
                while let Some(k) = map.next_key::<&'de str>()? {
                    if k == "method" {
                        method = Some(map.next_value::<&'a str>()?);
                    } else {
                        map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(BorrowedRequest {
                    method: method.ok_or_else(|| rmcp::serde::de::Error::missing_field("method"))?,
                })
            }
        }
        deserializer.deserialize_map(V(std::marker::PhantomData))
    }
}

fn call_tool(c: &mut Criterion) {
    let json = br#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"sum","arguments":{"a":1,"b":2}}}"#;
    let request: ClientJsonRpcMessage = serde_json::from_slice(json).unwrap();

    c.bench_function("tools/call serialize", |b| {
        b.iter(|| serde_json::to_vec(black_box(&request)).unwrap())
    });
    c.bench_function("tools/call deserialize", |b| {
        b.iter(|| serde_json::from_slice::<ClientJsonRpcMessage>(black_box(json)).unwrap())
    });

    let payload = "x".repeat(32_000);
    let large_req_json = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"write_file","arguments":{{"path":"/tmp/a.txt","content":"{payload}"}}}}}}"#
    );
    let large_req: ClientJsonRpcMessage = serde_json::from_slice(large_req_json.as_bytes()).unwrap();
    c.bench_function("tools/call 32KB serialize", |b| {
        b.iter(|| serde_json::to_vec(black_box(&large_req)).unwrap())
    });
    c.bench_function("tools/call 32KB deserialize", |b| {
        b.iter(|| serde_json::from_slice::<ClientJsonRpcMessage>(black_box(large_req_json.as_bytes())).unwrap())
    });

    let list_req = br#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#;
    c.bench_function("tools/list deserialize", |b| {
        b.iter(|| serde_json::from_slice::<ClientJsonRpcMessage>(black_box(list_req)).unwrap())
    });

    let progress_noti = br#"{"jsonrpc":"2.0","method":"notifications/progress","params":{"progressToken":"tok-1","progress":50,"total":100}}"#;
    c.bench_function("notifications/progress deserialize", |b| {
        b.iter(|| serde_json::from_slice::<ClientJsonRpcMessage>(black_box(progress_noti)).unwrap())
    });

    let err_resp = br#"{"jsonrpc":"2.0","id":1,"error":{"code":-32602,"message":"Invalid params"}}"#;
    c.bench_function("error response deserialize", |b| {
        b.iter(|| serde_json::from_slice::<ClientJsonRpcMessage>(black_box(err_resp)).unwrap())
    });

    let small_resp = br#"{"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":"hello world"}],"isError":false}}"#;
    c.bench_function("tools/call response small deserialize", |b| {
        b.iter(|| serde_json::from_slice::<ServerJsonRpcMessage>(black_box(small_resp)).unwrap())
    });

    let large_resp_json = format!(
        r#"{{"jsonrpc":"2.0","id":1,"result":{{"content":[{{"type":"text","text":"{payload}"}}],"isError":false}}}}"#
    );
    c.bench_function("tools/call response 32KB deserialize", |b| {
        b.iter(|| serde_json::from_slice::<ServerJsonRpcMessage>(black_box(large_resp_json.as_bytes())).unwrap())
    });

    let tools_json: Vec<serde_json::Value> = (0..200)
        .map(|i| {
            serde_json::json!({
                "name": format!("tool_{i:04}"),
                "description": format!("Perform operation #{i} on workspace data"),
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "query": { "type": "string", "description": "Query string" },
                        "limit": { "type": "integer" }
                    },
                    "required": ["query"]
                }
            })
        })
        .collect();
    let list_tools_resp = serde_json::to_vec(&serde_json::json!({
        "jsonrpc": "2.0",
        "id": 2,
        "result": { "tools": tools_json }
    }))
    .unwrap();
    c.bench_function("tools/list response 200 tools deserialize", |b| {
        b.iter(|| serde_json::from_slice::<ServerJsonRpcMessage>(black_box(&list_tools_resp)).unwrap())
    });

    c.bench_function("jsonrpc borrowed request deserialize", |b| {
        b.iter(|| {
            serde_json::from_slice::<JsonRpcMessage<BorrowedRequest<'_>, serde_json::Value, BorrowedRequest<'_>>>(
                black_box(json),
            )
            .unwrap()
        })
    });
}

criterion_group!(benches, call_tool);
criterion_main!(benches);
