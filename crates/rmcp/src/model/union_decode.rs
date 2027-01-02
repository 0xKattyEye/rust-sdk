//! Single-pass deserializers for the MCP protocol union enums (`ClientRequest`,
//! `ServerRequest`, `ClientNotification`, `ServerNotification`, `ClientResult`,
//! and `ServerResult`).
//!
//! Replaces `#[serde(untagged)]` linear variant probing and `WithMeta`
//! `#[serde(flatten)]` buffering with:
//! - O(1) `"method"` dispatch + direct streaming `MapAccess` decoding for all
//!   request and notification unions (zero intermediate `Value` or `WithMeta`
//!   buffering on the common key order).
//! - Single-pass `MapAccess` decoding for `ServerResult` and `ClientResult`
//!   with non-poisoning direct streaming for hot payloads (`tools`, `content`,
//!   `contents`), zero-clone owned-`Value` conversion for remaining item
//!   variants, exact declaration-order precedence, and lossless `CustomResult`
//!   fallback so malformed results still surface field-level decode errors.

use std::{borrow::Cow, fmt, sync::Arc};

use serde::{
    Serialize,
    de::{
        Deserialize, DeserializeOwned, Deserializer, Error as DeError, IgnoredAny, MapAccess,
        SeqAccess, Visitor,
        value::{
            Error as ValueError, MapAccessDeserializer, SeqAccessDeserializer, StrDeserializer,
            StringDeserializer,
        },
    },
};
use serde_json::{Number, Value};

use super::{
    Annotations, AudioContent, CacheScope, CallToolRequestParams, CallToolResult, CancelTaskParams,
    CancelledNotificationParam, ClientNotification, ClientRequest, ClientResult,
    CompleteRequestParams, CompleteResult, CompletionInfo, ContentBlock,
    CreateMessageRequestParams, CreateMessageResult, CreateTaskResult, CustomNotification,
    CustomRequest, CustomResult, DetailedTask, DiscoverRequestParams, DiscoverResult,
    ElicitRequestParams, ElicitResult, ElicitationAction, EmbeddedResource, EmptyResult,
    Extensions, GetPromptRequestParams, GetPromptResult, GetSkillRequestParams, GetSkillResult,
    GetTaskParams, GetTaskResult, Icon, ImageContent, Implementation, InitializeRequestParams,
    InitializeResult, InputRequests, InputRequiredResult, JsonObject, ListPromptsResult,
    ListResourceTemplatesResult, ListResourcesResult, ListRootsRequest, ListRootsResult,
    ListSkillsResult, ListToolsResult, LoggingMessageNotificationParam, MetaObject, Notification,
    NotificationMetaObject, NotificationNoParam, NumberOrString, PaginatedRequestParams,
    PingRequest, ProgressNotificationParam, ProgressToken, Prompt, PromptMessage, ProtocolVersion,
    ReadResourceDirectoryRequestParams, ReadResourceRequestParams, ReadResourceResult, Request,
    RequestId, RequestMetaObject, RequestOptionalParam, RequestParamsMeta, Resource,
    ResourceContents, ResourceTemplate, ResourceUpdatedNotificationParam, ResultType, Role, Root,
    SamplingContent, SamplingMessage, SamplingMessageContentBlock, ServerCapabilities,
    ServerNotification, ServerRequest, ServerResult, SetLevelRequestParams, Skill,
    SubscribeRequestParams, SubscriptionsAcknowledgedNotificationParams,
    SubscriptionsListenRequestParams, SubscriptionsListenResult, Task, TaskAckResult, TaskStatus,
    TaskStatusNotificationParams, TextContent, Tool, ToolAnnotations, UnsubscribeRequestParams,
    UpdateTaskParams, cache_ttl_ms,
};

#[derive(serde::Deserialize)]
#[serde(transparent)]
struct BorrowedCowStr<'a>(#[serde(borrow)] Cow<'a, str>);

fn extensions_with_request_meta(meta: Option<JsonObject>) -> Extensions {
    let mut extensions = Extensions::new();
    if let Some(meta) = meta {
        extensions.insert(RequestMetaObject::from(meta));
    }
    extensions
}

fn extensions_with_notification_meta(meta: Option<JsonObject>) -> Extensions {
    let mut extensions = Extensions::new();
    if let Some(meta) = meta {
        extensions.insert(NotificationMetaObject::from(meta));
    }
    extensions
}

struct MetaOnlySeed;

impl<'de> serde::de::DeserializeSeed<'de> for MetaOnlySeed {
    type Value = Option<JsonObject>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_map(MetaOnlyVisitor)
    }
}

struct MetaOnlyVisitor;

impl<'de> Visitor<'de> for MetaOnlyVisitor {
    type Value = Option<JsonObject>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a params object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        drain_meta_only(&mut map)
    }
}

struct SeedOf<T>(std::marker::PhantomData<fn() -> T>);

impl<'de, T: Deserialize<'de>> serde::de::DeserializeSeed<'de> for SeedOf<T> {
    type Value = T;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        T::deserialize(deserializer)
    }
}

fn read_meta_only<'de, A: MapAccess<'de>>(map: &mut A) -> Result<Option<JsonObject>, A::Error> {
    map.next_value_seed(MetaOnlySeed)
}

fn drain_meta_only<'de, A: MapAccess<'de>>(map: &mut A) -> Result<Option<JsonObject>, A::Error> {
    let mut meta = None;
    let mut seen_first_key: Option<String> = None;
    let mut seen_second_key = false;
    while let Some(BorrowedCowStr(key)) = map.next_key::<BorrowedCowStr<'de>>()? {
        if key == "_meta" {
            if meta.is_some() {
                return Err(A::Error::duplicate_field("_meta"));
            }
            meta = Some(map.next_value::<JsonObject>()?);
        } else {
            if seen_first_key.is_none() {
                seen_first_key = Some(key.into_owned());
            } else {
                seen_second_key = true;
            }
            map.next_value::<IgnoredAny>()?;
        }
    }
    if meta.is_none()
        && !seen_second_key
        && seen_first_key.as_deref() == Some("$serde_json::private::Number")
    {
        return Err(A::Error::custom("expected params object"));
    }
    Ok(meta)
}

struct CustomParamsSeed;

impl<'de> Visitor<'de> for CustomParamsSeed {
    type Value = (Option<Value>, Option<JsonObject>);

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a params object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut rest = JsonObject::new();
        let mut meta = None;
        while let Some(BorrowedCowStr(key)) = map.next_key::<BorrowedCowStr<'de>>()? {
            if key == "_meta" {
                if meta.is_some() {
                    return Err(A::Error::duplicate_field("_meta"));
                }
                meta = Some(map.next_value::<JsonObject>()?);
            } else {
                rest.insert(key.into_owned(), map.next_value::<Value>()?);
            }
        }
        if rest.len() == 1 && rest.contains_key("$serde_json::private::Number") {
            return Err(A::Error::custom("expected params object"));
        }
        let params = if rest.is_empty() && meta.is_some() {
            None
        } else {
            Some(Value::Object(rest))
        };
        Ok((params, meta))
    }
}

fn drain_custom_params<'de, A: MapAccess<'de>>(
    map: &mut A,
) -> Result<(Option<Value>, Option<JsonObject>), A::Error> {
    struct MapSeed;
    impl<'de> serde::de::DeserializeSeed<'de> for MapSeed {
        type Value = (Option<Value>, Option<JsonObject>);
        fn deserialize<D: Deserializer<'de>>(
            self,
            deserializer: D,
        ) -> Result<Self::Value, D::Error> {
            deserializer.deserialize_map(CustomParamsSeed)
        }
    }
    map.next_value_seed(MapSeed)
}

fn split_object_meta(mut obj: JsonObject) -> (JsonObject, Option<JsonObject>) {
    let meta = obj.remove("_meta").and_then(|v| match v {
        Value::Object(m) => Some(m),
        _ => None,
    });
    (obj, meta)
}

trait RequestParamsWithMeta: Sized {
    fn take_request_meta(&mut self) -> Option<RequestMetaObject>;
}

impl RequestParamsWithMeta for DiscoverRequestParams {
    fn take_request_meta(&mut self) -> Option<RequestMetaObject> {
        None
    }
}
impl RequestParamsWithMeta for InitializeRequestParams {
    fn take_request_meta(&mut self) -> Option<RequestMetaObject> {
        self.meta.take()
    }
}
impl RequestParamsWithMeta for CompleteRequestParams {
    fn take_request_meta(&mut self) -> Option<RequestMetaObject> {
        self.meta.take()
    }
}
impl RequestParamsWithMeta for SetLevelRequestParams {
    fn take_request_meta(&mut self) -> Option<RequestMetaObject> {
        self.meta.take()
    }
}
impl RequestParamsWithMeta for GetPromptRequestParams {
    fn take_request_meta(&mut self) -> Option<RequestMetaObject> {
        self.meta.take()
    }
}
impl RequestParamsWithMeta for PaginatedRequestParams {
    fn take_request_meta(&mut self) -> Option<RequestMetaObject> {
        self.meta.take()
    }
}
impl RequestParamsWithMeta for ReadResourceRequestParams {
    fn take_request_meta(&mut self) -> Option<RequestMetaObject> {
        self.meta.take()
    }
}
impl RequestParamsWithMeta for SubscriptionsListenRequestParams {
    fn take_request_meta(&mut self) -> Option<RequestMetaObject> {
        self.meta.take()
    }
}
impl RequestParamsWithMeta for SubscribeRequestParams {
    fn take_request_meta(&mut self) -> Option<RequestMetaObject> {
        self.meta.take()
    }
}
impl RequestParamsWithMeta for UnsubscribeRequestParams {
    fn take_request_meta(&mut self) -> Option<RequestMetaObject> {
        self.meta.take()
    }
}
impl RequestParamsWithMeta for CallToolRequestParams {
    fn take_request_meta(&mut self) -> Option<RequestMetaObject> {
        self.meta.take()
    }
}
impl RequestParamsWithMeta for CreateMessageRequestParams {
    fn take_request_meta(&mut self) -> Option<RequestMetaObject> {
        self.meta.take()
    }
}
impl RequestParamsWithMeta for ElicitRequestParams {
    fn take_request_meta(&mut self) -> Option<RequestMetaObject> {
        self.meta_mut().take()
    }
}
impl RequestParamsWithMeta for GetTaskParams {
    fn take_request_meta(&mut self) -> Option<RequestMetaObject> {
        self.meta.take()
    }
}
impl RequestParamsWithMeta for UpdateTaskParams {
    fn take_request_meta(&mut self) -> Option<RequestMetaObject> {
        self.meta.take()
    }
}
impl RequestParamsWithMeta for CancelTaskParams {
    fn take_request_meta(&mut self) -> Option<RequestMetaObject> {
        self.meta.take()
    }
}
impl RequestParamsWithMeta for GetSkillRequestParams {
    fn take_request_meta(&mut self) -> Option<RequestMetaObject> {
        self.meta.take()
    }
}
impl RequestParamsWithMeta for ReadResourceDirectoryRequestParams {
    fn take_request_meta(&mut self) -> Option<RequestMetaObject> {
        self.meta.take()
    }
}

trait NotificationParamsWithMeta: Sized {
    fn take_notification_meta(&mut self) -> Option<NotificationMetaObject>;
}

impl NotificationParamsWithMeta for CancelledNotificationParam {
    fn take_notification_meta(&mut self) -> Option<NotificationMetaObject> {
        self.meta.take()
    }
}
impl NotificationParamsWithMeta for ProgressNotificationParam {
    fn take_notification_meta(&mut self) -> Option<NotificationMetaObject> {
        self.meta.take()
    }
}
impl NotificationParamsWithMeta for LoggingMessageNotificationParam {
    fn take_notification_meta(&mut self) -> Option<NotificationMetaObject> {
        self.meta.take()
    }
}
impl NotificationParamsWithMeta for ResourceUpdatedNotificationParam {
    fn take_notification_meta(&mut self) -> Option<NotificationMetaObject> {
        self.meta.take()
    }
}
impl NotificationParamsWithMeta for SubscriptionsAcknowledgedNotificationParams {
    fn take_notification_meta(&mut self) -> Option<NotificationMetaObject> {
        self.meta.take()
    }
}
impl NotificationParamsWithMeta for TaskStatusNotificationParams {
    fn take_notification_meta(&mut self) -> Option<NotificationMetaObject> {
        self.meta.take()
    }
}

fn try_request_param_from_object<P: DeserializeOwned + RequestParamsWithMeta>(
    mut obj: JsonObject,
) -> RequestParamRead<P> {
    let meta = obj.remove("_meta");
    let val = Value::Object(obj);
    match try_from_ref_value::<P>(&val) {
        Ok(mut params) => {
            let mut extensions = Extensions::new();
            if let Some(Value::Object(m)) = meta {
                extensions.insert(RequestMetaObject::from(m));
            } else if let Some(m) = params.take_request_meta() {
                extensions.insert(m);
            }
            RequestParamRead::Typed(params, extensions)
        }
        Err(_) => {
            let Value::Object(mut restored) = val else {
                unreachable!()
            };
            if let Some(m) = meta {
                restored.insert("_meta".to_owned(), m);
            }
            RequestParamRead::Custom(Some(Value::Object(restored)), Extensions::new())
        }
    }
}

fn try_notification_param_from_object<P: DeserializeOwned + NotificationParamsWithMeta>(
    mut obj: JsonObject,
) -> RequestParamRead<P> {
    let meta = obj.remove("_meta");
    let val = Value::Object(obj);
    match try_from_ref_value::<P>(&val) {
        Ok(mut params) => {
            let mut extensions = Extensions::new();
            if let Some(Value::Object(m)) = meta {
                extensions.insert(NotificationMetaObject::from(m));
            } else if let Some(m) = params.take_notification_meta() {
                extensions.insert(m);
            }
            RequestParamRead::Typed(params, extensions)
        }
        Err(_) => {
            let Value::Object(mut restored) = val else {
                unreachable!()
            };
            if let Some(m) = meta {
                restored.insert("_meta".to_owned(), m);
            }
            RequestParamRead::Custom(Some(Value::Object(restored)), Extensions::new())
        }
    }
}

/// Non-poisoning streaming decoder for `CallToolRequestParams`: decodes valid
/// `tools/call` params directly without allocating an intermediate `Value`,
/// while falling back cleanly to `CustomRequest` if any field is malformed.
enum RawObjectOrValue {
    Obj(JsonObject),
    Null,
    Other(Value),
}

impl<'de> Deserialize<'de> for RawObjectOrValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = RawObjectOrValue;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(RawObjectOrValue::Null)
            }
            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(RawObjectOrValue::Null)
            }
            fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
                Ok(RawObjectOrValue::Other(Value::Bool(v)))
            }
            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(RawObjectOrValue::Other(Value::from(v)))
            }
            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(RawObjectOrValue::Other(Value::from(v)))
            }
            fn visit_f64<E: DeError>(self, v: f64) -> Result<Self::Value, E> {
                Number::from_f64(v)
                    .map(|n| RawObjectOrValue::Other(Value::Number(n)))
                    .ok_or_else(|| E::custom("non-finite float"))
            }
            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(RawObjectOrValue::Other(Value::String(v.to_owned())))
            }
            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(RawObjectOrValue::Other(Value::String(v)))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                Value::deserialize(SeqAccessDeserializer::new(seq)).map(RawObjectOrValue::Other)
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut obj = JsonObject::new();
                while let Some((k, v)) = map.next_entry::<String, Value>()? {
                    obj.insert(k, v);
                }
                if obj.len() == 1 && obj.contains_key("$serde_json::private::Number") {
                    return Ok(RawObjectOrValue::Other(Value::Object(obj)));
                }
                Ok(RawObjectOrValue::Obj(obj))
            }
        }
        deserializer.deserialize_any(V)
    }
}

impl RawObjectOrValue {
    fn into_value(self) -> Value {
        match self {
            Self::Obj(m) => Value::Object(m),
            Self::Null => Value::Null,
            Self::Other(v) => v,
        }
    }
}

enum CallToolParamsOutcome {
    Typed(CallToolRequestParams, Extensions),
    Custom(Option<Value>, Extensions),
}

impl<'de> Deserialize<'de> for CallToolParamsOutcome {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = CallToolParamsOutcome;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a CallToolRequestParams object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut name: Option<RawString> = None;
                let mut arguments: Option<RawObjectOrValue> = None;
                let mut input_responses: Option<RawObjectOrValue> = None;
                let mut request_state: Option<RawString> = None;
                let mut meta: Option<RawMeta> = None;
                let mut extra: Vec<(String, Value)> = Vec::new();
                let mut invalid = false;

                while let Some(BorrowedCowStr(key)) = map.next_key::<BorrowedCowStr<'de>>()? {
                    match key.as_ref() {
                        "name" => {
                            if name.is_some() {
                                invalid = true;
                            }
                            name = Some(map.next_value::<RawString>()?);
                        }
                        "arguments" => {
                            if arguments.is_some() {
                                invalid = true;
                            }
                            arguments = Some(map.next_value::<RawObjectOrValue>()?);
                        }
                        "inputResponses" => {
                            if input_responses.is_some() {
                                invalid = true;
                            }
                            input_responses = Some(map.next_value::<RawObjectOrValue>()?);
                        }
                        "requestState" => {
                            if request_state.is_some() {
                                invalid = true;
                            }
                            request_state = Some(map.next_value::<RawString>()?);
                        }
                        "_meta" => {
                            if meta.is_some() {
                                invalid = true;
                            }
                            meta = Some(map.next_value::<RawMeta>()?);
                        }
                        _ => {
                            extra.push((key.into_owned(), map.next_value::<Value>()?));
                        }
                    }
                }

                let valid_name = matches!(name, Some(RawString::Str(_)));
                let valid_args = matches!(arguments, None | Some(RawObjectOrValue::Obj(_)));
                let valid_in = matches!(input_responses, None | Some(RawObjectOrValue::Obj(_)));
                let valid_rs = matches!(request_state, None | Some(RawString::Str(_)));
                let valid_meta =
                    matches!(meta, None | Some(RawMeta::Meta(_)) | Some(RawMeta::Null));

                if !invalid && valid_name && valid_args && valid_in && valid_rs && valid_meta {
                    let Some(RawString::Str(name_str)) = name else {
                        unreachable!()
                    };
                    let args = match arguments {
                        Some(RawObjectOrValue::Obj(m)) => Some(m),
                        _ => None,
                    };
                    let input_resp = match input_responses {
                        Some(RawObjectOrValue::Obj(m)) => Some(m.into_iter().collect()),
                        _ => None,
                    };
                    let req_state = match request_state {
                        Some(RawString::Str(s)) => Some(s),
                        _ => None,
                    };
                    let meta_obj = match meta {
                        Some(RawMeta::Meta(m)) => Some(m),
                        _ => None,
                    };
                    let mut extensions = Extensions::new();
                    if let Some(m) = meta_obj {
                        extensions.insert(RequestMetaObject::from(m.0));
                    }
                    return Ok(CallToolParamsOutcome::Typed(
                        CallToolRequestParams {
                            meta: None,
                            name: Cow::Owned(name_str),
                            arguments: args,
                            input_responses: input_resp,
                            request_state: req_state,
                        },
                        extensions,
                    ));
                }

                // Fall back to CustomRequest (preserving `_meta` in extensions when valid).
                let (ext_meta, keep_meta_raw) = match meta {
                    Some(RawMeta::Meta(m)) => (Some(m.0), None),
                    Some(RawMeta::Null) => (None, None),
                    Some(RawMeta::Other(v)) => (None, Some(v)),
                    None => (None, None),
                };
                let mut obj = JsonObject::new();
                for (k, v) in extra {
                    obj.insert(k, v);
                }
                if let Some(v) = name {
                    obj.insert("name".to_owned(), v.into_value());
                }
                if let Some(v) = arguments {
                    obj.insert("arguments".to_owned(), v.into_value());
                }
                if let Some(v) = input_responses {
                    obj.insert("inputResponses".to_owned(), v.into_value());
                }
                if let Some(v) = request_state {
                    obj.insert("requestState".to_owned(), v.into_value());
                }
                if let Some(v) = keep_meta_raw {
                    obj.insert("_meta".to_owned(), v);
                }
                Ok(CallToolParamsOutcome::Custom(
                    Some(Value::Object(obj)),
                    extensions_with_request_meta(ext_meta),
                ))
            }
        }
        deserializer.deserialize_map(V)
    }
}

/// Non-poisoning streaming decoder for `PaginatedRequestParams` (`cursor` + `_meta`).
enum PaginatedParamsOutcome {
    Typed(PaginatedRequestParams, Extensions),
    Custom(Option<Value>, Extensions),
}

impl<'de> Deserialize<'de> for PaginatedParamsOutcome {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = PaginatedParamsOutcome;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a PaginatedRequestParams object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut cursor: Option<RawString> = None;
                let mut meta: Option<RawMeta> = None;
                let mut extra: Vec<(String, Value)> = Vec::new();
                let mut invalid = false;

                while let Some(BorrowedCowStr(key)) = map.next_key::<BorrowedCowStr<'de>>()? {
                    match key.as_ref() {
                        "cursor" => {
                            if cursor.is_some() {
                                invalid = true;
                            }
                            cursor = Some(map.next_value::<RawString>()?);
                        }
                        "_meta" => {
                            if meta.is_some() {
                                invalid = true;
                            }
                            meta = Some(map.next_value::<RawMeta>()?);
                        }
                        _ => {
                            extra.push((key.into_owned(), map.next_value::<Value>()?));
                        }
                    }
                }

                let valid_cursor = matches!(
                    cursor,
                    None | Some(RawString::Str(_)) | Some(RawString::Other(Value::Null))
                );
                let valid_meta =
                    matches!(meta, None | Some(RawMeta::Meta(_)) | Some(RawMeta::Null));
                if !invalid && valid_cursor && valid_meta {
                    let cursor_str = match cursor {
                        Some(RawString::Str(s)) => Some(s),
                        _ => None,
                    };
                    let meta_obj = match meta {
                        Some(RawMeta::Meta(m)) => Some(m),
                        _ => None,
                    };
                    let mut extensions = Extensions::new();
                    if let Some(m) = meta_obj {
                        extensions.insert(RequestMetaObject::from(m.0));
                    }
                    return Ok(PaginatedParamsOutcome::Typed(
                        PaginatedRequestParams {
                            meta: None,
                            cursor: cursor_str,
                        },
                        extensions,
                    ));
                }

                let (ext_meta, keep_meta_raw) = match meta {
                    Some(RawMeta::Meta(m)) => (Some(m.0), None),
                    Some(RawMeta::Null) => (None, None),
                    Some(RawMeta::Other(v)) => (None, Some(v)),
                    None => (None, None),
                };
                let mut obj = JsonObject::new();
                for (k, v) in extra {
                    obj.insert(k, v);
                }
                if let Some(v) = cursor {
                    obj.insert("cursor".to_owned(), v.into_value());
                }
                if let Some(v) = keep_meta_raw {
                    obj.insert("_meta".to_owned(), v);
                }
                Ok(PaginatedParamsOutcome::Custom(
                    Some(Value::Object(obj)),
                    extensions_with_request_meta(ext_meta),
                ))
            }
        }
        deserializer.deserialize_map(V)
    }
}

