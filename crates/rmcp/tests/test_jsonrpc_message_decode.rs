#![cfg(feature = "client")]

use std::fmt;

use rmcp::model::{
    ClientJsonRpcMessage, ErrorData, JsonRpcError, JsonRpcMessage, NumberOrString, RequestId,
    ServerJsonRpcMessage,
};
use serde::de::{Deserialize, Deserializer, IgnoredAny, MapAccess, Visitor};

#[test]
fn arbitrary_field_order_and_id_forms_decode_cleanly() {
    // params before method before id before jsonrpc
    let raw = br#"{"params":{"name":"sum","arguments":{"a":1,"b":2}},"method":"tools/call","id":"req-9","jsonrpc":"2.0"}"#;
    let parsed: ClientJsonRpcMessage = serde_json::from_slice(raw).unwrap();
    match parsed {
        JsonRpcMessage::Request(req) => {
            assert_eq!(req.id, RequestId::String("req-9".into()));
        }
        other => panic!("expected Request, got {other:?}"),
    }

    // result before id before jsonrpc
    let raw_resp = br#"{"result":{},"id":7,"jsonrpc":"2.0"}"#;
    let parsed_resp: ServerJsonRpcMessage = serde_json::from_slice(raw_resp).unwrap();
    assert!(matches!(
        parsed_resp,
        JsonRpcMessage::Response(r) if r.id == RequestId::Number(7)
    ));

    // float-form integer id accepted, non-integer float rejected
    let float_id = br#"{"jsonrpc":"2.0","id":42.0,"method":"ping"}"#;
    let parsed_float: ClientJsonRpcMessage = serde_json::from_slice(float_id).unwrap();
    assert!(matches!(
        parsed_float,
        JsonRpcMessage::Request(r) if r.id == NumberOrString::Number(42)
    ));

    let frac_id = br#"{"jsonrpc":"2.0","id":42.5,"method":"ping"}"#;
    assert!(serde_json::from_slice::<ClientJsonRpcMessage>(frac_id).is_err());

    // id: null is rejected on Request/Response but accepted on Error
    assert!(
        serde_json::from_slice::<ClientJsonRpcMessage>(
            br#"{"jsonrpc":"2.0","id":null,"method":"ping"}"#
        )
        .is_err()
    );
    assert!(
        serde_json::from_slice::<ServerJsonRpcMessage>(
            br#"{"jsonrpc":"2.0","id":null,"result":{}}"#
        )
        .is_err()
    );
    let err_null: ClientJsonRpcMessage = serde_json::from_slice(
        br#"{"jsonrpc":"2.0","id":null,"error":{"code":-32603,"message":"boom"}}"#,
    )
    .unwrap();
    assert!(matches!(
        err_null,
        JsonRpcMessage::Error(JsonRpcError { id: None, .. })
    ));

    // Omitted id on Error is accepted
    let err_no_id: ClientJsonRpcMessage = serde_json::from_slice(
        br#"{"jsonrpc":"2.0","error":{"code":-32700,"message":"Parse error"}}"#,
    )
    .unwrap();
    assert!(matches!(
        err_no_id,
        JsonRpcMessage::Error(JsonRpcError {
            id: None,
            error: ErrorData { .. },
            ..
        })
    ));
}

#[test]
fn rejects_missing_duplicate_and_conflicting_envelope_fields() {
    for bad in [
        r#"{"id":1,"method":"ping"}"#,
        r#"{"jsonrpc":"1.0","id":1,"method":"ping"}"#,
        r#"{"jsonrpc":"2.0","jsonrpc":"2.0","id":1,"method":"ping"}"#,
        r#"{"jsonrpc":"2.0","id":1,"id":2,"method":"ping"}"#,
        r#"{"jsonrpc":"2.0","id":1,"result":{},"result":{}}"#,
        r#"{"jsonrpc":"2.0","id":1,"error":{"code":1,"message":"a"},"error":{"code":2,"message":"b"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"ping","method":"ping"}"#,
        r#"{"jsonrpc":"2.0","id":1}"#,
        r#"{"jsonrpc":"2.0"}"#,
    ] {
        assert!(
            serde_json::from_str::<ClientJsonRpcMessage>(bad).is_err(),
            "expected rejection for: {bad}"
        );
        assert!(
            serde_json::from_str::<ServerJsonRpcMessage>(bad).is_err(),
            "expected rejection for: {bad}"
        );
    }
}