#[inline]
fn cautious_capacity<T>(size_hint: Option<usize>) -> usize {
    const MAX_PREALLOC_BYTES: usize = 1024 * 1024;
    size_hint.map_or(0, |n| {
        if n == 0 {
            0
        } else {
            n.min(MAX_PREALLOC_BYTES / std::mem::size_of::<T>().max(1))
        }
    })
}

#[inline]
fn integral_f64_to_i64(f: f64) -> Option<i64> {
    const MAX_EXACT: f64 = 9_007_199_254_740_992.0; // 2^53
    (f.fract() == 0.0 && f.abs() < MAX_EXACT).then_some(f as i64)
}

enum RawProgressToken {
    Token(ProgressToken),
    Other(Value),
}

impl<'de> Deserialize<'de> for RawProgressToken {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = RawProgressToken;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a progress token")
            }
            #[inline]
            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(RawProgressToken::Token(ProgressToken(
                    NumberOrString::Number(v),
                )))
            }
            #[inline]
            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                if v <= i64::MAX as u64 {
                    Ok(RawProgressToken::Token(ProgressToken(
                        NumberOrString::Number(v as i64),
                    )))
                } else {
                    Ok(RawProgressToken::Other(Value::from(v)))
                }
            }
            #[inline]
            fn visit_f64<E: DeError>(self, v: f64) -> Result<Self::Value, E> {
                let num = Number::from_f64(v).ok_or_else(|| E::custom("non-finite float"))?;
                Ok(number_to_raw_progress_token(num))
            }
            #[inline]
            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(RawProgressToken::Token(ProgressToken(
                    NumberOrString::String(Arc::from(v)),
                )))
            }
            #[inline]
            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(RawProgressToken::Token(ProgressToken(
                    NumberOrString::String(Arc::from(v)),
                )))
            }
            fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
                Ok(RawProgressToken::Other(Value::Bool(v)))
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(RawProgressToken::Other(Value::Null))
            }
            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(RawProgressToken::Other(Value::Null))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                Value::deserialize(SeqAccessDeserializer::new(seq)).map(RawProgressToken::Other)
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                let v = Value::deserialize(MapAccessDeserializer::new(map))?;
                if let Value::Number(n) = v {
                    return Ok(number_to_raw_progress_token(n));
                }
                Ok(RawProgressToken::Other(v))
            }
        }
        deserializer.deserialize_any(V)
    }
}

#[inline]
fn number_to_raw_progress_token(num: Number) -> RawProgressToken {
    if let Some(i) = num.as_i64() {
        RawProgressToken::Token(ProgressToken(NumberOrString::Number(i)))
    } else if let Some(u) = num.as_u64() {
        if u <= i64::MAX as u64 {
            RawProgressToken::Token(ProgressToken(NumberOrString::Number(u as i64)))
        } else {
            RawProgressToken::Other(Value::Number(num))
        }
    } else if let Some(i) = num.as_f64().and_then(integral_f64_to_i64) {
        RawProgressToken::Token(ProgressToken(NumberOrString::Number(i)))
    } else {
        RawProgressToken::Other(Value::Number(num))
    }
}

impl RawProgressToken {
    #[inline(never)]
    fn into_value(self) -> Value {
        match self {
            Self::Token(ProgressToken(NumberOrString::Number(n))) => Value::Number(Number::from(n)),
            Self::Token(ProgressToken(NumberOrString::String(s))) => Value::String(s.to_string()),
            Self::Other(v) => v,
        }
    }
}

enum RawNumber {
    F64(f64),
    Null,
    Other(Value),
}

impl<'de> Deserialize<'de> for RawNumber {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = RawNumber;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON number")
            }
            #[inline]
            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(RawNumber::F64(v as f64))
            }
            #[inline]
            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(RawNumber::F64(v as f64))
            }
            #[inline]
            fn visit_f64<E: DeError>(self, v: f64) -> Result<Self::Value, E> {
                if v.is_finite() {
                    Ok(RawNumber::F64(v))
                } else {
                    Err(E::custom("non-finite float"))
                }
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(RawNumber::Null)
            }
            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(RawNumber::Null)
            }
            fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
                Ok(RawNumber::Other(Value::Bool(v)))
            }
            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(RawNumber::Other(Value::String(v.to_owned())))
            }
            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(RawNumber::Other(Value::String(v)))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                Value::deserialize(SeqAccessDeserializer::new(seq)).map(RawNumber::Other)
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                Value::deserialize(MapAccessDeserializer::new(map)).map(RawNumber::Other)
            }
        }
        deserializer.deserialize_any(V)
    }
}

impl RawNumber {
    #[inline(never)]
    fn into_value(self) -> Value {
        match self {
            Self::F64(f) => Number::from_f64(f)
                .map(Value::Number)
                .unwrap_or(Value::Null),
            Self::Null => Value::Null,
            Self::Other(v) => v,
        }
    }
}

enum ProgressParamsOutcome {
    Typed(ProgressNotificationParam, Extensions),
    Custom(Option<Value>, Extensions),
}

impl<'de> Deserialize<'de> for ProgressParamsOutcome {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct OptV;
        impl<'de> Visitor<'de> for OptV {
            type Value = ProgressParamsOutcome;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a ProgressNotificationParam object")
            }
            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(ProgressParamsOutcome::Custom(None, Extensions::new()))
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(ProgressParamsOutcome::Custom(None, Extensions::new()))
            }
            fn visit_some<D: Deserializer<'de>>(
                self,
                deserializer: D,
            ) -> Result<Self::Value, D::Error> {
                struct MapV;
                impl<'de> Visitor<'de> for MapV {
                    type Value = ProgressParamsOutcome;
                    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                        f.write_str("a ProgressNotificationParam object")
                    }
                    fn visit_map<A: MapAccess<'de>>(
                        self,
                        mut map: A,
                    ) -> Result<Self::Value, A::Error> {
                        let mut progress_token: Option<RawProgressToken> = None;
                        let mut progress: Option<RawNumber> = None;
                        let mut total: Option<RawNumber> = None;
                        let mut message: Option<RawString> = None;
                        let mut meta: Option<RawMeta> = None;
                        let mut invalid = false;

                        while let Some(BorrowedCowStr(key)) =
                            map.next_key::<BorrowedCowStr<'de>>()?
                        {
                            match key.as_ref() {
                                "progressToken" => {
                                    if progress_token.is_some() {
                                        invalid = true;
                                    }
                                    progress_token = Some(map.next_value::<RawProgressToken>()?);
                                }
                                "progress" => {
                                    if progress.is_some() {
                                        invalid = true;
                                    }
                                    progress = Some(map.next_value::<RawNumber>()?);
                                }
                                "total" => {
                                    if total.is_some() {
                                        invalid = true;
                                    }
                                    total = Some(map.next_value::<RawNumber>()?);
                                }
                                "message" => {
                                    if message.is_some() {
                                        invalid = true;
                                    }
                                    message = Some(map.next_value::<RawString>()?);
                                }
                                "_meta" => {
                                    if meta.is_some() {
                                        invalid = true;
                                    }
                                    meta = Some(map.next_value::<RawMeta>()?);
                                }
                                _ => {
                                    map.next_value::<IgnoredAny>()?;
                                }
                            }
                        }

                        let total_val: Option<Option<f64>> = match total.as_ref() {
                            None | Some(RawNumber::Null) => Some(None),
                            Some(RawNumber::F64(v)) => Some(Some(*v)),
                            Some(RawNumber::Other(Value::Number(n))) => n.as_f64().map(Some),
                            Some(RawNumber::Other(_)) => None,
                        };
                        let progress_val: Option<f64> = match progress.as_ref() {
                            Some(RawNumber::F64(v)) => Some(*v),
                            Some(RawNumber::Other(Value::Number(n))) => n.as_f64(),
                            _ => None,
                        };
                        let valid_message = matches!(
                            message,
                            None | Some(RawString::Str(_)) | Some(RawString::Other(Value::Null))
                        );
                        let valid_meta =
                            matches!(meta, None | Some(RawMeta::Meta(_)) | Some(RawMeta::Null));

                        if !invalid
                            && matches!(progress_token, Some(RawProgressToken::Token(_)))
                            && let Some(prog) = progress_val
                            && let Some(tot) = total_val
                            && valid_message
                            && valid_meta
                        {
                            let Some(RawProgressToken::Token(tok)) = progress_token.take() else {
                                unreachable!()
                            };
                            let msg = match message {
                                Some(RawString::Str(s)) => Some(s),
                                _ => None,
                            };
                            let meta_obj = match meta {
                                Some(RawMeta::Meta(m)) => Some(m),
                                _ => None,
                            };
                            let mut extensions = Extensions::new();
                            if let Some(m) = meta_obj {
                                extensions.insert(NotificationMetaObject::from(m.0));
                            }
                            return Ok(ProgressParamsOutcome::Typed(
                                ProgressNotificationParam {
                                    progress_token: tok,
                                    progress: prog,
                                    total: tot,
                                    message: msg,
                                    meta: None,
                                },
                                extensions,
                            ));
                        }

                        let (ext_meta, keep_meta_raw) = match meta {
                            Some(RawMeta::Meta(m)) => (Some(m.0), None),
                            Some(RawMeta::Null) => (None, None),
                            Some(RawMeta::Other(v)) => (None, Some(v)),
                            None => (None, None),
                        };
                        let mut obj = JsonObject::new();
                        if let Some(v) = progress_token {
                            obj.insert("progressToken".to_owned(), v.into_value());
                        }
                        if let Some(v) = progress {
                            obj.insert("progress".to_owned(), v.into_value());
                        }
                        if let Some(v) = total {
                            obj.insert("total".to_owned(), v.into_value());
                        }
                        if let Some(v) = message {
                            obj.insert("message".to_owned(), v.into_value());
                        }
                        if let Some(v) = keep_meta_raw {
                            obj.insert("_meta".to_owned(), v);
                        }
                        Ok(ProgressParamsOutcome::Custom(
                            Some(Value::Object(obj)),
                            extensions_with_notification_meta(ext_meta),
                        ))
                    }
                }
                deserializer.deserialize_map(MapV)
            }
        }
        deserializer.deserialize_option(OptV)
    }
}

enum RequestParamRead<P> {
    Typed(P, Extensions),
    Custom(Option<Value>, Extensions),
}

#[inline(never)]
fn read_request_param_or_custom<'de, P, A>(map: &mut A) -> Result<RequestParamRead<P>, A::Error>
where
    P: DeserializeOwned + RequestParamsWithMeta,
    A: MapAccess<'de>,
{
    struct ValueSeed;
    impl<'de> serde::de::DeserializeSeed<'de> for ValueSeed {
        type Value = Option<Value>;
        fn deserialize<D: Deserializer<'de>>(
            self,
            deserializer: D,
        ) -> Result<Self::Value, D::Error> {
            Option::<Value>::deserialize(deserializer)
        }
    }
    let maybe_val = map.next_value_seed(ValueSeed)?;
    match maybe_val {
        None => Ok(RequestParamRead::Custom(None, Extensions::new())),
        Some(Value::Object(obj)) => {
            let (rest, meta) = split_object_meta(obj);
            let val = Value::Object(rest);
            match try_from_ref_value::<P>(&val) {
                Ok(mut params) => {
                    let mut extensions = Extensions::new();
                    if let Some(m) = meta {
                        extensions.insert(RequestMetaObject::from(m));
                    } else if let Some(m) = params.take_request_meta() {
                        extensions.insert(m);
                    }
                    Ok(RequestParamRead::Typed(params, extensions))
                }
                Err(_) => {
                    let Value::Object(mut full) = val else {
                        unreachable!()
                    };
                    if let Some(m) = meta {
                        full.insert("_meta".to_owned(), Value::Object(m));
                    }
                    Ok(RequestParamRead::Custom(
                        Some(Value::Object(full)),
                        Extensions::new(),
                    ))
                }
            }
        }
        Some(_) => Err(A::Error::custom("expected params object")),
    }
}

#[inline(never)]
fn read_notification_param_or_custom<'de, P, A>(
    map: &mut A,
) -> Result<RequestParamRead<P>, A::Error>
where
    P: DeserializeOwned + NotificationParamsWithMeta,
    A: MapAccess<'de>,
{
    struct ValueSeed;
    impl<'de> serde::de::DeserializeSeed<'de> for ValueSeed {
        type Value = Option<Value>;
        fn deserialize<D: Deserializer<'de>>(
            self,
            deserializer: D,
        ) -> Result<Self::Value, D::Error> {
            Option::<Value>::deserialize(deserializer)
        }
    }
    let maybe_val = map.next_value_seed(ValueSeed)?;
    match maybe_val {
        None => Ok(RequestParamRead::Custom(None, Extensions::new())),
        Some(Value::Object(obj)) => {
            let (rest, meta) = split_object_meta(obj);
            let val = Value::Object(rest);
            match try_from_ref_value::<P>(&val) {
                Ok(mut params) => {
                    let mut extensions = Extensions::new();
                    if let Some(m) = meta {
                        extensions.insert(NotificationMetaObject::from(m));
                    } else if let Some(m) = params.take_notification_meta() {
                        extensions.insert(m);
                    }
                    Ok(RequestParamRead::Typed(params, extensions))
                }
                Err(_) => {
                    let Value::Object(mut full) = val else {
                        unreachable!()
                    };
                    if let Some(m) = meta {
                        full.insert("_meta".to_owned(), Value::Object(m));
                    }
                    Ok(RequestParamRead::Custom(
                        Some(Value::Object(full)),
                        Extensions::new(),
                    ))
                }
            }
        }
        Some(_) => Err(A::Error::custom("expected params object")),
    }
}

trait RequestMethodUnion: Sized {
    type Kind: Copy;

    fn classify(method: &str) -> Self::Kind;
    fn build_from_map<'de, A: MapAccess<'de>>(
        kind: Self::Kind,
        method: Cow<'de, str>,
        map: &mut A,
    ) -> Result<Self, A::Error>;
    fn build_from_value(
        kind: Self::Kind,
        method: &str,
        value: Option<Value>,
    ) -> Result<Self, &'static str>;
    fn build_absent(kind: Self::Kind, method: &str) -> Self;
    fn build_custom(method: String, params: Option<Value>, extensions: Extensions) -> Self;
}

trait NotificationMethodUnion: Sized {
    type Kind: Copy;

    fn classify(method: &str) -> Self::Kind;
    fn build_from_map<'de, A: MapAccess<'de>>(
        kind: Self::Kind,
        method: Cow<'de, str>,
        map: &mut A,
    ) -> Result<Self, A::Error>;
    fn build_from_value(
        kind: Self::Kind,
        method: &str,
        value: Option<Value>,
    ) -> Result<Self, &'static str>;
    fn build_absent(kind: Self::Kind, method: &str) -> Self;
    fn build_custom(method: String, params: Option<Value>, extensions: Extensions) -> Self;
}

fn drain_trailing_request_keys<'de, A: MapAccess<'de>>(map: &mut A) -> Result<(), A::Error> {
    while let Some(BorrowedCowStr(extra)) = map.next_key::<BorrowedCowStr<'de>>()? {
        match extra.as_ref() {
            "method" => return Err(A::Error::duplicate_field("method")),
            "params" => return Err(A::Error::duplicate_field("params")),
            _ => {
                map.next_value::<IgnoredAny>()?;
            }
        }
    }
    Ok(())
}

fn deserialize_request_union<'de, U: RequestMethodUnion, D>(deserializer: D) -> Result<U, D::Error>
where
    D: Deserializer<'de>,
{
    struct RequestUnionVisitor<U>(std::marker::PhantomData<fn() -> U>);

    impl<'de, U: RequestMethodUnion> Visitor<'de> for RequestUnionVisitor<U> {
        type Value = U;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("an MCP request object")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut kind_and_method: Option<(U::Kind, Cow<'de, str>)> = None;
            let mut buffered_params: Option<Option<Value>> = None;
            let mut params_seen = false;

            while let Some(BorrowedCowStr(key)) = map.next_key::<BorrowedCowStr<'de>>()? {
                match key.as_ref() {
                    "method" => {
                        if kind_and_method.is_some() {
                            return Err(A::Error::duplicate_field("method"));
                        }
                        let BorrowedCowStr(method) = map.next_value::<BorrowedCowStr<'de>>()?;
                        let k = U::classify(method.as_ref());
                        kind_and_method = Some((k, method));
                    }
                    "params" => {
                        if params_seen {
                            return Err(A::Error::duplicate_field("params"));
                        }
                        params_seen = true;
                        if let Some((k, method)) = kind_and_method.take() {
                            let built = U::build_from_map(k, method, &mut map)?;
                            drain_trailing_request_keys(&mut map)?;
                            return Ok(built);
                        }
                        // `params` appeared before `method`: buffer the JSON value
                        // (null allowed for optional/no-param requests) and decode
                        // once `method` is known.
                        buffered_params = Some(map.next_value::<Option<Value>>()?);
                    }
                    _ => {
                        map.next_value::<IgnoredAny>()?;
                    }
                }
            }

            let Some((k, method)) = kind_and_method else {
                return Err(A::Error::missing_field("method"));
            };

            if let Some(maybe_val) = buffered_params {
                U::build_from_value(k, method.as_ref(), maybe_val).map_err(A::Error::custom)
            } else {
                Ok(U::build_absent(k, method.as_ref()))
            }
        }
    }

    deserializer.deserialize_map(RequestUnionVisitor(std::marker::PhantomData))
}

fn deserialize_notification_union<'de, U: NotificationMethodUnion, D>(
    deserializer: D,
) -> Result<U, D::Error>
where
    D: Deserializer<'de>,
{
    struct NotificationUnionVisitor<U>(std::marker::PhantomData<fn() -> U>);

    impl<'de, U: NotificationMethodUnion> Visitor<'de> for NotificationUnionVisitor<U> {
        type Value = U;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("an MCP notification object")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut kind_and_method: Option<(U::Kind, Cow<'de, str>)> = None;
            let mut buffered_params: Option<Option<Value>> = None;
            let mut params_seen = false;

            while let Some(BorrowedCowStr(key)) = map.next_key::<BorrowedCowStr<'de>>()? {
                match key.as_ref() {
                    "method" => {
                        if kind_and_method.is_some() {
                            return Err(A::Error::duplicate_field("method"));
                        }
                        let BorrowedCowStr(method) = map.next_value::<BorrowedCowStr<'de>>()?;
                        let k = U::classify(method.as_ref());
                        kind_and_method = Some((k, method));
                    }
                    "params" => {
                        if params_seen {
                            return Err(A::Error::duplicate_field("params"));
                        }
                        params_seen = true;
                        if let Some((k, method)) = kind_and_method.take() {
                            let built = U::build_from_map(k, method, &mut map)?;
                            drain_trailing_request_keys(&mut map)?;
                            return Ok(built);
                        }
                        buffered_params = Some(map.next_value::<Option<Value>>()?);
                    }
                    _ => {
                        map.next_value::<IgnoredAny>()?;
                    }
                }
            }

            let Some((k, method)) = kind_and_method else {
                return Err(A::Error::missing_field("method"));
            };

            if let Some(maybe_val) = buffered_params {
                U::build_from_value(k, method.as_ref(), maybe_val).map_err(A::Error::custom)
            } else {
                Ok(U::build_absent(k, method.as_ref()))
            }
        }
    }

    deserializer.deserialize_map(NotificationUnionVisitor(std::marker::PhantomData))
}

// -----------------------------------------------------------------------------
// ClientRequest
// -----------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum ClientRequestKind {
    Ping,
    Initialize,
    Discover,
    Complete,
    SetLevel,
    GetPrompt,
    ListPrompts,
    ListResources,
    ListResourceTemplates,
    ReadResource,
    SubscriptionsListen,
    Subscribe,
    Unsubscribe,
    CallTool,
    ListTools,
    GetTask,
    UpdateTask,
    CancelTask,
    ListSkills,
    GetSkill,
    ReadResourceDirectory,
    Custom,
}

enum ClientReqParam {
    Initialize(InitializeRequestParams),
    Complete(CompleteRequestParams),
    SetLevel(SetLevelRequestParams),
    GetPrompt(GetPromptRequestParams),
    Paginated(PaginatedRequestParams),
    ReadResource(ReadResourceRequestParams),
    SubscriptionsListen(SubscriptionsListenRequestParams),
    Subscribe(SubscribeRequestParams),
    Unsubscribe(UnsubscribeRequestParams),
    CallTool(CallToolRequestParams),
    GetTask(GetTaskParams),
    UpdateTask(UpdateTaskParams),
    CancelTask(CancelTaskParams),
    GetSkill(GetSkillRequestParams),
    ReadResourceDirectory(ReadResourceDirectoryRequestParams),
}

#[allow(clippy::large_enum_variant)]
enum ClientReqRead {
    Typed(ClientReqParam, Extensions),
    Custom(Option<Value>, Extensions),
}

fn read_client_req_param<'de, A: MapAccess<'de>>(
    kind: ClientRequestKind,
    map: &mut A,
) -> Result<ClientReqRead, A::Error> {
    macro_rules! read_req {
        ($variant:ident, $ty:ty) => {
            match read_request_param_or_custom::<$ty, _>(map)? {
                RequestParamRead::Typed(p, ext) => {
                    Ok(ClientReqRead::Typed(ClientReqParam::$variant(p), ext))
                }
                RequestParamRead::Custom(v, ext) => Ok(ClientReqRead::Custom(v, ext)),
            }
        };
    }
    match kind {
        ClientRequestKind::Initialize => read_req!(Initialize, InitializeRequestParams),
        ClientRequestKind::Complete => read_req!(Complete, CompleteRequestParams),
        ClientRequestKind::SetLevel => read_req!(SetLevel, SetLevelRequestParams),
        ClientRequestKind::GetPrompt => read_req!(GetPrompt, GetPromptRequestParams),
        ClientRequestKind::ListPrompts
        | ClientRequestKind::ListResources
        | ClientRequestKind::ListResourceTemplates
        | ClientRequestKind::ListTools
        | ClientRequestKind::ListSkills => read_req!(Paginated, PaginatedRequestParams),
        ClientRequestKind::ReadResource => read_req!(ReadResource, ReadResourceRequestParams),
        ClientRequestKind::SubscriptionsListen => {
            read_req!(SubscriptionsListen, SubscriptionsListenRequestParams)
        }
        ClientRequestKind::Subscribe => read_req!(Subscribe, SubscribeRequestParams),
        ClientRequestKind::Unsubscribe => read_req!(Unsubscribe, UnsubscribeRequestParams),
        ClientRequestKind::CallTool => read_req!(CallTool, CallToolRequestParams),
        ClientRequestKind::GetTask => read_req!(GetTask, GetTaskParams),
        ClientRequestKind::UpdateTask => read_req!(UpdateTask, UpdateTaskParams),
        ClientRequestKind::CancelTask => read_req!(CancelTask, CancelTaskParams),
        ClientRequestKind::GetSkill => read_req!(GetSkill, GetSkillRequestParams),
        ClientRequestKind::ReadResourceDirectory => {
            read_req!(ReadResourceDirectory, ReadResourceDirectoryRequestParams)
        }
        ClientRequestKind::Ping | ClientRequestKind::Discover | ClientRequestKind::Custom => {
            unreachable!("handled directly")
        }
    }
}

fn try_client_req_param_from_object(kind: ClientRequestKind, obj: JsonObject) -> ClientReqRead {
    macro_rules! try_req {
        ($variant:ident, $ty:ty) => {
            match try_request_param_from_object::<$ty>(obj) {
                RequestParamRead::Typed(p, ext) => {
                    ClientReqRead::Typed(ClientReqParam::$variant(p), ext)
                }
                RequestParamRead::Custom(v, ext) => ClientReqRead::Custom(v, ext),
            }
        };
    }
    match kind {
        ClientRequestKind::Initialize => try_req!(Initialize, InitializeRequestParams),
        ClientRequestKind::Complete => try_req!(Complete, CompleteRequestParams),
        ClientRequestKind::SetLevel => try_req!(SetLevel, SetLevelRequestParams),
        ClientRequestKind::GetPrompt => try_req!(GetPrompt, GetPromptRequestParams),
        ClientRequestKind::ListPrompts
        | ClientRequestKind::ListResources
        | ClientRequestKind::ListResourceTemplates
        | ClientRequestKind::ListTools
        | ClientRequestKind::ListSkills => try_req!(Paginated, PaginatedRequestParams),
        ClientRequestKind::ReadResource => try_req!(ReadResource, ReadResourceRequestParams),
        ClientRequestKind::SubscriptionsListen => {
            try_req!(SubscriptionsListen, SubscriptionsListenRequestParams)
        }
        ClientRequestKind::Subscribe => try_req!(Subscribe, SubscribeRequestParams),
        ClientRequestKind::Unsubscribe => try_req!(Unsubscribe, UnsubscribeRequestParams),
        ClientRequestKind::CallTool => try_req!(CallTool, CallToolRequestParams),
        ClientRequestKind::GetTask => try_req!(GetTask, GetTaskParams),
        ClientRequestKind::UpdateTask => try_req!(UpdateTask, UpdateTaskParams),
        ClientRequestKind::CancelTask => try_req!(CancelTask, CancelTaskParams),
        ClientRequestKind::GetSkill => try_req!(GetSkill, GetSkillRequestParams),
        ClientRequestKind::ReadResourceDirectory => {
            try_req!(ReadResourceDirectory, ReadResourceDirectoryRequestParams)
        }
        ClientRequestKind::Ping | ClientRequestKind::Discover | ClientRequestKind::Custom => {
            unreachable!("handled directly")
        }
    }
}

impl ClientRequest {
    fn wrap_typed(kind: ClientRequestKind, read: ClientReqRead, method: &str) -> Self {
        match (kind, read) {
            (
                ClientRequestKind::Initialize,
                ClientReqRead::Typed(ClientReqParam::Initialize(params), extensions),
            ) => Self::InitializeRequest(Request {
                method: Default::default(),
                params,
                extensions,
            }),
            (
                ClientRequestKind::Complete,
                ClientReqRead::Typed(ClientReqParam::Complete(params), extensions),
            ) => Self::CompleteRequest(Request {
                method: Default::default(),
                params,
                extensions,
            }),
            (
                ClientRequestKind::SetLevel,
                ClientReqRead::Typed(ClientReqParam::SetLevel(params), extensions),
            ) => Self::SetLevelRequest(Request {
                method: Default::default(),
                params,
                extensions,
            }),
            (
                ClientRequestKind::GetPrompt,
                ClientReqRead::Typed(ClientReqParam::GetPrompt(params), extensions),
            ) => Self::GetPromptRequest(Request {
                method: Default::default(),
                params,
                extensions,
            }),
            (
                ClientRequestKind::ListPrompts,
                ClientReqRead::Typed(ClientReqParam::Paginated(params), extensions),
            ) => Self::ListPromptsRequest(RequestOptionalParam {
                method: Default::default(),
                params: Some(params),
                extensions,
            }),
            (
                ClientRequestKind::ListResources,
                ClientReqRead::Typed(ClientReqParam::Paginated(params), extensions),
            ) => Self::ListResourcesRequest(RequestOptionalParam {
                method: Default::default(),
                params: Some(params),
                extensions,
            }),
            (
                ClientRequestKind::ListResourceTemplates,
                ClientReqRead::Typed(ClientReqParam::Paginated(params), extensions),
            ) => Self::ListResourceTemplatesRequest(RequestOptionalParam {
                method: Default::default(),
                params: Some(params),
                extensions,
            }),
            (
                ClientRequestKind::ReadResource,
                ClientReqRead::Typed(ClientReqParam::ReadResource(params), extensions),
            ) => Self::ReadResourceRequest(Request {
                method: Default::default(),
                params,
                extensions,
            }),
            (
                ClientRequestKind::SubscriptionsListen,
                ClientReqRead::Typed(ClientReqParam::SubscriptionsListen(params), extensions),
            ) => Self::SubscriptionsListenRequest(Request {
                method: Default::default(),
                params,
                extensions,
            }),
            (
                ClientRequestKind::Subscribe,
                ClientReqRead::Typed(ClientReqParam::Subscribe(params), extensions),
            ) => Self::SubscribeRequest(Request {
                method: Default::default(),
                params,
                extensions,
            }),
            (
                ClientRequestKind::Unsubscribe,
                ClientReqRead::Typed(ClientReqParam::Unsubscribe(params), extensions),
            ) => Self::UnsubscribeRequest(Request {
                method: Default::default(),
                params,
                extensions,
            }),
            (
                ClientRequestKind::CallTool,
                ClientReqRead::Typed(ClientReqParam::CallTool(params), extensions),
            ) => Self::CallToolRequest(Request {
                method: Default::default(),
                params,
                extensions,
            }),
            (
                ClientRequestKind::ListTools,
                ClientReqRead::Typed(ClientReqParam::Paginated(params), extensions),
            ) => Self::ListToolsRequest(RequestOptionalParam {
                method: Default::default(),
                params: Some(params),
                extensions,
            }),
            (
                ClientRequestKind::GetTask,
                ClientReqRead::Typed(ClientReqParam::GetTask(params), extensions),
            ) => Self::GetTaskRequest(Request {
                method: Default::default(),
                params,
                extensions,
            }),
            (
                ClientRequestKind::UpdateTask,
                ClientReqRead::Typed(ClientReqParam::UpdateTask(params), extensions),
            ) => Self::UpdateTaskRequest(Request {
                method: Default::default(),
                params,
                extensions,
            }),
            (
                ClientRequestKind::CancelTask,
                ClientReqRead::Typed(ClientReqParam::CancelTask(params), extensions),
            ) => Self::CancelTaskRequest(Request {
                method: Default::default(),
                params,
                extensions,
            }),
            (
                ClientRequestKind::ListSkills,
                ClientReqRead::Typed(ClientReqParam::Paginated(params), extensions),
            ) => Self::ListSkillsRequest(RequestOptionalParam {
                method: Default::default(),
                params: Some(params),
                extensions,
            }),
            (
                ClientRequestKind::GetSkill,
                ClientReqRead::Typed(ClientReqParam::GetSkill(params), extensions),
            ) => Self::GetSkillRequest(Request {
                method: Default::default(),
                params,
                extensions,
            }),
            (
                ClientRequestKind::ReadResourceDirectory,
                ClientReqRead::Typed(ClientReqParam::ReadResourceDirectory(params), extensions),
            ) => Self::ReadResourceDirectoryRequest(Request {
                method: Default::default(),
                params,
                extensions,
            }),
            (_, ClientReqRead::Custom(params, extensions)) => {
                Self::build_custom(method.to_owned(), params, extensions)
            }
            _ => unreachable!("mismatched ClientRequestKind and params type"),
        }
    }
}

impl RequestMethodUnion for ClientRequest {
    type Kind = ClientRequestKind;

    fn classify(method: &str) -> Self::Kind {
        match method {
            "ping" => Self::Kind::Ping,
            "initialize" => Self::Kind::Initialize,
            "server/discover" => Self::Kind::Discover,
            "completion/complete" => Self::Kind::Complete,
            "logging/setLevel" => Self::Kind::SetLevel,
            "prompts/get" => Self::Kind::GetPrompt,
            "prompts/list" => Self::Kind::ListPrompts,
            "resources/list" => Self::Kind::ListResources,
            "resources/templates/list" => Self::Kind::ListResourceTemplates,
            "resources/read" => Self::Kind::ReadResource,
            "subscriptions/listen" => Self::Kind::SubscriptionsListen,
            "resources/subscribe" => Self::Kind::Subscribe,
            "resources/unsubscribe" => Self::Kind::Unsubscribe,
            "tools/call" => Self::Kind::CallTool,
            "tools/list" => Self::Kind::ListTools,
            "tasks/get" => Self::Kind::GetTask,
            "tasks/update" => Self::Kind::UpdateTask,
            "tasks/cancel" => Self::Kind::CancelTask,
            "skills/list" => Self::Kind::ListSkills,
            "skills/get" => Self::Kind::GetSkill,
            "resources/directory/read" => Self::Kind::ReadResourceDirectory,
            _ => Self::Kind::Custom,
        }
    }

    fn build_from_map<'de, A: MapAccess<'de>>(
        kind: Self::Kind,
        method: Cow<'de, str>,
        map: &mut A,
    ) -> Result<Self, A::Error> {
        match kind {
            Self::Kind::Ping => Ok(Self::PingRequest(PingRequest {
                method: Default::default(),
                extensions: extensions_with_request_meta(read_meta_only(map)?),
            })),
            Self::Kind::Custom => {
                let (params, meta) = drain_custom_params(map)?;
                Ok(Self::build_custom(
                    method.into_owned(),
                    params,
                    extensions_with_request_meta(meta),
                ))
            }
            Self::Kind::CallTool => match map
                .next_value_seed(SeedOf::<CallToolParamsOutcome>(std::marker::PhantomData))?
            {
                CallToolParamsOutcome::Typed(params, extensions) => {
                    Ok(Self::CallToolRequest(Request {
                        method: Default::default(),
                        params,
                        extensions,
                    }))
                }
                CallToolParamsOutcome::Custom(params, extensions) => {
                    Ok(Self::build_custom(method.into_owned(), params, extensions))
                }
            },
            Self::Kind::ListPrompts
            | Self::Kind::ListResources
            | Self::Kind::ListResourceTemplates
            | Self::Kind::ListTools
            | Self::Kind::ListSkills => {
                match map
                    .next_value_seed(SeedOf::<PaginatedParamsOutcome>(std::marker::PhantomData))?
                {
                    PaginatedParamsOutcome::Typed(params, extensions) => Ok(Self::wrap_typed(
                        kind,
                        ClientReqRead::Typed(ClientReqParam::Paginated(params), extensions),
                        "",
                    )),
                    PaginatedParamsOutcome::Custom(params, extensions) => {
                        Ok(Self::build_custom(method.into_owned(), params, extensions))
                    }
                }
            }
            Self::Kind::Discover => {
                match read_request_param_or_custom::<DiscoverRequestParams, _>(map)? {
                    RequestParamRead::Typed(_, extensions) => Ok(Self::DiscoverRequest(Request {
                        method: Default::default(),
                        params: DiscoverRequestParams {},
                        extensions,
                    })),
                    RequestParamRead::Custom(params, extensions) => {
                        Ok(Self::build_custom(method.into_owned(), params, extensions))
                    }
                }
            }
            other => Ok(Self::wrap_typed(
                other,
                read_client_req_param(other, map)?,
                method.as_ref(),
            )),
        }
    }

    fn build_from_value(
        kind: Self::Kind,
        method: &str,
        value: Option<Value>,
    ) -> Result<Self, &'static str> {
        let Some(val) = value else {
            return Ok(Self::build_absent(kind, method));
        };
        let Value::Object(obj) = val else {
            return Err("expected params object");
        };
        Ok(match kind {
            Self::Kind::Ping => {
                let (_, meta) = split_object_meta(obj);
                Self::PingRequest(PingRequest {
                    method: Default::default(),
                    extensions: extensions_with_request_meta(meta),
                })
            }
            Self::Kind::Custom => {
                let (rest, meta) = split_object_meta(obj);
                Self::build_custom(
                    method.to_owned(),
                    Some(Value::Object(rest)),
                    extensions_with_request_meta(meta),
                )
            }
            Self::Kind::Discover => {
                let (rest, meta) = split_object_meta(obj);
                if rest.is_empty() {
                    Self::DiscoverRequest(Request {
                        method: Default::default(),
                        params: DiscoverRequestParams {},
                        extensions: extensions_with_request_meta(meta),
                    })
                } else {
                    let mut full = rest;
                    if let Some(m) = meta {
                        full.insert("_meta".to_owned(), Value::Object(m));
                    }
                    Self::build_custom(
                        method.to_owned(),
                        Some(Value::Object(full)),
                        Extensions::new(),
                    )
                }
            }
            other => Self::wrap_typed(other, try_client_req_param_from_object(other, obj), method),
        })
    }

    fn build_absent(kind: Self::Kind, method: &str) -> Self {
        match kind {
            Self::Kind::Ping => Self::PingRequest(PingRequest {
                method: Default::default(),
                extensions: Extensions::new(),
            }),
            Self::Kind::ListPrompts => Self::ListPromptsRequest(RequestOptionalParam {
                method: Default::default(),
                params: None,
                extensions: Extensions::new(),
            }),
            Self::Kind::ListResources => Self::ListResourcesRequest(RequestOptionalParam {
                method: Default::default(),
                params: None,
                extensions: Extensions::new(),
            }),
            Self::Kind::ListResourceTemplates => {
                Self::ListResourceTemplatesRequest(RequestOptionalParam {
                    method: Default::default(),
                    params: None,
                    extensions: Extensions::new(),
                })
            }
            Self::Kind::ListTools => Self::ListToolsRequest(RequestOptionalParam {
                method: Default::default(),
                params: None,
                extensions: Extensions::new(),
            }),
            Self::Kind::ListSkills => Self::ListSkillsRequest(RequestOptionalParam {
                method: Default::default(),
                params: None,
                extensions: Extensions::new(),
            }),
            Self::Kind::Initialize
            | Self::Kind::Discover
            | Self::Kind::Complete
            | Self::Kind::SetLevel
            | Self::Kind::GetPrompt
            | Self::Kind::ReadResource
            | Self::Kind::SubscriptionsListen
            | Self::Kind::Subscribe
            | Self::Kind::Unsubscribe
            | Self::Kind::CallTool
            | Self::Kind::GetTask
            | Self::Kind::UpdateTask
            | Self::Kind::CancelTask
            | Self::Kind::GetSkill
            | Self::Kind::ReadResourceDirectory
            | Self::Kind::Custom => Self::build_custom(method.to_owned(), None, Extensions::new()),
        }
    }

    fn build_custom(method: String, params: Option<Value>, extensions: Extensions) -> Self {
        Self::CustomRequest(CustomRequest {
            extensions,
            method,
            params,
        })
    }
}

impl<'de> Deserialize<'de> for ClientRequest {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserialize_request_union::<Self, D>(deserializer)
    }
}

// -----------------------------------------------------------------------------
// ServerRequest
// -----------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum ServerRequestKind {
    Ping,
    CreateMessage,
    ListRoots,
    Elicit,
    Custom,
}

impl RequestMethodUnion for ServerRequest {
    type Kind = ServerRequestKind;

    fn classify(method: &str) -> Self::Kind {
        match method {
            "ping" => Self::Kind::Ping,
            "sampling/createMessage" => Self::Kind::CreateMessage,
            "roots/list" => Self::Kind::ListRoots,
            "elicitation/create" => Self::Kind::Elicit,
            _ => Self::Kind::Custom,
        }
    }

    fn build_from_map<'de, A: MapAccess<'de>>(
        kind: Self::Kind,
        method: Cow<'de, str>,
        map: &mut A,
    ) -> Result<Self, A::Error> {
        match kind {
            Self::Kind::Ping => Ok(Self::PingRequest(PingRequest {
                method: Default::default(),
                extensions: extensions_with_request_meta(read_meta_only(map)?),
            })),
            Self::Kind::CreateMessage => Ok(
                match read_request_param_or_custom::<CreateMessageRequestParams, _>(map)? {
                    RequestParamRead::Typed(params, extensions) => {
                        Self::CreateMessageRequest(Request {
                            method: Default::default(),
                            params,
                            extensions,
                        })
                    }
                    RequestParamRead::Custom(params, extensions) => {
                        Self::build_custom(method.into_owned(), params, extensions)
                    }
                },
            ),
            Self::Kind::ListRoots => Ok(Self::ListRootsRequest(ListRootsRequest {
                method: Default::default(),
                extensions: extensions_with_request_meta(read_meta_only(map)?),
            })),
            Self::Kind::Elicit => Ok(
                match read_request_param_or_custom::<ElicitRequestParams, _>(map)? {
                    RequestParamRead::Typed(params, extensions) => Self::ElicitRequest(Request {
                        method: Default::default(),
                        params,
                        extensions,
                    }),
                    RequestParamRead::Custom(params, extensions) => {
                        Self::build_custom(method.into_owned(), params, extensions)
                    }
                },
            ),
            Self::Kind::Custom => {
                let (params, meta) = drain_custom_params(map)?;
                Ok(Self::build_custom(
                    method.into_owned(),
                    params,
                    extensions_with_request_meta(meta),
                ))
            }
        }
    }

    fn build_from_value(
        kind: Self::Kind,
        method: &str,
        value: Option<Value>,
    ) -> Result<Self, &'static str> {
        let Some(val) = value else {
            return Ok(Self::build_absent(kind, method));
        };
        let Value::Object(obj) = val else {
            return Err("expected params object");
        };
        Ok(match kind {
            Self::Kind::Ping => {
                let (_, meta) = split_object_meta(obj);
                Self::PingRequest(PingRequest {
                    method: Default::default(),
                    extensions: extensions_with_request_meta(meta),
                })
            }
            Self::Kind::ListRoots => {
                let (_, meta) = split_object_meta(obj);
                Self::ListRootsRequest(ListRootsRequest {
                    method: Default::default(),
                    extensions: extensions_with_request_meta(meta),
                })
            }
            Self::Kind::CreateMessage => {
                match try_request_param_from_object::<CreateMessageRequestParams>(obj) {
                    RequestParamRead::Typed(params, extensions) => {
                        Self::CreateMessageRequest(Request {
                            method: Default::default(),
                            params,
                            extensions,
                        })
                    }
                    RequestParamRead::Custom(params, extensions) => {
                        Self::build_custom(method.to_owned(), params, extensions)
                    }
                }
            }
            Self::Kind::Elicit => match try_request_param_from_object::<ElicitRequestParams>(obj) {
                RequestParamRead::Typed(params, extensions) => Self::ElicitRequest(Request {
                    method: Default::default(),
                    params,
                    extensions,
                }),
                RequestParamRead::Custom(params, extensions) => {
                    Self::build_custom(method.to_owned(), params, extensions)
                }
            },
            Self::Kind::Custom => {
                let (rest, meta) = split_object_meta(obj);
                Self::build_custom(
                    method.to_owned(),
                    Some(Value::Object(rest)),
                    extensions_with_request_meta(meta),
                )
            }
        })
    }

    fn build_absent(kind: Self::Kind, method: &str) -> Self {
        match kind {
            Self::Kind::Ping => Self::PingRequest(PingRequest {
                method: Default::default(),
                extensions: Extensions::new(),
            }),
            Self::Kind::ListRoots => Self::ListRootsRequest(ListRootsRequest {
                method: Default::default(),
                extensions: Extensions::new(),
            }),
            Self::Kind::CreateMessage | Self::Kind::Elicit | Self::Kind::Custom => {
                Self::build_custom(method.to_owned(), None, Extensions::new())
            }
        }
    }

    fn build_custom(method: String, params: Option<Value>, extensions: Extensions) -> Self {
        Self::CustomRequest(CustomRequest {
            extensions,
            method,
            params,
        })
    }
}

impl<'de> Deserialize<'de> for ServerRequest {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserialize_request_union::<Self, D>(deserializer)
    }
}

// -----------------------------------------------------------------------------
// ClientNotification
// -----------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum ClientNotificationKind {
    Cancelled,
    Progress,
    Initialized,
    RootsListChanged,
    Custom,
}