#[test]
fn nested_borrowed_params_preserve_input_slice_lifetime() {
    struct BorrowedCall<'a> {
        method: &'a str,
        tool: &'a str,
    }

    impl<'de: 'a, 'a> Deserialize<'de> for BorrowedCall<'a> {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct V<'a>(std::marker::PhantomData<&'a ()>);
            impl<'de: 'a, 'a> Visitor<'de> for V<'a> {
                type Value = BorrowedCall<'a>;
                fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str("borrowed call")
                }
                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                    let mut method = None;
                    let mut tool = None;
                    while let Some(k) = map.next_key::<&'de str>()? {
                        match k {
                            "method" => method = Some(map.next_value::<&'a str>()?),
                            "params" => {
                                struct ParamsV<'a>(std::marker::PhantomData<&'a ()>);
                                impl<'de: 'a, 'a> serde::de::DeserializeSeed<'de> for ParamsV<'a> {
                                    type Value = &'a str;
                                    fn deserialize<D: Deserializer<'de>>(
                                        self,
                                        deserializer: D,
                                    ) -> Result<Self::Value, D::Error>
                                    {
                                        deserializer.deserialize_map(self)
                                    }
                                }
                                impl<'de: 'a, 'a> Visitor<'de> for ParamsV<'a> {
                                    type Value = &'a str;
                                    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                                        f.write_str("params")
                                    }
                                    fn visit_map<A: MapAccess<'de>>(
                                        self,
                                        mut map: A,
                                    ) -> Result<Self::Value, A::Error>
                                    {
                                        let mut name = None;
                                        while let Some(pk) = map.next_key::<&'de str>()? {
                                            if pk == "name" {
                                                name = Some(map.next_value::<&'a str>()?);
                                            } else {
                                                map.next_value::<IgnoredAny>()?;
                                            }
                                        }
                                        name.ok_or_else(|| serde::de::Error::missing_field("name"))
                                    }
                                }
                                tool =
                                    Some(map.next_value_seed(ParamsV(std::marker::PhantomData))?);
                            }
                            _ => {
                                map.next_value::<IgnoredAny>()?;
                            }
                        }
                    }
                    Ok(BorrowedCall {
                        method: method.ok_or_else(|| serde::de::Error::missing_field("method"))?,
                        tool: tool.ok_or_else(|| serde::de::Error::missing_field("params"))?,
                    })
                }
            }
            deserializer.deserialize_map(V(std::marker::PhantomData))
        }
    }

    let input = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"sum"}}"#;
    let parsed: JsonRpcMessage<BorrowedCall<'_>, serde_json::Value, serde_json::Value> =
        serde_json::from_str(input).unwrap();
    let JsonRpcMessage::Request(req) = parsed else {
        panic!("expected Request");
    };
    assert_eq!(req.request.method, "tools/call");
    assert_eq!(req.request.tool, "sum");
    let range = input.as_ptr() as usize..(input.as_ptr() as usize + input.len());
    assert!(range.contains(&(req.request.method.as_ptr() as usize)));
    assert!(range.contains(&(req.request.tool.as_ptr() as usize)));
}

#[test]
fn arbitrary_precision_floats_in_params_round_trip() {
    let input = br#"{"jsonrpc":"2.0","method":"notifications/progress","params":{"progressToken":1,"progress":0.6,"total":1.0}}"#;
    let parsed: ClientJsonRpcMessage = serde_json::from_slice(input).unwrap();
    let JsonRpcMessage::Notification(noti) = parsed else {
        panic!("expected Notification");
    };
    let encoded = serde_json::to_value(&noti).unwrap();
    assert_eq!(encoded["params"]["progress"], 0.6);
    assert_eq!(encoded["params"]["total"], 1.0);
}