enum ClientNotiParam {
    Cancelled(CancelledNotificationParam),
    Progress(ProgressNotificationParam),
}

impl ClientNotification {
    fn wrap_typed(
        kind: ClientNotificationKind,
        read: RequestParamRead<ClientNotiParam>,
        method: &str,
    ) -> Self {
        match (kind, read) {
            (
                ClientNotificationKind::Cancelled,
                RequestParamRead::Typed(ClientNotiParam::Cancelled(params), extensions),
            ) => Self::CancelledNotification(Notification {
                method: Default::default(),
                params,
                extensions,
            }),
            (
                ClientNotificationKind::Progress,
                RequestParamRead::Typed(ClientNotiParam::Progress(params), extensions),
            ) => Self::ProgressNotification(Notification {
                method: Default::default(),
                params,
                extensions,
            }),
            (_, RequestParamRead::Custom(params, extensions)) => {
                Self::build_custom(method.to_owned(), params, extensions)
            }
            _ => unreachable!("mismatched ClientNotificationKind and params type"),
        }
    }
}

impl NotificationMethodUnion for ClientNotification {
    type Kind = ClientNotificationKind;

    fn classify(method: &str) -> Self::Kind {
        match method {
            "notifications/cancelled" => Self::Kind::Cancelled,
            "notifications/progress" => Self::Kind::Progress,
            "notifications/initialized" => Self::Kind::Initialized,
            "notifications/roots/list_changed" => Self::Kind::RootsListChanged,
            _ => Self::Kind::Custom,
        }
    }

    fn build_from_map<'de, A: MapAccess<'de>>(
        kind: Self::Kind,
        method: Cow<'de, str>,
        map: &mut A,
    ) -> Result<Self, A::Error> {
        match kind {
            Self::Kind::Cancelled => {
                let read = match read_notification_param_or_custom::<CancelledNotificationParam, _>(
                    map,
                )? {
                    RequestParamRead::Typed(p, ext) => {
                        RequestParamRead::Typed(ClientNotiParam::Cancelled(p), ext)
                    }
                    RequestParamRead::Custom(v, ext) => RequestParamRead::Custom(v, ext),
                };
                Ok(Self::wrap_typed(kind, read, method.as_ref()))
            }
            Self::Kind::Progress => {
                let read = match map.next_value::<ProgressParamsOutcome>()? {
                    ProgressParamsOutcome::Typed(p, ext) => {
                        RequestParamRead::Typed(ClientNotiParam::Progress(p), ext)
                    }
                    ProgressParamsOutcome::Custom(v, ext) => RequestParamRead::Custom(v, ext),
                };
                Ok(Self::wrap_typed(kind, read, method.as_ref()))
            }
            Self::Kind::Initialized => Ok(Self::InitializedNotification(NotificationNoParam {
                method: Default::default(),
                extensions: extensions_with_notification_meta(read_meta_only(map)?),
            })),
            Self::Kind::RootsListChanged => {
                Ok(Self::RootsListChangedNotification(NotificationNoParam {
                    method: Default::default(),
                    extensions: extensions_with_notification_meta(read_meta_only(map)?),
                }))
            }
            Self::Kind::Custom => {
                let (params, meta) = drain_custom_params(map)?;
                Ok(Self::build_custom(
                    method.into_owned(),
                    params,
                    extensions_with_notification_meta(meta),
                ))
            }
        }
    }

    fn build_from_value(
        kind: Self::Kind,
        method: &str,
        value: Option<Value>,
    ) -> Result<Self, &'static str> {
        let Some(val) = value else {
            return Ok(Self::build_absent(kind, method));
        };
        let Value::Object(obj) = val else {
            return Err("expected params object");
        };
        Ok(match kind {
            Self::Kind::Cancelled => {
                let read =
                    match try_notification_param_from_object::<CancelledNotificationParam>(obj) {
                        RequestParamRead::Typed(p, ext) => {
                            RequestParamRead::Typed(ClientNotiParam::Cancelled(p), ext)
                        }
                        RequestParamRead::Custom(v, ext) => RequestParamRead::Custom(v, ext),
                    };
                Self::wrap_typed(kind, read, method)
            }
            Self::Kind::Progress => {
                let read =
                    match try_notification_param_from_object::<ProgressNotificationParam>(obj) {
                        RequestParamRead::Typed(p, ext) => {
                            RequestParamRead::Typed(ClientNotiParam::Progress(p), ext)
                        }
                        RequestParamRead::Custom(v, ext) => RequestParamRead::Custom(v, ext),
                    };
                Self::wrap_typed(kind, read, method)
            }
            Self::Kind::Initialized => {
                let (_, meta) = split_object_meta(obj);
                Self::InitializedNotification(NotificationNoParam {
                    method: Default::default(),
                    extensions: extensions_with_notification_meta(meta),
                })
            }
            Self::Kind::RootsListChanged => {
                let (_, meta) = split_object_meta(obj);
                Self::RootsListChangedNotification(NotificationNoParam {
                    method: Default::default(),
                    extensions: extensions_with_notification_meta(meta),
                })
            }
            Self::Kind::Custom => {
                let (rest, meta) = split_object_meta(obj);
                Self::build_custom(
                    method.to_owned(),
                    Some(Value::Object(rest)),
                    extensions_with_notification_meta(meta),
                )
            }
        })
    }

    fn build_absent(kind: Self::Kind, method: &str) -> Self {
        match kind {
            Self::Kind::Initialized => Self::InitializedNotification(NotificationNoParam {
                method: Default::default(),
                extensions: Extensions::new(),
            }),
            Self::Kind::RootsListChanged => {
                Self::RootsListChangedNotification(NotificationNoParam {
                    method: Default::default(),
                    extensions: Extensions::new(),
                })
            }
            Self::Kind::Cancelled | Self::Kind::Progress | Self::Kind::Custom => {
                Self::build_custom(method.to_owned(), None, Extensions::new())
            }
        }
    }

    fn build_custom(method: String, params: Option<Value>, extensions: Extensions) -> Self {
        Self::CustomNotification(CustomNotification {
            extensions,
            method,
            params,
        })
    }
}

impl<'de> Deserialize<'de> for ClientNotification {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserialize_notification_union::<Self, D>(deserializer)
    }
}

// -----------------------------------------------------------------------------
// ServerNotification
// -----------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum ServerNotificationKind {
    Cancelled,
    Progress,
    LoggingMessage,
    ResourceUpdated,
    ResourceListChanged,
    ToolListChanged,
    PromptListChanged,
    SubscriptionsAcknowledged,
    TaskStatus,
    Custom,
}

enum ServerNotiParam {
    Cancelled(CancelledNotificationParam),
    Progress(ProgressNotificationParam),
    LoggingMessage(LoggingMessageNotificationParam),
    ResourceUpdated(ResourceUpdatedNotificationParam),
    SubscriptionsAcknowledged(SubscriptionsAcknowledgedNotificationParams),
    TaskStatus(TaskStatusNotificationParams),
}

enum ServerNotiRead {
    Typed(ServerNotiParam, Extensions),
    Custom(Option<Value>, Extensions),
}

fn read_server_noti_param<'de, A: MapAccess<'de>>(
    kind: ServerNotificationKind,
    map: &mut A,
) -> Result<ServerNotiRead, A::Error> {
    macro_rules! read_noti {
        ($variant:ident, $ty:ty) => {
            match read_notification_param_or_custom::<$ty, _>(map)? {
                RequestParamRead::Typed(p, ext) => {
                    Ok(ServerNotiRead::Typed(ServerNotiParam::$variant(p), ext))
                }
                RequestParamRead::Custom(v, ext) => Ok(ServerNotiRead::Custom(v, ext)),
            }
        };
    }
    match kind {
        ServerNotificationKind::Cancelled => read_noti!(Cancelled, CancelledNotificationParam),
        ServerNotificationKind::Progress => match map.next_value::<ProgressParamsOutcome>()? {
            ProgressParamsOutcome::Typed(p, ext) => {
                Ok(ServerNotiRead::Typed(ServerNotiParam::Progress(p), ext))
            }
            ProgressParamsOutcome::Custom(v, ext) => Ok(ServerNotiRead::Custom(v, ext)),
        },
        ServerNotificationKind::LoggingMessage => {
            read_noti!(LoggingMessage, LoggingMessageNotificationParam)
        }
        ServerNotificationKind::ResourceUpdated => {
            read_noti!(ResourceUpdated, ResourceUpdatedNotificationParam)
        }
        ServerNotificationKind::SubscriptionsAcknowledged => {
            read_noti!(
                SubscriptionsAcknowledged,
                SubscriptionsAcknowledgedNotificationParams
            )
        }
        ServerNotificationKind::TaskStatus => {
            read_noti!(TaskStatus, TaskStatusNotificationParams)
        }
        ServerNotificationKind::ResourceListChanged
        | ServerNotificationKind::ToolListChanged
        | ServerNotificationKind::PromptListChanged
        | ServerNotificationKind::Custom => unreachable!("handled directly"),
    }
}

fn try_server_noti_param_from_object(
    kind: ServerNotificationKind,
    obj: JsonObject,
) -> ServerNotiRead {
    macro_rules! try_noti {
        ($variant:ident, $ty:ty) => {
            match try_notification_param_from_object::<$ty>(obj) {
                RequestParamRead::Typed(p, ext) => {
                    ServerNotiRead::Typed(ServerNotiParam::$variant(p), ext)
                }
                RequestParamRead::Custom(v, ext) => ServerNotiRead::Custom(v, ext),
            }
        };
    }
    match kind {
        ServerNotificationKind::Cancelled => try_noti!(Cancelled, CancelledNotificationParam),
        ServerNotificationKind::Progress => try_noti!(Progress, ProgressNotificationParam),
        ServerNotificationKind::LoggingMessage => {
            try_noti!(LoggingMessage, LoggingMessageNotificationParam)
        }
        ServerNotificationKind::ResourceUpdated => {
            try_noti!(ResourceUpdated, ResourceUpdatedNotificationParam)
        }
        ServerNotificationKind::SubscriptionsAcknowledged => {
            try_noti!(
                SubscriptionsAcknowledged,
                SubscriptionsAcknowledgedNotificationParams
            )
        }
        ServerNotificationKind::TaskStatus => {
            try_noti!(TaskStatus, TaskStatusNotificationParams)
        }
        ServerNotificationKind::ResourceListChanged
        | ServerNotificationKind::ToolListChanged
        | ServerNotificationKind::PromptListChanged
        | ServerNotificationKind::Custom => unreachable!("handled directly"),
    }
}

impl ServerNotification {
    fn wrap_typed(kind: ServerNotificationKind, read: ServerNotiRead, method: &str) -> Self {
        match (kind, read) {
            (
                ServerNotificationKind::Cancelled,
                ServerNotiRead::Typed(ServerNotiParam::Cancelled(params), extensions),
            ) => Self::CancelledNotification(Notification {
                method: Default::default(),
                params,
                extensions,
            }),
            (
                ServerNotificationKind::Progress,
                ServerNotiRead::Typed(ServerNotiParam::Progress(params), extensions),
            ) => Self::ProgressNotification(Notification {
                method: Default::default(),
                params,
                extensions,
            }),
            (
                ServerNotificationKind::LoggingMessage,
                ServerNotiRead::Typed(ServerNotiParam::LoggingMessage(params), extensions),
            ) => Self::LoggingMessageNotification(Notification {
                method: Default::default(),
                params,
                extensions,
            }),
            (
                ServerNotificationKind::ResourceUpdated,
                ServerNotiRead::Typed(ServerNotiParam::ResourceUpdated(params), extensions),
            ) => Self::ResourceUpdatedNotification(Notification {
                method: Default::default(),
                params,
                extensions,
            }),
            (
                ServerNotificationKind::SubscriptionsAcknowledged,
                ServerNotiRead::Typed(
                    ServerNotiParam::SubscriptionsAcknowledged(params),
                    extensions,
                ),
            ) => Self::SubscriptionsAcknowledgedNotification(Notification {
                method: Default::default(),
                params,
                extensions,
            }),
            (
                ServerNotificationKind::TaskStatus,
                ServerNotiRead::Typed(ServerNotiParam::TaskStatus(params), extensions),
            ) => Self::TaskStatusNotification(Notification {
                method: Default::default(),
                params,
                extensions,
            }),
            (_, ServerNotiRead::Custom(params, extensions)) => {
                Self::build_custom(method.to_owned(), params, extensions)
            }
            _ => unreachable!("mismatched ServerNotificationKind and params type"),
        }
    }
}

impl NotificationMethodUnion for ServerNotification {
    type Kind = ServerNotificationKind;

    fn classify(method: &str) -> Self::Kind {
        match method {
            "notifications/cancelled" => Self::Kind::Cancelled,
            "notifications/progress" => Self::Kind::Progress,
            "notifications/message" => Self::Kind::LoggingMessage,
            "notifications/resources/updated" => Self::Kind::ResourceUpdated,
            "notifications/resources/list_changed" => Self::Kind::ResourceListChanged,
            "notifications/tools/list_changed" => Self::Kind::ToolListChanged,
            "notifications/prompts/list_changed" => Self::Kind::PromptListChanged,
            "notifications/subscriptions/acknowledged" => Self::Kind::SubscriptionsAcknowledged,
            "notifications/tasks" => Self::Kind::TaskStatus,
            _ => Self::Kind::Custom,
        }
    }

    fn build_from_map<'de, A: MapAccess<'de>>(
        kind: Self::Kind,
        method: Cow<'de, str>,
        map: &mut A,
    ) -> Result<Self, A::Error> {
        match kind {
            Self::Kind::ResourceListChanged => {
                Ok(Self::ResourceListChangedNotification(NotificationNoParam {
                    method: Default::default(),
                    extensions: extensions_with_notification_meta(read_meta_only(map)?),
                }))
            }
            Self::Kind::ToolListChanged => {
                Ok(Self::ToolListChangedNotification(NotificationNoParam {
                    method: Default::default(),
                    extensions: extensions_with_notification_meta(read_meta_only(map)?),
                }))
            }
            Self::Kind::PromptListChanged => {
                Ok(Self::PromptListChangedNotification(NotificationNoParam {
                    method: Default::default(),
                    extensions: extensions_with_notification_meta(read_meta_only(map)?),
                }))
            }
            Self::Kind::Custom => {
                let (params, meta) = drain_custom_params(map)?;
                Ok(Self::build_custom(
                    method.into_owned(),
                    params,
                    extensions_with_notification_meta(meta),
                ))
            }
            other => Ok(Self::wrap_typed(
                other,
                read_server_noti_param(other, map)?,
                method.as_ref(),
            )),
        }
    }

    fn build_from_value(
        kind: Self::Kind,
        method: &str,
        value: Option<Value>,
    ) -> Result<Self, &'static str> {
        let Some(val) = value else {
            return Ok(Self::build_absent(kind, method));
        };
        let Value::Object(obj) = val else {
            return Err("expected params object");
        };
        Ok(match kind {
            Self::Kind::ResourceListChanged => {
                let (_, meta) = split_object_meta(obj);
                Self::ResourceListChangedNotification(NotificationNoParam {
                    method: Default::default(),
                    extensions: extensions_with_notification_meta(meta),
                })
            }
            Self::Kind::ToolListChanged => {
                let (_, meta) = split_object_meta(obj);
                Self::ToolListChangedNotification(NotificationNoParam {
                    method: Default::default(),
                    extensions: extensions_with_notification_meta(meta),
                })
            }
            Self::Kind::PromptListChanged => {
                let (_, meta) = split_object_meta(obj);
                Self::PromptListChangedNotification(NotificationNoParam {
                    method: Default::default(),
                    extensions: extensions_with_notification_meta(meta),
                })
            }
            Self::Kind::Custom => {
                let (rest, meta) = split_object_meta(obj);
                Self::build_custom(
                    method.to_owned(),
                    Some(Value::Object(rest)),
                    extensions_with_notification_meta(meta),
                )
            }
            other => Self::wrap_typed(other, try_server_noti_param_from_object(other, obj), method),
        })
    }

    fn build_absent(kind: Self::Kind, method: &str) -> Self {
        match kind {
            Self::Kind::ResourceListChanged => {
                Self::ResourceListChangedNotification(NotificationNoParam {
                    method: Default::default(),
                    extensions: Extensions::new(),
                })
            }
            Self::Kind::ToolListChanged => Self::ToolListChangedNotification(NotificationNoParam {
                method: Default::default(),
                extensions: Extensions::new(),
            }),
            Self::Kind::PromptListChanged => {
                Self::PromptListChangedNotification(NotificationNoParam {
                    method: Default::default(),
                    extensions: Extensions::new(),
                })
            }
            Self::Kind::Cancelled
            | Self::Kind::Progress
            | Self::Kind::LoggingMessage
            | Self::Kind::ResourceUpdated
            | Self::Kind::SubscriptionsAcknowledged
            | Self::Kind::TaskStatus
            | Self::Kind::Custom => Self::build_custom(method.to_owned(), None, Extensions::new()),
        }
    }

    fn build_custom(method: String, params: Option<Value>, extensions: Extensions) -> Self {
        Self::CustomNotification(CustomNotification {
            extensions,
            method,
            params,
        })
    }
}

impl<'de> Deserialize<'de> for ServerNotification {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserialize_notification_union::<Self, D>(deserializer)
    }
}

// -----------------------------------------------------------------------------
// Non-poisoning raw field decoders & zero-clone owned Value deserializer
// -----------------------------------------------------------------------------

enum RawString {
    Str(String),
    Other(Value),
}

impl<'de> Deserialize<'de> for RawString {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = RawString;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
            #[inline]
            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(RawString::Str(v.to_owned()))
            }
            #[inline]
            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(RawString::Str(v))
            }
            #[inline(never)]
            fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
                Ok(RawString::Other(Value::Bool(v)))
            }
            #[inline(never)]
            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(RawString::Other(Value::from(v)))
            }
            #[inline(never)]
            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(RawString::Other(Value::from(v)))
            }
            #[inline(never)]
            fn visit_f64<E: DeError>(self, v: f64) -> Result<Self::Value, E> {
                Number::from_f64(v)
                    .map(|n| RawString::Other(Value::Number(n)))
                    .ok_or_else(|| E::custom("non-finite float"))
            }
            #[inline(never)]
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(RawString::Other(Value::Null))
            }
            #[inline(never)]
            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(RawString::Other(Value::Null))
            }
            #[inline(never)]
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                Value::deserialize(SeqAccessDeserializer::new(seq)).map(RawString::Other)
            }
            #[inline(never)]
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                Value::deserialize(MapAccessDeserializer::new(map)).map(RawString::Other)
            }
        }
        deserializer.deserialize_any(V)
    }
}

impl RawString {
    #[inline(never)]
    fn into_value(self) -> Value {
        match self {
            Self::Str(s) => Value::String(s),
            Self::Other(v) => v,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    fn into_option_string(self) -> Result<Option<String>, Value> {
        match self {
            Self::Str(s) => Ok(Some(s)),
            Self::Other(Value::Null) => Ok(None),
            Self::Other(v) => Err(v),
        }
    }
}

enum RawBool {
    Bool(bool),
    Null,
    Other(Value),
}

impl<'de> Deserialize<'de> for RawBool {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = RawBool;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
                Ok(RawBool::Bool(v))
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(RawBool::Null)
            }
            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(RawBool::Null)
            }
            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(RawBool::Other(Value::String(v.to_owned())))
            }
            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(RawBool::Other(Value::String(v)))
            }
            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(RawBool::Other(Value::from(v)))
            }
            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(RawBool::Other(Value::from(v)))
            }
            fn visit_f64<E: DeError>(self, v: f64) -> Result<Self::Value, E> {
                Number::from_f64(v)
                    .map(|n| RawBool::Other(Value::Number(n)))
                    .ok_or_else(|| E::custom("non-finite float"))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                Value::deserialize(SeqAccessDeserializer::new(seq)).map(RawBool::Other)
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                Value::deserialize(MapAccessDeserializer::new(map)).map(RawBool::Other)
            }
        }
        deserializer.deserialize_any(V)
    }
}

impl RawBool {
    fn into_value(self) -> Value {
        match self {
            Self::Bool(b) => Value::Bool(b),
            Self::Null => Value::Null,
            Self::Other(v) => v,
        }
    }
}

enum RawMeta {
    Meta(MetaObject),
    Null,
    Other(Value),
}

impl<'de> Deserialize<'de> for RawMeta {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = RawMeta;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
            #[inline(never)]
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(RawMeta::Null)
            }
            #[inline(never)]
            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(RawMeta::Null)
            }
            #[inline(never)]
            fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
                Ok(RawMeta::Other(Value::Bool(v)))
            }
            #[inline(never)]
            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(RawMeta::Other(Value::from(v)))
            }
            #[inline(never)]
            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(RawMeta::Other(Value::from(v)))
            }
            #[inline(never)]
            fn visit_f64<E: DeError>(self, v: f64) -> Result<Self::Value, E> {
                Number::from_f64(v)
                    .map(|n| RawMeta::Other(Value::Number(n)))
                    .ok_or_else(|| E::custom("non-finite float"))
            }
            #[inline(never)]
            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(RawMeta::Other(Value::String(v.to_owned())))
            }
            #[inline(never)]
            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(RawMeta::Other(Value::String(v)))
            }
            #[inline(never)]
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                Value::deserialize(SeqAccessDeserializer::new(seq)).map(RawMeta::Other)
            }
            #[inline]
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut obj = JsonObject::new();
                while let Some((k, v)) = map.next_entry::<String, Value>()? {
                    obj.insert(k, v);
                }
                if obj.len() == 1 && obj.contains_key("$serde_json::private::Number") {
                    return Ok(RawMeta::Other(Value::Object(obj)));
                }
                Ok(RawMeta::Meta(MetaObject(obj)))
            }
        }
        deserializer.deserialize_any(V)
    }
}

impl RawMeta {
    #[inline(never)]
    fn into_value(self) -> Value {
        match self {
            Self::Meta(m) => Value::Object(m.0),
            Self::Null => Value::Null,
            Self::Other(v) => v,
        }
    }
}

/// Zero-clone owned `Value` deserializer: moves `String` keys/values and `Map`
/// entries directly into the target type without cloning.
struct OwnedValueDe(Value);

struct OwnedValueMapAccess {
    iter: serde_json::map::IntoIter,
    pending: Option<Value>,
}

impl<'de> MapAccess<'de> for OwnedValueMapAccess {
    type Error = ValueError;

    fn next_key_seed<K: serde::de::DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Self::Error> {
        match self.iter.next() {
            Some((k, v)) => {
                self.pending = Some(v);
                seed.deserialize(StringDeserializer::new(k)).map(Some)
            }
            None => Ok(None),
        }
    }

    fn next_value_seed<V: serde::de::DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<V::Value, Self::Error> {
        let v = self
            .pending
            .take()
            .ok_or_else(|| serde::de::Error::custom("value requested before key"))?;
        seed.deserialize(OwnedValueDe(v))
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.iter.size_hint().0)
    }
}

struct OwnedValueSeqAccess {
    iter: std::vec::IntoIter<Value>,
}

impl<'de> SeqAccess<'de> for OwnedValueSeqAccess {
    type Error = ValueError;

    fn next_element_seed<T: serde::de::DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, Self::Error> {
        match self.iter.next() {
            Some(v) => seed.deserialize(OwnedValueDe(v)).map(Some),
            None => Ok(None),
        }
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.iter.size_hint().0)
    }
}

struct OwnedNumberDeserializer(Number);

impl<'de> Deserializer<'de> for OwnedNumberDeserializer {
    type Error = ValueError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        if let Some(u) = self.0.as_u64() {
            visitor.visit_u64(u)
        } else if let Some(i) = self.0.as_i64() {
            visitor.visit_i64(i)
        } else if let Some(f) = self.0.as_f64() {
            visitor.visit_f64(f)
        } else {
            Err(serde::de::Error::custom("number out of range"))
        }
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf option unit unit_struct newtype_struct seq tuple
        tuple_struct map struct enum identifier ignored_any
    }
}

struct OwnedEnumAccess {
    variant: String,
    value: Option<Value>,
}

impl<'de> serde::de::EnumAccess<'de> for OwnedEnumAccess {
    type Error = ValueError;
    type Variant = Self;

    fn variant_seed<V: serde::de::DeserializeSeed<'de>>(
        self,
        seed: V,
    ) -> Result<(V::Value, Self::Variant), Self::Error> {
        let val = seed.deserialize(StrDeserializer::<ValueError>::new(&self.variant))?;
        Ok((val, self))
    }
}

impl<'de> serde::de::VariantAccess<'de> for OwnedEnumAccess {
    type Error = ValueError;

    fn unit_variant(self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn newtype_variant_seed<T: serde::de::DeserializeSeed<'de>>(
        self,
        seed: T,
    ) -> Result<T::Value, Self::Error> {
        let v = self
            .value
            .ok_or_else(|| serde::de::Error::custom("missing variant value"))?;
        seed.deserialize(OwnedValueDe(v))
    }

    fn tuple_variant<V: Visitor<'de>>(
        self,
        _len: usize,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        let v = self
            .value
            .ok_or_else(|| serde::de::Error::custom("missing variant value"))?;
        OwnedValueDe(v).deserialize_seq(visitor)
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        let v = self
            .value
            .ok_or_else(|| serde::de::Error::custom("missing variant value"))?;
        OwnedValueDe(v).deserialize_map(visitor)
    }
}

impl<'de> Deserializer<'de> for OwnedValueDe {
    type Error = ValueError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match self.0 {
            Value::Null => visitor.visit_unit(),
            Value::Bool(b) => visitor.visit_bool(b),
            Value::Number(n) => OwnedNumberDeserializer(n).deserialize_any(visitor),
            Value::String(s) => visitor.visit_string(s),
            Value::Array(seq) => visitor.visit_seq(OwnedValueSeqAccess {
                iter: seq.into_iter(),
            }),
            Value::Object(map) => visitor.visit_map(OwnedValueMapAccess {
                iter: map.into_iter(),
                pending: None,
            }),
        }
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match self.0 {
            Value::Null => visitor.visit_none(),
            other => visitor.visit_some(OwnedValueDe(other)),
        }
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        match self.0 {
            Value::String(s) => visitor.visit_enum(StrDeserializer::<ValueError>::new(&s)),
            Value::Object(map) => {
                let mut iter = map.into_iter();
                if let Some((k, v)) = iter.next()
                    && iter.next().is_none()
                {
                    return visitor.visit_enum(OwnedEnumAccess {
                        variant: k,
                        value: Some(v),
                    });
                }
                Err(serde::de::Error::custom("expected single-entry enum map"))
            }
            _ => Err(serde::de::Error::custom("expected string or map for enum")),
        }
    }

    fn deserialize_bytes<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.deserialize_any(visitor)
    }

    fn deserialize_byte_buf<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.deserialize_any(visitor)
    }

    fn deserialize_str<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.deserialize_any(visitor)
    }

    fn deserialize_string<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.deserialize_any(visitor)
    }

    fn deserialize_bool<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match self.0 {
            Value::Bool(b) => visitor.visit_bool(b),
            _ => self.deserialize_any(visitor),
        }
    }

    fn deserialize_map<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match self.0 {
            Value::Object(map) => visitor.visit_map(OwnedValueMapAccess {
                iter: map.into_iter(),
                pending: None,
            }),
            _ => self.deserialize_any(visitor),
        }
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.deserialize_map(visitor)
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match self.0 {
            Value::Array(seq) => visitor.visit_seq(OwnedValueSeqAccess {
                iter: seq.into_iter(),
            }),
            _ => self.deserialize_any(visitor),
        }
    }

    fn deserialize_tuple<V: Visitor<'de>>(
        self,
        _len: usize,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.deserialize_seq(visitor)
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _len: usize,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.deserialize_seq(visitor)
    }

    serde::forward_to_deserialize_any! {
        i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char
        unit unit_struct identifier ignored_any
    }
}

fn from_owned_value<T: DeserializeOwned>(value: Value) -> Result<T, ValueError> {
    T::deserialize(OwnedValueDe(value))
}

struct RefValueDe<'a>(&'a Value);

struct RefValueMapAccess<'a> {
    iter: serde_json::map::Iter<'a>,
    pending: Option<&'a Value>,
}

impl<'de> MapAccess<'de> for RefValueMapAccess<'de> {
    type Error = ValueError;

    fn next_key_seed<K: serde::de::DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Self::Error> {
        match self.iter.next() {
            Some((k, v)) => {
                self.pending = Some(v);
                seed.deserialize(StrDeserializer::new(k.as_str())).map(Some)
            }
            None => Ok(None),
        }
    }

    fn next_value_seed<V: serde::de::DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<V::Value, Self::Error> {
        let v = self
            .pending
            .take()
            .ok_or_else(|| serde::de::Error::custom("value requested before key"))?;
        seed.deserialize(RefValueDe(v))
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.iter.size_hint().0)
    }
}

struct RefValueSeqAccess<'a> {
    iter: std::slice::Iter<'a, Value>,
}

impl<'de> SeqAccess<'de> for RefValueSeqAccess<'de> {
    type Error = ValueError;

    fn next_element_seed<T: serde::de::DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, Self::Error> {
        match self.iter.next() {
            Some(v) => seed.deserialize(RefValueDe(v)).map(Some),
            None => Ok(None),
        }
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.iter.size_hint().0)
    }
}

impl<'de> Deserializer<'de> for RefValueDe<'de> {
    type Error = ValueError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match self.0 {
            Value::Null => visitor.visit_unit(),
            Value::Bool(b) => visitor.visit_bool(*b),
            Value::Number(n) => OwnedNumberDeserializer(n.clone()).deserialize_any(visitor),
            Value::String(s) => visitor.visit_str(s),
            Value::Array(seq) => visitor.visit_seq(RefValueSeqAccess { iter: seq.iter() }),
            Value::Object(map) => visitor.visit_map(RefValueMapAccess {
                iter: map.iter(),
                pending: None,
            }),
        }
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match self.0 {
            Value::Null => visitor.visit_none(),
            other => visitor.visit_some(RefValueDe(other)),
        }
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        match self.0 {
            Value::String(s) => visitor.visit_enum(StrDeserializer::<ValueError>::new(s.as_str())),
            Value::Object(map) => {
                let mut iter = map.iter();
                if let Some((k, v)) = iter.next()
                    && iter.next().is_none()
                {
                    return visitor.visit_enum(RefEnumAccess {
                        variant: k.as_str(),
                        value: Some(v),
                    });
                }
                Err(serde::de::Error::custom("expected single-entry enum map"))
            }
            _ => Err(serde::de::Error::custom("expected string or map for enum")),
        }
    }

    fn deserialize_bytes<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.deserialize_any(visitor)
    }

    fn deserialize_byte_buf<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.deserialize_any(visitor)
    }

    fn deserialize_str<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.deserialize_any(visitor)
    }

    fn deserialize_string<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.deserialize_any(visitor)
    }

    fn deserialize_bool<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match self.0 {
            Value::Bool(b) => visitor.visit_bool(*b),
            _ => self.deserialize_any(visitor),
        }
    }

    fn deserialize_map<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match self.0 {
            Value::Object(map) => visitor.visit_map(RefValueMapAccess {
                iter: map.iter(),
                pending: None,
            }),
            _ => self.deserialize_any(visitor),
        }
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.deserialize_map(visitor)
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match self.0 {
            Value::Array(seq) => visitor.visit_seq(RefValueSeqAccess { iter: seq.iter() }),
            _ => self.deserialize_any(visitor),
        }
    }

    fn deserialize_tuple<V: Visitor<'de>>(
        self,
        _len: usize,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.deserialize_seq(visitor)
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _len: usize,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.deserialize_seq(visitor)
    }

    serde::forward_to_deserialize_any! {
        i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char
        unit unit_struct identifier ignored_any
    }
}

struct RefEnumAccess<'a> {
    variant: &'a str,
    value: Option<&'a Value>,
}

impl<'de> serde::de::EnumAccess<'de> for RefEnumAccess<'de> {
    type Error = ValueError;
    type Variant = Self;

    fn variant_seed<V: serde::de::DeserializeSeed<'de>>(
        self,
        seed: V,
    ) -> Result<(V::Value, Self::Variant), Self::Error> {
        let val = seed.deserialize(StrDeserializer::<ValueError>::new(self.variant))?;
        Ok((val, self))
    }
}

impl<'de> serde::de::VariantAccess<'de> for RefEnumAccess<'de> {
    type Error = ValueError;

    fn unit_variant(self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn newtype_variant_seed<T: serde::de::DeserializeSeed<'de>>(
        self,
        seed: T,
    ) -> Result<T::Value, Self::Error> {
        let v = self
            .value
            .ok_or_else(|| serde::de::Error::custom("missing variant value"))?;
        seed.deserialize(RefValueDe(v))
    }

    fn tuple_variant<V: Visitor<'de>>(
        self,
        _len: usize,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        let v = self
            .value
            .ok_or_else(|| serde::de::Error::custom("missing variant value"))?;
        RefValueDe(v).deserialize_seq(visitor)
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        let v = self
            .value
            .ok_or_else(|| serde::de::Error::custom("missing variant value"))?;
        RefValueDe(v).deserialize_map(visitor)
    }
}

fn try_from_ref_value<T: DeserializeOwned>(value: &Value) -> Result<T, ValueError> {
    T::deserialize(RefValueDe(value))
}

// -----------------------------------------------------------------------------
// Direct streaming ResourceContents (for ReadResourceResult)
// -----------------------------------------------------------------------------

struct RawResourceContents {
    uri: Option<RawString>,
    mime_type: Option<RawString>,
    text: Option<RawString>,
    blob: Option<RawString>,
    meta: Option<RawMeta>,
    extra: Vec<(String, Value)>,
    invalid: bool,
}

impl<'de> Deserialize<'de> for RawResourceContents {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = RawResourceContents;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a ResourceContents object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut out = RawResourceContents {
                    uri: None,
                    mime_type: None,
                    text: None,
                    blob: None,
                    meta: None,
                    extra: Vec::new(),
                    invalid: false,
                };
                while let Some(BorrowedCowStr(key)) = map.next_key::<BorrowedCowStr<'de>>()? {
                    match key.as_ref() {
                        "text" => {
                            if out.text.is_some() {
                                out.invalid = true;
                            }
                            out.text = Some(map.next_value::<RawString>()?);
                        }
                        "blob" => {
                            if out.blob.is_some() {
                                out.invalid = true;
                            }
                            out.blob = Some(map.next_value::<RawString>()?);
                        }
                        "uri" => {
                            if out.uri.is_some() {
                                out.invalid = true;
                            }
                            out.uri = Some(map.next_value::<RawString>()?);
                        }
                        "mimeType" => {
                            if out.mime_type.is_some() {
                                out.invalid = true;
                            }
                            out.mime_type = Some(map.next_value::<RawString>()?);
                        }
                        "_meta" => {
                            if out.meta.is_some() {
                                out.invalid = true;
                            }
                            out.meta = Some(map.next_value::<RawMeta>()?);
                        }
                        _ => {
                            out.extra
                                .push((key.into_owned(), map.next_value::<Value>()?));
                        }
                    }
                }
                Ok(out)
            }
        }
        deserializer.deserialize_any(V)
    }
}

impl RawResourceContents {
    #[inline]
    fn into_typed(mut self) -> Result<ResourceContents, Self> {
        if self.invalid || (self.text.is_some() == self.blob.is_some()) {
            return Err(self);
        }
        if !matches!(self.uri, Some(RawString::Str(_))) {
            return Err(self);
        }
        if matches!(self.meta, Some(RawMeta::Other(_)))
            || matches!(
                self.mime_type,
                Some(RawString::Other(ref v)) if !v.is_null()
            )
        {
            return Err(self);
        }
        let Some(RawString::Str(uri)) = self.uri.take() else {
            unreachable!()
        };
        let meta = match self.meta.take() {
            Some(RawMeta::Meta(m)) => Some(m),
            _ => None,
        };
        let mime_type = match self.mime_type.take() {
            Some(RawString::Str(m)) => Some(m),
            _ => None,
        };
        if let Some(RawString::Str(text)) = self.text.take() {
            return Ok(ResourceContents::TextResourceContents {
                uri,
                mime_type,
                text,
                meta,
            });
        }
        if let Some(RawString::Str(blob)) = self.blob.take() {
            return Ok(ResourceContents::BlobResourceContents {
                uri,
                mime_type,
                blob,
                meta,
            });
        }
        Err(self)
    }

    #[inline(never)]
    fn into_value(self) -> Value {
        let mut obj = JsonObject::new();
        for (k, v) in self.extra {
            obj.insert(k, v);
        }
        if let Some(u) = self.uri {
            obj.insert("uri".to_owned(), u.into_value());
        }
        if let Some(m) = self.mime_type {
            obj.insert("mimeType".to_owned(), m.into_value());
        }
        if let Some(t) = self.text {
            obj.insert("text".to_owned(), t.into_value());
        }
        if let Some(b) = self.blob {
            obj.insert("blob".to_owned(), b.into_value());
        }
        if let Some(m) = self.meta {
            obj.insert("_meta".to_owned(), m.into_value());
        }
        Value::Object(obj)
    }
}

fn typed_resource_contents_to_value(rc: ResourceContents) -> Value {
    let mut m = JsonObject::new();
    match rc {
        ResourceContents::TextResourceContents {
            uri,
            mime_type,
            text,
            meta,
        } => {
            m.insert("uri".to_owned(), Value::String(uri));
            if let Some(mt) = mime_type {
                m.insert("mimeType".to_owned(), Value::String(mt));
            }
            m.insert("text".to_owned(), Value::String(text));
            if let Some(meta) = meta {
                m.insert("_meta".to_owned(), Value::Object(meta.0));
            }
        }
        ResourceContents::BlobResourceContents {
            uri,
            mime_type,
            blob,
            meta,
        } => {
            m.insert("uri".to_owned(), Value::String(uri));
            if let Some(mt) = mime_type {
                m.insert("mimeType".to_owned(), Value::String(mt));
            }
            m.insert("blob".to_owned(), Value::String(blob));
            if let Some(meta) = meta {
                m.insert("_meta".to_owned(), Value::Object(meta.0));
            }
        }
    }
    Value::Object(m)
}

enum ContentsField {
    Typed(Vec<ResourceContents>),
    Raw(Value),
}

impl ContentsField {
    fn into_value(self) -> Value {
        match self {
            Self::Typed(list) => Value::Array(
                list.into_iter()
                    .map(typed_resource_contents_to_value)
                    .collect(),
            ),
            Self::Raw(v) => v,
        }
    }
}

#[inline(never)]
fn fallback_contents_to_raw<'de, A: SeqAccess<'de>>(
    typed: Vec<ResourceContents>,
    raw_first: Value,
    mut seq: A,
) -> Result<ContentsField, A::Error> {
    let mut raw = Vec::with_capacity(typed.len() + 1);
    for prev in typed {
        raw.push(typed_resource_contents_to_value(prev));
    }
    raw.push(raw_first);
    while let Some(v) = seq.next_element::<Value>()? {
        raw.push(v);
    }
    Ok(ContentsField::Raw(Value::Array(raw)))
}

impl<'de> Deserialize<'de> for ContentsField {
    #[inline]
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = ContentsField;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a contents array")
            }
            #[inline]
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut typed =
                    Vec::with_capacity(cautious_capacity::<ResourceContents>(seq.size_hint()));
                while let Some(item) = seq.next_element::<RawResourceContents>()? {
                    match item.into_typed() {
                        Ok(rc) => typed.push(rc),
                        Err(raw_first) => {
                            return fallback_contents_to_raw(typed, raw_first.into_value(), seq);
                        }
                    }
                }
                Ok(ContentsField::Typed(typed))
            }
            #[inline(never)]
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(ContentsField::Raw(Value::Null))
            }
            #[inline(never)]
            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(ContentsField::Raw(Value::Null))
            }
            #[inline(never)]
            fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
                Ok(ContentsField::Raw(Value::Bool(v)))
            }
            #[inline(never)]
            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(ContentsField::Raw(Value::from(v)))
            }
            #[inline(never)]
            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(ContentsField::Raw(Value::from(v)))
            }
            #[inline(never)]
            fn visit_f64<E: DeError>(self, v: f64) -> Result<Self::Value, E> {
                Number::from_f64(v)
                    .map(|n| ContentsField::Raw(Value::Number(n)))
                    .ok_or_else(|| E::custom("non-finite float"))
            }
            #[inline(never)]
            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(ContentsField::Raw(Value::String(v.to_owned())))
            }
            #[inline(never)]
            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(ContentsField::Raw(Value::String(v)))
            }
            #[inline(never)]
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                Value::deserialize(MapAccessDeserializer::new(map)).map(ContentsField::Raw)
            }
        }
        deserializer.deserialize_any(V)
    }
}

// -----------------------------------------------------------------------------
// Direct streaming ContentBlock (for CallToolResult & CreateMessageResult)
// -----------------------------------------------------------------------------

struct RawContentBlock {
    block_type: Option<RawString>,
    text: Option<RawString>,
    data: Option<RawString>,
    mime_type: Option<RawString>,
    resource: Option<RawResourceContents>,
    uri: Option<RawString>,
    name: Option<RawString>,
    title: Option<RawString>,
    description: Option<RawString>,
    size: Option<Value>,
    icons: Option<Value>,
    annotations: Option<Value>,
    meta: Option<RawMeta>,
    extra: Vec<(String, Value)>,
    invalid: bool,
}

impl<'de> Deserialize<'de> for RawContentBlock {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = RawContentBlock;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a ContentBlock object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut out = RawContentBlock {
                    block_type: None,
                    text: None,
                    data: None,
                    mime_type: None,
                    resource: None,
                    uri: None,
                    name: None,
                    title: None,
                    description: None,
                    size: None,
                    icons: None,
                    annotations: None,
                    meta: None,
                    extra: Vec::new(),
                    invalid: false,
                };
                while let Some(BorrowedCowStr(key)) = map.next_key::<BorrowedCowStr<'de>>()? {
                    match key.as_ref() {
                        "type" => {
                            if out.block_type.is_some() {
                                out.invalid = true;
                            }
                            out.block_type = Some(map.next_value::<RawString>()?);
                        }
                        "text" => {
                            if out.text.is_some() {
                                out.invalid = true;
                            }
                            out.text = Some(map.next_value::<RawString>()?);
                        }
                        "data" => {
                            if out.data.is_some() {
                                out.invalid = true;
                            }
                            out.data = Some(map.next_value::<RawString>()?);
                        }
                        "mimeType" => {
                            if out.mime_type.is_some() {
                                out.invalid = true;
                            }
                            out.mime_type = Some(map.next_value::<RawString>()?);
                        }
                        "resource" => {
                            if out.resource.is_some() {
                                out.invalid = true;
                            }
                            out.resource = Some(map.next_value::<RawResourceContents>()?);
                        }
                        "uri" => {
                            if out.uri.is_some() {
                                out.invalid = true;
                            }
                            out.uri = Some(map.next_value::<RawString>()?);
                        }
                        "name" => {
                            if out.name.is_some() {
                                out.invalid = true;
                            }
                            out.name = Some(map.next_value::<RawString>()?);
                        }
                        "title" => {
                            if out.title.is_some() {
                                out.invalid = true;
                            }
                            out.title = Some(map.next_value::<RawString>()?);
                        }
                        "description" => {
                            if out.description.is_some() {
                                out.invalid = true;
                            }
                            out.description = Some(map.next_value::<RawString>()?);
                        }
                        "size" => {
                            if out.size.is_some() {
                                out.invalid = true;
                            }
                            out.size = Some(map.next_value::<Value>()?);
                        }
                        "icons" => {
                            if out.icons.is_some() {
                                out.invalid = true;
                            }
                            out.icons = Some(map.next_value::<Value>()?);
                        }
                        "annotations" => {
                            if out.annotations.is_some() {
                                out.invalid = true;
                            }
                            out.annotations = Some(map.next_value::<Value>()?);
                        }
                        "_meta" => {
                            if out.meta.is_some() {
                                out.invalid = true;
                            }
                            out.meta = Some(map.next_value::<RawMeta>()?);
                        }
                        _ => {
                            out.extra
                                .push((key.into_owned(), map.next_value::<Value>()?));
                        }
                    }
                }
                Ok(out)
            }
        }
        deserializer.deserialize_any(V)
    }
}

impl RawContentBlock {
    fn invalid_for_variant(&self) -> bool {
        if self.invalid {
            return true;
        }
        match self.block_type.as_ref().and_then(RawString::as_str) {
            Some("text") => self.data.is_some() || self.resource.is_some(),
            Some("image" | "audio") => self.text.is_some() || self.resource.is_some(),
            Some("resource") => self.text.is_some() || self.data.is_some(),
            Some("resource_link") => self.text.is_some() || self.data.is_some(),
            _ => true,
        }
    }

    #[inline]
    #[allow(clippy::result_large_err)]
    fn into_typed(mut self) -> Result<ContentBlock, Self> {
        if self.invalid_for_variant() {
            return Err(self);
        }
        let tag = match self.block_type.as_ref().and_then(RawString::as_str) {
            Some(t) => t,
            None => return Err(self),
        };
        match tag {
            "text" => {
                if !matches!(self.text, Some(RawString::Str(_))) {
                    return Err(self);
                }
                let annotations = match self.annotations.take() {
                    None | Some(Value::Null) => None,
                    Some(v) => match from_owned_value::<Annotations>(v) {
                        Ok(a) => Some(a),
                        Err(_) => return Err(self),
                    },
                };
                let meta = match self.meta.take() {
                    None | Some(RawMeta::Null) => None,
                    Some(RawMeta::Meta(m)) => Some(m),
                    Some(RawMeta::Other(_)) => return Err(self),
                };
                let Some(RawString::Str(text)) = self.text.take() else {
                    unreachable!()
                };
                Ok(ContentBlock::Text(TextContent {
                    text,
                    meta,
                    annotations,
                }))
            }
            "image" => {
                if !matches!(self.data, Some(RawString::Str(_)))
                    || !matches!(self.mime_type, Some(RawString::Str(_)))
                {
                    return Err(self);
                }
                let annotations = match self.annotations.take() {
                    None | Some(Value::Null) => None,
                    Some(v) => match from_owned_value::<Annotations>(v) {
                        Ok(a) => Some(a),
                        Err(_) => return Err(self),
                    },
                };
                let meta = match self.meta.take() {
                    None | Some(RawMeta::Null) => None,
                    Some(RawMeta::Meta(m)) => Some(m),
                    Some(RawMeta::Other(_)) => return Err(self),
                };
                let (Some(RawString::Str(data)), Some(RawString::Str(mime_type))) =
                    (self.data.take(), self.mime_type.take())
                else {
                    unreachable!()
                };
                Ok(ContentBlock::Image(ImageContent {
                    data,
                    mime_type,
                    meta,
                    annotations,
                }))
            }
            "audio" => {
                if !matches!(self.data, Some(RawString::Str(_)))
                    || !matches!(self.mime_type, Some(RawString::Str(_)))
                {
                    return Err(self);
                }
                let annotations = match self.annotations.take() {
                    None | Some(Value::Null) => None,
                    Some(v) => match from_owned_value::<Annotations>(v) {
                        Ok(a) => Some(a),
                        Err(_) => return Err(self),
                    },
                };
                let meta = match self.meta.take() {
                    None | Some(RawMeta::Null) => None,
                    Some(RawMeta::Meta(m)) => Some(m),
                    Some(RawMeta::Other(_)) => return Err(self),
                };
                let (Some(RawString::Str(data)), Some(RawString::Str(mime_type))) =
                    (self.data.take(), self.mime_type.take())
                else {
                    unreachable!()
                };
                Ok(ContentBlock::Audio(AudioContent {
                    data,
                    mime_type,
                    meta,
                    annotations,
                }))
            }
            "resource" => {
                if self.resource.is_none() {
                    return Err(self);
                }
                let annotations = match self.annotations.take() {
                    None | Some(Value::Null) => None,
                    Some(v) => match from_owned_value::<Annotations>(v) {
                        Ok(a) => Some(a),
                        Err(_) => return Err(self),
                    },
                };
                let meta = match self.meta.take() {
                    None | Some(RawMeta::Null) => None,
                    Some(RawMeta::Meta(m)) => Some(m),
                    Some(RawMeta::Other(_)) => return Err(self),
                };
                let Ok(rc) = self.resource.take().unwrap().into_typed() else {
                    return Err(self);
                };
                Ok(ContentBlock::Resource(EmbeddedResource {
                    resource: rc,
                    meta,
                    annotations,
                }))
            }
            "resource_link" => {
                if !matches!(self.uri, Some(RawString::Str(_)))
                    || !matches!(self.name, Some(RawString::Str(_)))
                {
                    return Err(self);
                }
                let Some(RawString::Str(uri)) = self.uri.take() else {
                    unreachable!()
                };
                let Some(RawString::Str(name)) = self.name.take() else {
                    unreachable!()
                };
                let title = match self.title.take() {
                    None => None,
                    Some(t) => match t.into_option_string() {
                        Ok(v) => v,
                        Err(_) => return Err(self),
                    },
                };
                let description = match self.description.take() {
                    None => None,
                    Some(d) => match d.into_option_string() {
                        Ok(v) => v,
                        Err(_) => return Err(self),
                    },
                };
                let mime_type = match self.mime_type.take() {
                    None => None,
                    Some(m) => match m.into_option_string() {
                        Ok(v) => v,
                        Err(_) => return Err(self),
                    },
                };
                let size = match self.size.take() {
                    None | Some(Value::Null) => None,
                    Some(v) => match from_owned_value::<u64>(v) {
                        Ok(s) => Some(s),
                        Err(_) => return Err(self),
                    },
                };
                let icons = match self.icons.take() {
                    None | Some(Value::Null) => None,
                    Some(v) => match from_owned_value::<Vec<Icon>>(v) {
                        Ok(i) => Some(i),
                        Err(_) => return Err(self),
                    },
                };
                let annotations = match self.annotations.take() {
                    None | Some(Value::Null) => None,
                    Some(v) => match from_owned_value::<Annotations>(v) {
                        Ok(a) => Some(a),
                        Err(_) => return Err(self),
                    },
                };
                let meta = match self.meta.take() {
                    None | Some(RawMeta::Null) => None,
                    Some(RawMeta::Meta(m)) => Some(m),
                    Some(RawMeta::Other(_)) => return Err(self),
                };
                Ok(ContentBlock::ResourceLink(Resource {
                    uri,
                    name,
                    title,
                    description,
                    mime_type,
                    size,
                    icons,
                    meta,
                    annotations,
                }))
            }
            _ => Err(self),
        }
    }

    #[inline(never)]
    fn into_value(self) -> Value {
        let mut obj = JsonObject::new();
        for (k, v) in self.extra {
            obj.insert(k, v);
        }
        if let Some(v) = self.block_type {
            obj.insert("type".to_owned(), v.into_value());
        }
        if let Some(v) = self.text {
            obj.insert("text".to_owned(), v.into_value());
        }
        if let Some(v) = self.data {
            obj.insert("data".to_owned(), v.into_value());
        }
        if let Some(v) = self.mime_type {
            obj.insert("mimeType".to_owned(), v.into_value());
        }
        if let Some(v) = self.resource {
            obj.insert("resource".to_owned(), v.into_value());
        }
        if let Some(v) = self.uri {
            obj.insert("uri".to_owned(), v.into_value());
        }
        if let Some(v) = self.name {
            obj.insert("name".to_owned(), v.into_value());
        }
        if let Some(v) = self.title {
            obj.insert("title".to_owned(), v.into_value());
        }
        if let Some(v) = self.description {
            obj.insert("description".to_owned(), v.into_value());
        }
        if let Some(v) = self.size {
            obj.insert("size".to_owned(), v);
        }
        if let Some(v) = self.icons {
            obj.insert("icons".to_owned(), v);
        }
        if let Some(v) = self.annotations {
            obj.insert("annotations".to_owned(), v);
        }
        if let Some(v) = self.meta {
            obj.insert("_meta".to_owned(), v.into_value());
        }
        Value::Object(obj)
    }
}

enum ContentField {
    Typed(Vec<ContentBlock>),
    Null,
    Raw(Value),
}

impl ContentField {
    fn into_value(self) -> Value {
        match self {
            Self::Null => Value::Null,
            Self::Raw(v) => v,
            Self::Typed(blocks) => Value::Array(
                blocks
                    .into_iter()
                    .filter_map(|b| serde_json::to_value(b).ok())
                    .collect(),
            ),
        }
    }
}

#[inline(never)]
fn fallback_content_to_raw<'de, A: SeqAccess<'de>>(
    typed: Vec<ContentBlock>,
    raw_first: Value,
    mut seq: A,
) -> Result<ContentField, A::Error> {
    let mut raw = Vec::with_capacity(typed.len() + 1);
    for prev in typed {
        raw.push(serde_json::to_value(prev).unwrap_or(Value::Null));
    }
    raw.push(raw_first);
    while let Some(v) = seq.next_element::<Value>()? {
        raw.push(v);
    }
    Ok(ContentField::Raw(Value::Array(raw)))
}

impl<'de> Deserialize<'de> for ContentField {
    #[inline]
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = ContentField;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a content array or value")
            }
            #[inline(never)]
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(ContentField::Null)
            }
            #[inline(never)]
            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(ContentField::Null)
            }
            #[inline(never)]
            fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
                Ok(ContentField::Raw(Value::Bool(v)))
            }
            #[inline(never)]
            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(ContentField::Raw(Value::from(v)))
            }
            #[inline(never)]
            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(ContentField::Raw(Value::from(v)))
            }
            #[inline(never)]
            fn visit_f64<E: DeError>(self, v: f64) -> Result<Self::Value, E> {
                Number::from_f64(v)
                    .map(|n| ContentField::Raw(Value::Number(n)))
                    .ok_or_else(|| E::custom("non-finite float"))
            }
            #[inline(never)]
            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(ContentField::Raw(Value::String(v.to_owned())))
            }
            #[inline(never)]
            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(ContentField::Raw(Value::String(v)))
            }
            #[inline(never)]
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                Value::deserialize(MapAccessDeserializer::new(map)).map(ContentField::Raw)
            }
            #[inline]
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut typed =
                    Vec::with_capacity(cautious_capacity::<ContentBlock>(seq.size_hint()));
                while let Some(item) = seq.next_element::<RawContentBlock>()? {
                    match item.into_typed() {
                        Ok(b) => typed.push(b),
                        Err(raw_first) => {
                            return fallback_content_to_raw(typed, raw_first.into_value(), seq);
                        }
                    }
                }
                Ok(ContentField::Typed(typed))
            }
        }
        deserializer.deserialize_any(V)
    }
}

// -----------------------------------------------------------------------------
// Direct streaming Tool (for ListToolsResult)
// -----------------------------------------------------------------------------

struct PushToolSeed<'a>(&'a mut Vec<Tool>);

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn build_raw_tool_fallback(
    extra: Vec<(String, Value)>,
    name: Option<RawString>,
    title: Option<RawString>,
    description: Option<RawString>,
    input_schema: Option<RawMeta>,
    output_schema: Option<RawMeta>,
    annotations: Option<Value>,
    icons: Option<Value>,
    meta: Option<RawMeta>,
) -> Value {
    let mut obj = JsonObject::new();
    for (k, v) in extra {
        obj.insert(k, v);
    }
    if let Some(v) = name {
        obj.insert("name".to_owned(), v.into_value());
    }
    if let Some(v) = title {
        obj.insert("title".to_owned(), v.into_value());
    }
    if let Some(v) = description {
        obj.insert("description".to_owned(), v.into_value());
    }
    if let Some(v) = input_schema {
        obj.insert("inputSchema".to_owned(), v.into_value());
    }
    if let Some(v) = output_schema {
        obj.insert("outputSchema".to_owned(), v.into_value());
    }
    if let Some(v) = annotations {
        obj.insert("annotations".to_owned(), v);
    }
    if let Some(v) = icons {
        obj.insert("icons".to_owned(), v);
    }
    if let Some(v) = meta {
        obj.insert("_meta".to_owned(), v.into_value());
    }
    Value::Object(obj)
}

impl<'de> serde::de::DeserializeSeed<'de> for PushToolSeed<'_> {
    type Value = Result<(), Value>;

    #[inline]
    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        struct V<'a>(&'a mut Vec<Tool>);
        impl<'de> Visitor<'de> for V<'_> {
            type Value = Result<(), Value>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a Tool object")
            }
            #[inline]
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut name: Option<RawString> = None;
                let mut title: Option<RawString> = None;
                let mut description: Option<RawString> = None;
                let mut input_schema: Option<RawMeta> = None;
                let mut output_schema: Option<RawMeta> = None;
                let mut annotations: Option<Value> = None;
                let mut icons: Option<Value> = None;
                let mut meta: Option<RawMeta> = None;
                let mut extra: Vec<(String, Value)> = Vec::new();
                let mut invalid = false;

                while let Some(BorrowedCowStr(key)) = map.next_key::<BorrowedCowStr<'de>>()? {
                    match key.as_ref() {
                        "name" => {
                            if name.is_some() {
                                invalid = true;
                            }
                            name = Some(map.next_value::<RawString>()?);
                        }
                        "description" => {
                            if description.is_some() {
                                invalid = true;
                            }
                            description = Some(map.next_value::<RawString>()?);
                        }
                        "inputSchema" => {
                            if input_schema.is_some() {
                                invalid = true;
                            }
                            input_schema = Some(map.next_value::<RawMeta>()?);
                        }
                        "title" => {
                            if title.is_some() {
                                invalid = true;
                            }
                            title = Some(map.next_value::<RawString>()?);
                        }
                        "outputSchema" => {
                            if output_schema.is_some() {
                                invalid = true;
                            }
                            output_schema = Some(map.next_value::<RawMeta>()?);
                        }
                        "annotations" => {
                            if annotations.is_some() {
                                invalid = true;
                            }
                            annotations = Some(map.next_value::<Value>()?);
                        }
                        "icons" => {
                            if icons.is_some() {
                                invalid = true;
                            }
                            icons = Some(map.next_value::<Value>()?);
                        }
                        "_meta" => {
                            if meta.is_some() {
                                invalid = true;
                            }
                            meta = Some(map.next_value::<RawMeta>()?);
                        }
                        _ => {
                            extra.push((key.into_owned(), map.next_value::<Value>()?));
                        }
                    }
                }

                if !invalid
                    && matches!(name, Some(RawString::Str(_)))
                    && matches!(input_schema, Some(RawMeta::Meta(_)))
                    && !matches!(output_schema, Some(RawMeta::Other(_)))
                    && !matches!(meta, Some(RawMeta::Other(_)))
                {
                    let valid_title = matches!(
                        title,
                        None | Some(RawString::Str(_)) | Some(RawString::Other(Value::Null))
                    );
                    let valid_desc = matches!(
                        description,
                        None | Some(RawString::Str(_)) | Some(RawString::Other(Value::Null))
                    );
                    let valid_ann = match annotations.as_ref() {
                        None | Some(Value::Null) => true,
                        Some(v) => from_owned_value::<ToolAnnotations>(v.clone()).is_ok(),
                    };
                    let valid_icons = match icons.as_ref() {
                        None | Some(Value::Null) => true,
                        Some(v) => from_owned_value::<Vec<Icon>>(v.clone()).is_ok(),
                    };
                    if valid_title && valid_desc && valid_ann && valid_icons {
                        let Some(RawString::Str(name_str)) = name.take() else {
                            unreachable!()
                        };
                        let title_val = match title.take() {
                            Some(RawString::Str(s)) => Some(s),
                            _ => None,
                        };
                        let desc_val = match description.take() {
                            Some(RawString::Str(s)) => Some(Cow::Owned(s)),
                            _ => None,
                        };
                        let ann_val = match annotations.take() {
                            None | Some(Value::Null) => None,
                            Some(v) => from_owned_value::<ToolAnnotations>(v).ok(),
                        };
                        let icons_val = match icons.take() {
                            None | Some(Value::Null) => None,
                            Some(v) => from_owned_value::<Vec<Icon>>(v).ok(),
                        };
                        let Some(RawMeta::Meta(in_schema)) = input_schema.take() else {
                            unreachable!()
                        };
                        let out_schema = match output_schema.take() {
                            Some(RawMeta::Meta(m)) => Some(Arc::new(m.0)),
                            _ => None,
                        };
                        let meta_val = match meta.take() {
                            Some(RawMeta::Meta(m)) => Some(m),
                            _ => None,
                        };
                        self.0.push(Tool {
                            name: Cow::Owned(name_str),
                            title: title_val,
                            description: desc_val,
                            input_schema: Arc::new(in_schema.0),
                            output_schema: out_schema,
                            annotations: ann_val,
                            icons: icons_val,
                            meta: meta_val,
                        });
                        return Ok(Ok(()));
                    }
                }

                Ok(Err(build_raw_tool_fallback(
                    extra,
                    name,
                    title,
                    description,
                    input_schema,
                    output_schema,
                    annotations,
                    icons,
                    meta,
                )))
            }
            #[inline(never)]
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(Err(Value::Null))
            }
            #[inline(never)]
            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(Err(Value::Null))
            }
            #[inline(never)]
            fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
                Ok(Err(Value::Bool(v)))
            }
            #[inline(never)]
            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(Err(Value::from(v)))
            }
            #[inline(never)]
            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(Err(Value::from(v)))
            }
            #[inline(never)]
            fn visit_f64<E: DeError>(self, v: f64) -> Result<Self::Value, E> {
                Number::from_f64(v)
                    .map(|n| Err(Value::Number(n)))
                    .ok_or_else(|| E::custom("non-finite float"))
            }
            #[inline(never)]
            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(Err(Value::String(v.to_owned())))
            }
            #[inline(never)]
            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(Err(Value::String(v)))
            }
            #[inline(never)]
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                Value::deserialize(SeqAccessDeserializer::new(seq)).map(Err)
            }
        }
        deserializer.deserialize_any(V(self.0))
    }
}

enum ToolsField {
    Typed(Vec<Tool>),
    Raw(Value),
}

impl ToolsField {
    #[inline(never)]
    fn into_value(self) -> Value {
        match self {
            Self::Raw(v) => v,
            Self::Typed(tools) => Value::Array(
                tools
                    .into_iter()
                    .filter_map(|t| serde_json::to_value(t).ok())
                    .collect(),
            ),
        }
    }
}

#[inline(never)]
fn fallback_tools_to_raw<'de, A: SeqAccess<'de>>(
    typed: Vec<Tool>,
    raw_first: Value,
    mut seq: A,
) -> Result<ToolsField, A::Error> {
    let mut raw = Vec::with_capacity(typed.len() + 1);
    for prev in typed {
        raw.push(serde_json::to_value(prev).unwrap_or(Value::Null));
    }
    raw.push(raw_first);
    while let Some(v) = seq.next_element::<Value>()? {
        raw.push(v);
    }
    Ok(ToolsField::Raw(Value::Array(raw)))
}

impl<'de> Deserialize<'de> for ToolsField {
    #[inline]
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = ToolsField;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a tools array")
            }
            #[inline]
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut typed = Vec::with_capacity(cautious_capacity::<Tool>(seq.size_hint()));
                while let Some(res) = seq.next_element_seed(PushToolSeed(&mut typed))? {
                    if let Err(raw_first) = res {
                        return fallback_tools_to_raw(typed, raw_first, seq);
                    }
                }
                Ok(ToolsField::Typed(typed))
            }
            #[inline(never)]
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(ToolsField::Raw(Value::Null))
            }
            #[inline(never)]
            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(ToolsField::Raw(Value::Null))
            }
            #[inline(never)]
            fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
                Ok(ToolsField::Raw(Value::Bool(v)))
            }
            #[inline(never)]
            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(ToolsField::Raw(Value::from(v)))
            }
            #[inline(never)]
            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(ToolsField::Raw(Value::from(v)))
            }
            #[inline(never)]
            fn visit_f64<E: DeError>(self, v: f64) -> Result<Self::Value, E> {
                Number::from_f64(v)
                    .map(|n| ToolsField::Raw(Value::Number(n)))
                    .ok_or_else(|| E::custom("non-finite float"))
            }
            #[inline(never)]
            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(ToolsField::Raw(Value::String(v.to_owned())))
            }
            #[inline(never)]
            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(ToolsField::Raw(Value::String(v)))
            }
            #[inline(never)]
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                Value::deserialize(MapAccessDeserializer::new(map)).map(ToolsField::Raw)
            }
        }
        deserializer.deserialize_any(V)
    }
}

// -----------------------------------------------------------------------------
// Scalar helpers for ServerResult & ClientResult (borrows only -> zero loss!)
// -----------------------------------------------------------------------------

fn borrow_opt_ttl_ms(value: Option<&Value>) -> Result<Option<u64>, ()> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => Ok(Some(cache_ttl_ms(n.clone()))),
        Some(_) => Err(()),
    }
}

fn borrow_req_ttl_ms(value: Option<&Value>) -> Result<u64, ()> {
    match value {
        Some(Value::Number(n)) => Ok(cache_ttl_ms(n.clone())),
        _ => Err(()),
    }
}

fn borrow_opt_cache_scope(value: Option<&Value>) -> Result<Option<CacheScope>, ()> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.is_empty() => Ok(None),
        Some(v) => CacheScope::deserialize(v).map(Some).map_err(|_| ()),
    }
}

fn borrow_req_cache_scope(value: Option<&Value>) -> Result<CacheScope, ()> {
    match value {
        Some(v) => CacheScope::deserialize(v).map_err(|_| ()),
        None => Err(()),
    }
}

fn borrow_opt_string(slot: &Option<RawString>) -> Result<Option<String>, ()> {
    match slot {
        None => Ok(None),
        Some(RawString::Str(s)) => Ok(Some(s.clone())),
        Some(RawString::Other(Value::Null)) => Ok(None),
        Some(_) => Err(()),
    }
}

fn borrow_opt_meta(slot: &Option<RawMeta>) -> Result<Option<MetaObject>, ()> {
    match slot {
        None | Some(RawMeta::Null) => Ok(None),
        Some(RawMeta::Meta(m)) => Ok(Some(m.clone())),
        Some(_) => Err(()),
    }
}

fn borrow_complete_result_type(slot: &Option<RawString>) -> Result<Option<ResultType>, ()> {
    match slot {
        None | Some(RawString::Other(Value::Null)) => Ok(None),
        Some(RawString::Str(s)) if s == "complete" => Ok(Some(ResultType::COMPLETE)),
        Some(_) => Err(()),
    }
}

fn borrow_any_result_type(slot: &Option<RawString>) -> Result<Option<ResultType>, ()> {
    match slot {
        None | Some(RawString::Other(Value::Null)) => Ok(None),
        Some(RawString::Str(s)) => Ok(Some(ResultType(Cow::Owned(s.clone())))),
        Some(_) => Err(()),
    }
}

fn has_valid_subscription_id(meta: &RawMeta) -> Option<RequestId> {
    let RawMeta::Meta(m) = meta else {
        return None;
    };
    let val = m.0.get("io.modelcontextprotocol/subscriptionId")?;
    RequestId::deserialize(val).ok()
}

fn decode_subscription_listen_result(
    result_type: &Option<RawString>,
    meta: &Option<RawMeta>,
) -> Option<SubscriptionsListenResult> {
    let rt = borrow_any_result_type(result_type).ok().flatten()?;
    has_valid_subscription_id(meta.as_ref()?)?;
    let mut obj = JsonObject::new();
    obj.insert(
        "resultType".to_owned(),
        Value::String(rt.as_str().to_owned()),
    );
    if let Some(RawMeta::Meta(m)) = meta {
        obj.insert("_meta".to_owned(), Value::Object(m.0.clone()));
    }
    SubscriptionsListenResult::deserialize(RefValueDe(&Value::Object(obj))).ok()
}

// -----------------------------------------------------------------------------
// ClientResult (5 variants: CreateMessageResult | ListRootsResult | ElicitResult
//              | EmptyResult | CustomResult)
// -----------------------------------------------------------------------------

impl<'de> Deserialize<'de> for ClientResult {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ClientResultVisitor;

        impl<'de> Visitor<'de> for ClientResultVisitor {
            type Value = ClientResult;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a client MCP result")
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(ClientResult::CustomResult(CustomResult(Value::Null)))
            }

            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(ClientResult::CustomResult(CustomResult(Value::Null)))
            }

            fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
                Ok(ClientResult::CustomResult(CustomResult(Value::Bool(v))))
            }

            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(ClientResult::CustomResult(CustomResult(Value::from(v))))
            }

            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(ClientResult::CustomResult(CustomResult(Value::from(v))))
            }

            fn visit_f64<E: DeError>(self, v: f64) -> Result<Self::Value, E> {
                Number::from_f64(v)
                    .map(|n| ClientResult::CustomResult(CustomResult(Value::Number(n))))
                    .ok_or_else(|| E::custom("non-finite float"))
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(ClientResult::CustomResult(CustomResult(Value::String(
                    v.to_owned(),
                ))))
            }

            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(ClientResult::CustomResult(CustomResult(Value::String(v))))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                Value::deserialize(SeqAccessDeserializer::new(seq))
                    .map(|v| ClientResult::CustomResult(CustomResult(v)))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut seen_any = false;
                let mut has_dup = false;
                let mut model: Option<RawString> = None;
                let mut stop_reason: Option<RawString> = None;
                let mut role: Option<RawString> = None;
                let mut content: Option<ContentField> = None;
                let mut roots: Option<Value> = None;
                let mut action: Option<RawString> = None;
                let mut meta: Option<RawMeta> = None;
                let mut unknown: Vec<(String, Value)> = Vec::new();

                while let Some(BorrowedCowStr(key)) = map.next_key::<BorrowedCowStr<'de>>()? {
                    seen_any = true;
                    match key.as_ref() {
                        "model" => {
                            if model.is_some() {
                                has_dup = true;
                            }
                            model = Some(map.next_value::<RawString>()?);
                        }
                        "stopReason" => {
                            if stop_reason.is_some() {
                                has_dup = true;
                            }
                            stop_reason = Some(map.next_value::<RawString>()?);
                        }
                        "role" => {
                            if role.is_some() {
                                has_dup = true;
                            }
                            role = Some(map.next_value::<RawString>()?);
                        }
                        "content" => {
                            if content.is_some() {
                                has_dup = true;
                            }
                            content = Some(map.next_value::<ContentField>()?);
                        }
                        "roots" => {
                            if roots.is_some() {
                                has_dup = true;
                            }
                            roots = Some(map.next_value::<Value>()?);
                        }
                        "action" => {
                            if action.is_some() {
                                has_dup = true;
                            }
                            action = Some(map.next_value::<RawString>()?);
                        }
                        "_meta" => {
                            if meta.is_some() {
                                has_dup = true;
                            }
                            meta = Some(map.next_value::<RawMeta>()?);
                        }
                        _ => {
                            unknown.push((key.into_owned(), map.next_value::<Value>()?));
                        }
                    }
                }

                // Handle bare numbers under serde_json's `arbitrary_precision`.
                if let [(k, v)] = unknown.as_slice()
                    && k == "$serde_json::private::Number"
                    && let Some(num_str) = v.as_str()
                    && let Ok(num) = serde_json::from_str::<Number>(num_str)
                {
                    return Ok(ClientResult::CustomResult(CustomResult(Value::Number(num))));
                }

                if !has_dup {
                    // 1. CreateMessageResult
                    if let (Some(m), Some(r), Some(content_field)) =
                        (model.as_ref(), role.as_ref(), content.as_ref())
                        && let (Some(model_str), Some(role_str)) = (m.as_str(), r.as_str())
                        && (role_str == "user" || role_str == "assistant")
                        && borrow_opt_string(&stop_reason).is_ok()
                        && matches!(meta, None | Some(RawMeta::Null))
                        && let Ok(role_val) =
                            Role::deserialize(StrDeserializer::<ValueError>::new(role_str))
                    {
                        let sampling_blocks: Option<Vec<SamplingMessageContentBlock>> =
                            match content_field {
                                ContentField::Typed(blocks) => blocks
                                    .iter()
                                    .map(|b| {
                                        SamplingMessageContentBlock::deserialize(
                                            &serde_json::to_value(b).ok()?,
                                        )
                                        .ok()
                                    })
                                    .collect(),
                                ContentField::Raw(v) => SamplingMessageContentBlock::deserialize(v)
                                    .ok()
                                    .map(|b| vec![b]),
                                ContentField::Null => None,
                            };
                        if let Some(sblocks) = sampling_blocks {
                            let stop = borrow_opt_string(&stop_reason).ok().flatten();
                            let msg_content = if sblocks.len() == 1 {
                                SamplingContent::Single(sblocks.into_iter().next().unwrap())
                            } else {
                                SamplingContent::Multiple(sblocks)
                            };
                            return Ok(ClientResult::CreateMessageResult(Box::new(
                                CreateMessageResult {
                                    model: model_str.to_owned(),
                                    stop_reason: stop,
                                    message: SamplingMessage {
                                        role: role_val,
                                        content: msg_content,
                                        meta: None,
                                    },
                                },
                            )));
                        }
                    }

                    // 2. ListRootsResult
                    if let Some(roots_val) = roots.as_ref()
                        && let Ok(roots_vec) = Vec::<Root>::deserialize(roots_val)
                        && let Ok(meta_opt) = borrow_opt_meta(&meta)
                    {
                        return Ok(ClientResult::ListRootsResult(ListRootsResult {
                            roots: roots_vec,
                            meta: meta_opt,
                        }));
                    }

                    // 3. ElicitResult
                    if let Some(act_str) = action.as_ref().and_then(RawString::as_str)
                        && let Ok(act) = ElicitationAction::deserialize(
                            StrDeserializer::<ValueError>::new(act_str),
                        )
                        && let Ok(meta_opt) = borrow_opt_meta(&meta)
                    {
                        let content_val = content.as_ref().and_then(|c| match c {
                            ContentField::Null => None,
                            ContentField::Raw(v) => Some(v.clone()),
                            ContentField::Typed(blocks) => Some(Value::Array(
                                blocks
                                    .iter()
                                    .filter_map(|b| serde_json::to_value(b).ok())
                                    .collect(),
                            )),
                        });
                        return Ok(ClientResult::ElicitResult(ElicitResult {
                            action: act,
                            content: content_val,
                            meta: meta_opt,
                        }));
                    }

                    // 4. EmptyResult
                    if !seen_any {
                        return Ok(ClientResult::EmptyResult(EmptyResult {}));
                    }
                }

                // 5. CustomResult (lossless)
                let mut obj = JsonObject::new();
                for (k, v) in unknown {
                    obj.insert(k, v);
                }
                if let Some(v) = model {
                    obj.insert("model".to_owned(), v.into_value());
                }
                if let Some(v) = stop_reason {
                    obj.insert("stopReason".to_owned(), v.into_value());
                }
                if let Some(v) = role {
                    obj.insert("role".to_owned(), v.into_value());
                }
                if let Some(v) = content {
                    obj.insert("content".to_owned(), v.into_value());
                }
                if let Some(v) = roots {
                    obj.insert("roots".to_owned(), v);
                }
                if let Some(v) = action {
                    obj.insert("action".to_owned(), v.into_value());
                }
                if let Some(v) = meta {
                    obj.insert("_meta".to_owned(), v.into_value());
                }
                Ok(ClientResult::CustomResult(CustomResult(Value::Object(obj))))
            }
        }

        deserializer.deserialize_any(ClientResultVisitor)
    }
}

// -----------------------------------------------------------------------------
// ServerResult (20 variants in exact declaration order)
// -----------------------------------------------------------------------------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DetailedTaskWireOwned {
    #[serde(flatten)]
    task: Task,
    #[serde(skip_serializing_if = "Option::is_none")]
    input_requests: Option<InputRequests>,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<JsonObject>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<JsonObject>,
}

#[derive(Default)]
struct ColdServerResultSlots {
    capabilities: Option<Value>,
    instructions: Option<RawString>,
    description: Option<RawString>,
    supported_versions: Option<Value>,
    protocol_version: Option<RawString>,
    server_info: Option<Value>,
    completion: Option<Value>,
    messages: Option<Value>,
    prompts: Option<Value>,
    resources: Option<Value>,
    resource_templates: Option<Value>,
    skills: Option<Value>,
    skill: Option<Value>,
    action: Option<RawString>,
    input_requests: Option<Value>,
    request_state: Option<RawString>,
    task_id: Option<RawString>,
    task_status: Option<RawString>,
    task_status_message: Option<RawString>,
    task_created_at: Option<RawString>,
    task_last_updated_at: Option<RawString>,
    task_poll_interval: Option<Value>,
    task_result: Option<Value>,
    task_error: Option<Value>,
}

struct ServerResultSlots {
    seen_any: bool,
    has_dup: bool,
    has_non_ack_keys: bool,
    result_type: Option<RawString>,
    meta: Option<RawMeta>,
    ttl_ms: Option<Value>,
    cache_scope: Option<Value>,
    next_cursor: Option<RawString>,
    content: Option<ContentField>,
    structured_content: Option<Value>,
    is_error: Option<RawBool>,
    contents: Option<ContentsField>,
    tools: Option<ToolsField>,
    unknown: Vec<(String, Value)>,
    cold: Option<Box<ColdServerResultSlots>>,
}

impl ServerResultSlots {
    #[inline(never)]
    fn visit_cold_key<'de, A: MapAccess<'de>>(
        &mut self,
        key: &str,
        map: &mut A,
    ) -> Result<(), A::Error> {
        let c = self.cold.get_or_insert_with(Box::default);
        match key {
            "capabilities" => {
                if c.capabilities.is_some() {
                    self.has_dup = true;
                }
                c.capabilities = Some(map.next_value::<Value>()?);
            }
            "instructions" => {
                if c.instructions.is_some() {
                    self.has_dup = true;
                }
                c.instructions = Some(map.next_value::<RawString>()?);
            }
            "description" => {
                if c.description.is_some() {
                    self.has_dup = true;
                }
                c.description = Some(map.next_value::<RawString>()?);
            }
            "supportedVersions" => {
                if c.supported_versions.is_some() {
                    self.has_dup = true;
                }
                c.supported_versions = Some(map.next_value::<Value>()?);
            }
            "protocolVersion" => {
                if c.protocol_version.is_some() {
                    self.has_dup = true;
                }
                c.protocol_version = Some(map.next_value::<RawString>()?);
            }
            "serverInfo" => {
                if c.server_info.is_some() {
                    self.has_dup = true;
                }
                c.server_info = Some(map.next_value::<Value>()?);
            }
            "completion" => {
                if c.completion.is_some() {
                    self.has_dup = true;
                }
                c.completion = Some(map.next_value::<Value>()?);
            }
            "messages" => {
                if c.messages.is_some() {
                    self.has_dup = true;
                }
                c.messages = Some(map.next_value::<Value>()?);
            }
            "prompts" => {
                if c.prompts.is_some() {
                    self.has_dup = true;
                }
                c.prompts = Some(map.next_value::<Value>()?);
            }
            "resources" => {
                if c.resources.is_some() {
                    self.has_dup = true;
                }
                c.resources = Some(map.next_value::<Value>()?);
            }
            "resourceTemplates" => {
                if c.resource_templates.is_some() {
                    self.has_dup = true;
                }
                c.resource_templates = Some(map.next_value::<Value>()?);
            }
            "skills" => {
                if c.skills.is_some() {
                    self.has_dup = true;
                }
                c.skills = Some(map.next_value::<Value>()?);
            }
            "skill" => {
                if c.skill.is_some() {
                    self.has_dup = true;
                }
                c.skill = Some(map.next_value::<Value>()?);
            }
            "action" => {
                if c.action.is_some() {
                    self.has_dup = true;
                }
                c.action = Some(map.next_value::<RawString>()?);
            }
            "inputRequests" => {
                if c.input_requests.is_some() {
                    self.has_dup = true;
                }
                c.input_requests = Some(map.next_value::<Value>()?);
            }
            "requestState" => {
                if c.request_state.is_some() {
                    self.has_dup = true;
                }
                c.request_state = Some(map.next_value::<RawString>()?);
            }
            "taskId" => {
                if c.task_id.is_some() {
                    self.has_dup = true;
                }
                c.task_id = Some(map.next_value::<RawString>()?);
            }
            "status" => {
                if c.task_status.is_some() {
                    self.has_dup = true;
                }
                c.task_status = Some(map.next_value::<RawString>()?);
            }
            "statusMessage" => {
                if c.task_status_message.is_some() {
                    self.has_dup = true;
                }
                c.task_status_message = Some(map.next_value::<RawString>()?);
            }
            "createdAt" => {
                if c.task_created_at.is_some() {
                    self.has_dup = true;
                }
                c.task_created_at = Some(map.next_value::<RawString>()?);
            }
            "lastUpdatedAt" => {
                if c.task_last_updated_at.is_some() {
                    self.has_dup = true;
                }
                c.task_last_updated_at = Some(map.next_value::<RawString>()?);
            }
            "pollIntervalMs" => {
                if c.task_poll_interval.is_some() {
                    self.has_dup = true;
                }
                c.task_poll_interval = Some(map.next_value::<Value>()?);
            }
            "result" => {
                if c.task_result.is_some() {
                    self.has_dup = true;
                }
                c.task_result = Some(map.next_value::<Value>()?);
            }
            "error" => {
                if c.task_error.is_some() {
                    self.has_dup = true;
                }
                c.task_error = Some(map.next_value::<Value>()?);
            }
            _ => {
                let owned = map.next_value::<Value>()?;
                // Caller handles unknown keys without cloning `key` via `try_visit_cold_key`.
                let _ = owned;
                unreachable!();
            }
        }
        Ok(())
    }

    #[inline]
    fn try_decode(&mut self) -> Option<ServerResult> {
        if self.has_dup {
            return None;
        }
        if self.cold.is_some() {
            return self.try_decode_cold();
        }

        // Hot path (`self.cold.is_none()`): exact declaration-order precedence
        // among variants 8, 9, 10, 16, 18, 19, 20.
        // 8. ReadResourceResult
        if matches!(self.contents, Some(ContentsField::Typed(_)))
            && let Ok(rt) = borrow_complete_result_type(&self.result_type)
            && let Ok(ttl) = borrow_opt_ttl_ms(self.ttl_ms.as_ref())
            && let Ok(scope) = borrow_opt_cache_scope(self.cache_scope.as_ref())
            && let Ok(meta_opt) = borrow_opt_meta(&self.meta)
            && let Some(ContentsField::Typed(items)) = self.contents.take()
        {
            return Some(ServerResult::ReadResourceResult(ReadResourceResult {
                result_type: rt,
                ttl_ms: ttl,
                cache_scope: scope,
                contents: items,
                meta: meta_opt,
            }));
        }

        // 9. SubscriptionsListenResult
        if let Some(res) = decode_subscription_listen_result(&self.result_type, &self.meta) {
            return Some(ServerResult::SubscriptionsListenResult(res));
        }

        // 10. ListToolsResult
        if matches!(self.tools, Some(ToolsField::Typed(_)))
            && let Ok(rt) = borrow_complete_result_type(&self.result_type)
            && let Ok(nc) = borrow_opt_string(&self.next_cursor)
            && let Ok(ttl) = borrow_opt_ttl_ms(self.ttl_ms.as_ref())
            && let Ok(scope) = borrow_opt_cache_scope(self.cache_scope.as_ref())
            && let Ok(meta_opt) = borrow_opt_meta(&self.meta)
            && let Some(ToolsField::Typed(items)) = self.tools.take()
        {
            return Some(ServerResult::ListToolsResult(ListToolsResult {
                result_type: rt,
                meta: meta_opt,
                next_cursor: nc,
                ttl_ms: ttl,
                cache_scope: scope,
                tools: items,
            }));
        }

        // 16. CallToolResult
        if (self.content.is_some() || self.structured_content.is_some() || self.is_error.is_some())
            && !matches!(self.content, Some(ContentField::Raw(_)))
            && let Ok(rt) = borrow_complete_result_type(&self.result_type)
            && let Ok(meta_opt) = borrow_opt_meta(&self.meta)
        {
            let err_opt = match self.is_error.as_ref() {
                None | Some(RawBool::Null) => Some(None),
                Some(RawBool::Bool(b)) => Some(Some(*b)),
                Some(RawBool::Other(_)) => None,
            };
            if let Some(err_opt) = err_opt {
                let content_vec = match self.content.take() {
                    None | Some(ContentField::Null) => Vec::new(),
                    Some(ContentField::Typed(v)) => v,
                    Some(ContentField::Raw(_)) => unreachable!(),
                };
                return Some(ServerResult::CallToolResult(CallToolResult {
                    result_type: rt,
                    content: content_vec,
                    structured_content: self.structured_content.take(),
                    is_error: err_opt,
                    meta: meta_opt,
                }));
            }
        }

        // 18. TaskAckResult
        if !self.has_non_ack_keys
            && self.result_type.as_ref().and_then(RawString::as_str) == Some("complete")
            && let Ok(meta_opt) = borrow_opt_meta(&self.meta)
        {
            return Some(ServerResult::TaskAckResult(TaskAckResult {
                result_type: ResultType::COMPLETE,
                meta: meta_opt,
            }));
        }

        // 19. EmptyResult
        if !self.seen_any {
            return Some(ServerResult::EmptyResult(EmptyResult {}));
        }

        None
    }

    #[inline(never)]
    fn try_decode_cold(&mut self) -> Option<ServerResult> {
        let c = self.cold.as_deref()?;

        // 1. DiscoverResult
        if c.supported_versions.is_some()
            && let Some(res) = (|| -> Option<ServerResult> {
                let rt = borrow_any_result_type(&self.result_type).ok()??;
                let inst = borrow_opt_string(&c.instructions).ok()?;
                let ttl = borrow_req_ttl_ms(self.ttl_ms.as_ref()).ok()?;
                let scope = borrow_req_cache_scope(self.cache_scope.as_ref()).ok()?;
                let meta_opt = borrow_opt_meta(&self.meta).ok()?;
                let sv_vec = from_owned_value::<Vec<ProtocolVersion>>(
                    c.supported_versions.as_ref()?.clone(),
                )
                .ok()?;
                let caps = from_owned_value::<ServerCapabilities>(c.capabilities.as_ref()?.clone())
                    .ok()?;
                Some(ServerResult::DiscoverResult(DiscoverResult {
                    result_type: rt,
                    supported_versions: sv_vec,
                    capabilities: caps,
                    instructions: inst,
                    ttl_ms: ttl,
                    cache_scope: scope,
                    meta: meta_opt,
                }))
            })()
        {
            return Some(res);
        }

        // 2. InitializeResult
        if (c.protocol_version.is_some() || c.server_info.is_some())
            && let Some(res) = (|| -> Option<ServerResult> {
                let pv_str = c.protocol_version.as_ref()?.as_str()?;
                let pv_val =
                    ProtocolVersion::deserialize(StrDeserializer::<ValueError>::new(pv_str))
                        .ok()?;
                let inst = borrow_opt_string(&c.instructions).ok()?;
                let meta_opt = borrow_opt_meta(&self.meta).ok()?;
                let caps = from_owned_value::<ServerCapabilities>(c.capabilities.as_ref()?.clone())
                    .ok()?;
                let info =
                    from_owned_value::<Implementation>(c.server_info.as_ref()?.clone()).ok()?;
                Some(ServerResult::InitializeResult(InitializeResult {
                    protocol_version: pv_val,
                    capabilities: caps,
                    server_info: info,
                    instructions: inst,
                    meta: meta_opt,
                }))
            })()
        {
            return Some(res);
        }

        // 3. CompleteResult
        if c.completion.is_some()
            && let Some(res) = (|| -> Option<ServerResult> {
                let rt = borrow_complete_result_type(&self.result_type).ok()?;
                let meta_opt = borrow_opt_meta(&self.meta).ok()?;
                let comp_val =
                    from_owned_value::<CompletionInfo>(c.completion.as_ref()?.clone()).ok()?;
                Some(ServerResult::CompleteResult(CompleteResult {
                    result_type: rt,
                    completion: comp_val,
                    meta: meta_opt,
                }))
            })()
        {
            return Some(res);
        }

        // 4. GetPromptResult
        if c.messages.is_some()
            && let Some(res) = (|| -> Option<ServerResult> {
                let rt = borrow_complete_result_type(&self.result_type).ok()?;
                let desc = borrow_opt_string(&c.description).ok()?;
                let meta_opt = borrow_opt_meta(&self.meta).ok()?;
                let msgs_vec =
                    from_owned_value::<Vec<PromptMessage>>(c.messages.as_ref()?.clone()).ok()?;
                Some(ServerResult::GetPromptResult(GetPromptResult {
                    result_type: rt,
                    description: desc,
                    messages: msgs_vec,
                    meta: meta_opt,
                }))
            })()
        {
            return Some(res);
        }

        // 5. ListPromptsResult
        if c.prompts.is_some()
            && let Some(res) = (|| -> Option<ServerResult> {
                let rt = borrow_complete_result_type(&self.result_type).ok()?;
                let nc = borrow_opt_string(&self.next_cursor).ok()?;
                let ttl = borrow_opt_ttl_ms(self.ttl_ms.as_ref()).ok()?;
                let scope = borrow_opt_cache_scope(self.cache_scope.as_ref()).ok()?;
                let meta_opt = borrow_opt_meta(&self.meta).ok()?;
                let items = from_owned_value::<Vec<Prompt>>(c.prompts.as_ref()?.clone()).ok()?;
                Some(ServerResult::ListPromptsResult(ListPromptsResult {
                    result_type: rt,
                    meta: meta_opt,
                    next_cursor: nc,
                    ttl_ms: ttl,
                    cache_scope: scope,
                    prompts: items,
                }))
            })()
        {
            return Some(res);
        }

        // 6. ListResourcesResult
        if c.resources.is_some()
            && let Some(res) = (|| -> Option<ServerResult> {
                let rt = borrow_complete_result_type(&self.result_type).ok()?;
                let nc = borrow_opt_string(&self.next_cursor).ok()?;
                let ttl = borrow_opt_ttl_ms(self.ttl_ms.as_ref()).ok()?;
                let scope = borrow_opt_cache_scope(self.cache_scope.as_ref()).ok()?;
                let meta_opt = borrow_opt_meta(&self.meta).ok()?;
                let items =
                    from_owned_value::<Vec<Resource>>(c.resources.as_ref()?.clone()).ok()?;
                Some(ServerResult::ListResourcesResult(ListResourcesResult {
                    result_type: rt,
                    meta: meta_opt,
                    next_cursor: nc,
                    ttl_ms: ttl,
                    cache_scope: scope,
                    resources: items,
                }))
            })()
        {
            return Some(res);
        }

        // 7. ListResourceTemplatesResult
        if c.resource_templates.is_some()
            && let Some(res) = (|| -> Option<ServerResult> {
                let rt = borrow_complete_result_type(&self.result_type).ok()?;
                let nc = borrow_opt_string(&self.next_cursor).ok()?;
                let ttl = borrow_opt_ttl_ms(self.ttl_ms.as_ref()).ok()?;
                let scope = borrow_opt_cache_scope(self.cache_scope.as_ref()).ok()?;
                let meta_opt = borrow_opt_meta(&self.meta).ok()?;
                let items = from_owned_value::<Vec<ResourceTemplate>>(
                    c.resource_templates.as_ref()?.clone(),
                )
                .ok()?;
                Some(ServerResult::ListResourceTemplatesResult(
                    ListResourceTemplatesResult {
                        result_type: rt,
                        meta: meta_opt,
                        next_cursor: nc,
                        ttl_ms: ttl,
                        cache_scope: scope,
                        resource_templates: items,
                    },
                ))
            })()
        {
            return Some(res);
        }

        // 8. ReadResourceResult
        if matches!(self.contents, Some(ContentsField::Typed(_)))
            && let Ok(rt) = borrow_complete_result_type(&self.result_type)
            && let Ok(ttl) = borrow_opt_ttl_ms(self.ttl_ms.as_ref())
            && let Ok(scope) = borrow_opt_cache_scope(self.cache_scope.as_ref())
            && let Ok(meta_opt) = borrow_opt_meta(&self.meta)
            && let Some(ContentsField::Typed(items)) = self.contents.take()
        {
            return Some(ServerResult::ReadResourceResult(ReadResourceResult {
                result_type: rt,
                ttl_ms: ttl,
                cache_scope: scope,
                contents: items,
                meta: meta_opt,
            }));
        }

        // 9. SubscriptionsListenResult
        if let Some(res) = decode_subscription_listen_result(&self.result_type, &self.meta) {
            return Some(ServerResult::SubscriptionsListenResult(res));
        }

        // 10. ListToolsResult
        if matches!(self.tools, Some(ToolsField::Typed(_)))
            && let Ok(rt) = borrow_complete_result_type(&self.result_type)
            && let Ok(nc) = borrow_opt_string(&self.next_cursor)
            && let Ok(ttl) = borrow_opt_ttl_ms(self.ttl_ms.as_ref())
            && let Ok(scope) = borrow_opt_cache_scope(self.cache_scope.as_ref())
            && let Ok(meta_opt) = borrow_opt_meta(&self.meta)
            && let Some(ToolsField::Typed(items)) = self.tools.take()
        {
            return Some(ServerResult::ListToolsResult(ListToolsResult {
                result_type: rt,
                meta: meta_opt,
                next_cursor: nc,
                ttl_ms: ttl,
                cache_scope: scope,
                tools: items,
            }));
        }

        // 11. ListSkillsResult
        if c.skills.is_some()
            && let Some(res) = (|| -> Option<ServerResult> {
                let rt = borrow_complete_result_type(&self.result_type).ok()?;
                let nc = borrow_opt_string(&self.next_cursor).ok()?;
                let ttl = borrow_opt_ttl_ms(self.ttl_ms.as_ref()).ok()?;
                let scope = borrow_opt_cache_scope(self.cache_scope.as_ref()).ok()?;
                let meta_opt = borrow_opt_meta(&self.meta).ok()?;
                let items = from_owned_value::<Vec<Skill>>(c.skills.as_ref()?.clone()).ok()?;
                Some(ServerResult::ListSkillsResult(ListSkillsResult {
                    result_type: rt,
                    meta: meta_opt,
                    next_cursor: nc,
                    ttl_ms: ttl,
                    cache_scope: scope,
                    skills: items,
                }))
            })()
        {
            return Some(res);
        }

        // 12. GetSkillResult
        if c.skill.is_some()
            && let Some(res) = (|| -> Option<ServerResult> {
                let rt = borrow_complete_result_type(&self.result_type).ok()?;
                let ttl = borrow_opt_ttl_ms(self.ttl_ms.as_ref()).ok()?;
                let scope = borrow_opt_cache_scope(self.cache_scope.as_ref()).ok()?;
                let meta_opt = borrow_opt_meta(&self.meta).ok()?;
                let skill_val = from_owned_value::<Skill>(c.skill.as_ref()?.clone()).ok()?;
                Some(ServerResult::GetSkillResult(GetSkillResult {
                    result_type: rt,
                    ttl_ms: ttl,
                    cache_scope: scope,
                    skill: skill_val,
                    meta: meta_opt,
                }))
            })()
        {
            return Some(res);
        }

        // 13. ElicitResult
        if let Some(act_str) = c.action.as_ref().and_then(RawString::as_str)
            && let Ok(act) =
                ElicitationAction::deserialize(StrDeserializer::<ValueError>::new(act_str))
            && let Ok(meta_opt) = borrow_opt_meta(&self.meta)
        {
            let content_val = self.content.take().and_then(|cf| match cf {
                ContentField::Null => None,
                other => Some(other.into_value()),
            });
            return Some(ServerResult::ElicitResult(ElicitResult {
                action: act,
                content: content_val,
                meta: meta_opt,
            }));
        }

        // 14. CreateTaskResult & 15. GetTaskResult
        if c.task_id.is_some()
            && let Some((task, is_create, rt, meta_opt)) = (|| -> Option<_> {
                let tid = c.task_id.as_ref()?.as_str()?;
                let status_str = c.task_status.as_ref()?.as_str()?;
                let created = c.task_created_at.as_ref()?.as_str()?;
                let updated = c.task_last_updated_at.as_ref()?.as_str()?;
                let status_val =
                    TaskStatus::deserialize(StrDeserializer::<ValueError>::new(status_str)).ok()?;
                let status_msg = borrow_opt_string(&c.task_status_message).ok()?;
                let meta_opt = borrow_opt_meta(&self.meta).ok()?;
                let task_ttl = match self.ttl_ms.as_ref() {
                    None | Some(Value::Null) => None,
                    Some(v) => Some(u64::deserialize(v).ok()?),
                };
                let poll = match c.task_poll_interval.as_ref() {
                    None | Some(Value::Null) => None,
                    Some(v) => Some(u64::deserialize(v).ok()?),
                };
                let task = Task {
                    task_id: tid.to_owned(),
                    status: status_val,
                    status_message: status_msg,
                    created_at: created.to_owned(),
                    last_updated_at: updated.to_owned(),
                    ttl_ms: task_ttl,
                    poll_interval_ms: poll,
                };
                if self.result_type.as_ref().and_then(RawString::as_str) == Some("task") {
                    return Some((task, true, ResultType::TASK, meta_opt));
                }
                let rt = borrow_any_result_type(&self.result_type)
                    .ok()?
                    .unwrap_or(ResultType::COMPLETE);
                Some((task, false, rt, meta_opt))
            })()
        {
            if is_create {
                return Some(ServerResult::CreateTaskResult(CreateTaskResult {
                    result_type: rt,
                    task,
                    meta: meta_opt,
                }));
            }
            if let Some(detailed) = (|| -> Option<DetailedTask> {
                let in_req = match c.input_requests.as_ref() {
                    None | Some(Value::Null) => None,
                    Some(v) => Some(from_owned_value::<InputRequests>(v.clone()).ok()?),
                };
                let res = match c.task_result.as_ref() {
                    None | Some(Value::Null) => None,
                    Some(v) => Some(from_owned_value::<JsonObject>(v.clone()).ok()?),
                };
                let err = match c.task_error.as_ref() {
                    None | Some(Value::Null) => None,
                    Some(v) => Some(from_owned_value::<JsonObject>(v.clone()).ok()?),
                };
                let wire = DetailedTaskWireOwned {
                    task,
                    input_requests: in_req,
                    result: res,
                    error: err,
                };
                DetailedTask::deserialize(wire.serialize(serde_json::value::Serializer).ok()?).ok()
            })() {
                return Some(ServerResult::GetTaskResult(GetTaskResult {
                    result_type: rt,
                    meta: meta_opt,
                    task: detailed,
                }));
            }
        }

        // 16. CallToolResult
        if (self.content.is_some() || self.structured_content.is_some() || self.is_error.is_some())
            && !matches!(self.content, Some(ContentField::Raw(_)))
            && let Ok(rt) = borrow_complete_result_type(&self.result_type)
            && let Ok(meta_opt) = borrow_opt_meta(&self.meta)
        {
            let err_opt = match self.is_error.as_ref() {
                None | Some(RawBool::Null) => Some(None),
                Some(RawBool::Bool(b)) => Some(Some(*b)),
                Some(RawBool::Other(_)) => None,
            };
            if let Some(err_opt) = err_opt {
                let content_vec = match self.content.take() {
                    None | Some(ContentField::Null) => Vec::new(),
                    Some(ContentField::Typed(v)) => v,
                    Some(ContentField::Raw(_)) => unreachable!(),
                };
                return Some(ServerResult::CallToolResult(CallToolResult {
                    result_type: rt,
                    content: content_vec,
                    structured_content: self.structured_content.take(),
                    is_error: err_opt,
                    meta: meta_opt,
                }));
            }
        }

        // 17. InputRequiredResult
        if self.result_type.as_ref().and_then(RawString::as_str) == Some("input_required")
            && (c.input_requests.is_some() || c.request_state.is_some())
            && let Ok(meta_opt) = borrow_opt_meta(&self.meta)
        {
            let in_req = match c.input_requests.as_ref() {
                None | Some(Value::Null) => Some(None),
                Some(v) => from_owned_value::<InputRequests>(v.clone()).ok().map(Some),
            };
            let req_state = borrow_opt_string(&c.request_state).ok();
            if let (Some(in_req_opt), Some(req_state_opt)) = (in_req, req_state)
                && (in_req_opt.is_some() || req_state_opt.is_some())
            {
                return Some(ServerResult::InputRequiredResult(InputRequiredResult {
                    result_type: ResultType::INPUT_REQUIRED,
                    input_requests: in_req_opt,
                    request_state: req_state_opt,
                    meta: meta_opt,
                }));
            }
        }

        // 18. TaskAckResult
        if !self.has_non_ack_keys
            && self.result_type.as_ref().and_then(RawString::as_str) == Some("complete")
            && let Ok(meta_opt) = borrow_opt_meta(&self.meta)
        {
            return Some(ServerResult::TaskAckResult(TaskAckResult {
                result_type: ResultType::COMPLETE,
                meta: meta_opt,
            }));
        }

        // 19. EmptyResult
        if !self.seen_any {
            return Some(ServerResult::EmptyResult(EmptyResult {}));
        }

        None
    }

    #[inline(never)]
    fn into_custom_result(self) -> ServerResult {
        let mut obj = JsonObject::new();
        for (k, v) in self.unknown {
            obj.insert(k, v);
        }
        if let Some(v) = self.result_type {
            obj.insert("resultType".to_owned(), v.into_value());
        }
        if let Some(v) = self.meta {
            obj.insert("_meta".to_owned(), v.into_value());
        }
        if let Some(v) = self.ttl_ms {
            obj.insert("ttlMs".to_owned(), v);
        }
        if let Some(v) = self.cache_scope {
            obj.insert("cacheScope".to_owned(), v);
        }
        if let Some(v) = self.next_cursor {
            obj.insert("nextCursor".to_owned(), v.into_value());
        }
        if let Some(v) = self.content {
            obj.insert("content".to_owned(), v.into_value());
        }
        if let Some(v) = self.structured_content {
            obj.insert("structuredContent".to_owned(), v);
        }
        if let Some(v) = self.is_error {
            obj.insert("isError".to_owned(), v.into_value());
        }
        if let Some(v) = self.contents {
            obj.insert("contents".to_owned(), v.into_value());
        }
        if let Some(v) = self.tools {
            obj.insert("tools".to_owned(), v.into_value());
        }
        if let Some(c) = self.cold {
            if let Some(v) = c.capabilities {
                obj.insert("capabilities".to_owned(), v);
            }
            if let Some(v) = c.instructions {
                obj.insert("instructions".to_owned(), v.into_value());
            }
            if let Some(v) = c.description {
                obj.insert("description".to_owned(), v.into_value());
            }
            if let Some(v) = c.supported_versions {
                obj.insert("supportedVersions".to_owned(), v);
            }
            if let Some(v) = c.protocol_version {
                obj.insert("protocolVersion".to_owned(), v.into_value());
            }
            if let Some(v) = c.server_info {
                obj.insert("serverInfo".to_owned(), v);
            }
            if let Some(v) = c.completion {
                obj.insert("completion".to_owned(), v);
            }
            if let Some(v) = c.messages {
                obj.insert("messages".to_owned(), v);
            }
            if let Some(v) = c.prompts {
                obj.insert("prompts".to_owned(), v);
            }
            if let Some(v) = c.resources {
                obj.insert("resources".to_owned(), v);
            }
            if let Some(v) = c.resource_templates {
                obj.insert("resourceTemplates".to_owned(), v);
            }
            if let Some(v) = c.skills {
                obj.insert("skills".to_owned(), v);
            }
            if let Some(v) = c.skill {
                obj.insert("skill".to_owned(), v);
            }
            if let Some(v) = c.action {
                obj.insert("action".to_owned(), v.into_value());
            }
            if let Some(v) = c.input_requests {
                obj.insert("inputRequests".to_owned(), v);
            }
            if let Some(v) = c.request_state {
                obj.insert("requestState".to_owned(), v.into_value());
            }
            if let Some(v) = c.task_id {
                obj.insert("taskId".to_owned(), v.into_value());
            }
            if let Some(v) = c.task_status {
                obj.insert("status".to_owned(), v.into_value());
            }
            if let Some(v) = c.task_status_message {
                obj.insert("statusMessage".to_owned(), v.into_value());
            }
            if let Some(v) = c.task_created_at {
                obj.insert("createdAt".to_owned(), v.into_value());
            }
            if let Some(v) = c.task_last_updated_at {
                obj.insert("lastUpdatedAt".to_owned(), v.into_value());
            }
            if let Some(v) = c.task_poll_interval {
                obj.insert("pollIntervalMs".to_owned(), v);
            }
            if let Some(v) = c.task_result {
                obj.insert("result".to_owned(), v);
            }
            if let Some(v) = c.task_error {
                obj.insert("error".to_owned(), v);
            }
        }
        ServerResult::CustomResult(CustomResult(Value::Object(obj)))
    }
}

impl<'de> Deserialize<'de> for ServerResult {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ServerResultVisitor;

        impl<'de> Visitor<'de> for ServerResultVisitor {
            type Value = ServerResult;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a server MCP result")
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(ServerResult::CustomResult(CustomResult(Value::Null)))
            }

            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(ServerResult::CustomResult(CustomResult(Value::Null)))
            }

            fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
                Ok(ServerResult::CustomResult(CustomResult(Value::Bool(v))))
            }

            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(ServerResult::CustomResult(CustomResult(Value::from(v))))
            }

            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(ServerResult::CustomResult(CustomResult(Value::from(v))))
            }

            fn visit_f64<E: DeError>(self, v: f64) -> Result<Self::Value, E> {
                Number::from_f64(v)
                    .map(|n| ServerResult::CustomResult(CustomResult(Value::Number(n))))
                    .ok_or_else(|| E::custom("non-finite float"))
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(ServerResult::CustomResult(CustomResult(Value::String(
                    v.to_owned(),
                ))))
            }

            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(ServerResult::CustomResult(CustomResult(Value::String(v))))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                Value::deserialize(SeqAccessDeserializer::new(seq))
                    .map(|v| ServerResult::CustomResult(CustomResult(v)))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut s = ServerResultSlots {
                    seen_any: false,
                    has_dup: false,
                    has_non_ack_keys: false,
                    result_type: None,
                    meta: None,
                    ttl_ms: None,
                    cache_scope: None,
                    next_cursor: None,
                    content: None,
                    structured_content: None,
                    is_error: None,
                    contents: None,
                    tools: None,
                    unknown: Vec::new(),
                    cold: None,
                };

                while let Some(BorrowedCowStr(key)) = map.next_key::<BorrowedCowStr<'de>>()? {
                    s.seen_any = true;
                    match key.as_ref() {
                        "content" => {
                            s.has_non_ack_keys = true;
                            if s.content.is_some() {
                                s.has_dup = true;
                            }
                            s.content = Some(map.next_value::<ContentField>()?);
                        }
                        "contents" => {
                            s.has_non_ack_keys = true;
                            if s.contents.is_some() {
                                s.has_dup = true;
                            }
                            s.contents = Some(map.next_value::<ContentsField>()?);
                        }
                        "tools" => {
                            s.has_non_ack_keys = true;
                            if s.tools.is_some() {
                                s.has_dup = true;
                            }
                            s.tools = Some(map.next_value::<ToolsField>()?);
                        }
                        "isError" => {
                            s.has_non_ack_keys = true;
                            if s.is_error.is_some() {
                                s.has_dup = true;
                            }
                            s.is_error = Some(map.next_value::<RawBool>()?);
                        }
                        "structuredContent" => {
                            s.has_non_ack_keys = true;
                            if s.structured_content.is_some() {
                                s.has_dup = true;
                            }
                            s.structured_content = Some(map.next_value::<Value>()?);
                        }
                        "resultType" => {
                            if s.result_type.is_some() {
                                s.has_dup = true;
                            }
                            s.result_type = Some(map.next_value::<RawString>()?);
                        }
                        "_meta" => {
                            if s.meta.is_some() {
                                s.has_dup = true;
                            }
                            s.meta = Some(map.next_value::<RawMeta>()?);
                        }
                        "ttlMs" => {
                            s.has_non_ack_keys = true;
                            if s.ttl_ms.is_some() {
                                s.has_dup = true;
                            }
                            s.ttl_ms = Some(map.next_value::<Value>()?);
                        }
                        "cacheScope" => {
                            s.has_non_ack_keys = true;
                            if s.cache_scope.is_some() {
                                s.has_dup = true;
                            }
                            s.cache_scope = Some(map.next_value::<Value>()?);
                        }
                        "nextCursor" => {
                            s.has_non_ack_keys = true;
                            if s.next_cursor.is_some() {
                                s.has_dup = true;
                            }
                            s.next_cursor = Some(map.next_value::<RawString>()?);
                        }
                        other => {
                            s.has_non_ack_keys = true;
                            if matches!(
                                other,
                                "capabilities"
                                    | "instructions"
                                    | "description"
                                    | "supportedVersions"
                                    | "protocolVersion"
                                    | "serverInfo"
                                    | "completion"
                                    | "messages"
                                    | "prompts"
                                    | "resources"
                                    | "resourceTemplates"
                                    | "skills"
                                    | "skill"
                                    | "action"
                                    | "inputRequests"
                                    | "requestState"
                                    | "taskId"
                                    | "status"
                                    | "statusMessage"
                                    | "createdAt"
                                    | "lastUpdatedAt"
                                    | "pollIntervalMs"
                                    | "result"
                                    | "error"
                            ) {
                                s.visit_cold_key(other, &mut map)?;
                            } else {
                                s.unknown
                                    .push((key.into_owned(), map.next_value::<Value>()?));
                            }
                        }
                    }
                }

                // Handle bare numbers under serde_json's `arbitrary_precision`.
                if let [(k, v)] = s.unknown.as_slice()
                    && k == "$serde_json::private::Number"
                    && let Some(num_str) = v.as_str()
                    && let Ok(num) = serde_json::from_str::<Number>(num_str)
                {
                    return Ok(ServerResult::CustomResult(CustomResult(Value::Number(num))));
                }

                if let Some(res) = s.try_decode() {
                    return Ok(res);
                }
                Ok(s.into_custom_result())
            }
        }

        deserializer.deserialize_any(ServerResultVisitor)
    }
}
