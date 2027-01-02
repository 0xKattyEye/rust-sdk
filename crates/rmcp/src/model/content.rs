//! Content types that flow between agents, tools, prompts, and LLMs.
//!
//! The core union is [`ContentBlock`] (text | image | audio | resource_link | resource),
//! matching the MCP 2025-11-25 `ContentBlock` definition. Each variant carries optional
//! [`Annotations`] and `_meta` inline.
//!
//! [`SamplingMessageContentBlock`] extends the union with `tool_use` and `tool_result`
//! variants for sampling messages (SEP-1577).

// ToolUseContent/ToolResultContent are SEP-2577-deprecated; internal references are expected.
#![expect(deprecated)]
use serde::{
    Deserialize, Deserializer, Serialize,
    de::{self, IgnoredAny, MapAccess, Visitor},
};
use serde_json::{Value, json};

use super::{Annotations, Icon, MetaObject, resource::ResourceContents};

// ---------------------------------------------------------------------------
// Flat content structs
// ---------------------------------------------------------------------------

/// Text content block (spec `TextContent`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct TextContent {
    /// The text content of the message.
    pub text: String,
    /// Optional protocol-level metadata for this content block.
    #[serde(rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub meta: Option<MetaObject>,
    /// Optional annotations describing how the client should use this content.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub annotations: Option<Annotations>,
}

impl TextContent {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            meta: None,
            annotations: None,
        }
    }

    pub fn with_meta(mut self, meta: MetaObject) -> Self {
        self.meta = Some(meta);
        self
    }

    pub fn with_annotations(mut self, annotations: Annotations) -> Self {
        self.annotations = Some(annotations);
        self
    }
}

/// Image content with base64-encoded data (spec `ImageContent`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct ImageContent {
    /// The base64-encoded image data.
    pub data: String,
    /// The MIME type of the image (e.g. `image/png`).
    pub mime_type: String,
    /// Optional protocol-level metadata for this content block.
    #[serde(rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub meta: Option<MetaObject>,
    /// Optional annotations describing how the client should use this content.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub annotations: Option<Annotations>,
}

impl ImageContent {
    pub fn new(data: impl Into<String>, mime_type: impl Into<String>) -> Self {
        Self {
            data: data.into(),
            mime_type: mime_type.into(),
            meta: None,
            annotations: None,
        }
    }

    pub fn with_meta(mut self, meta: MetaObject) -> Self {
        self.meta = Some(meta);
        self
    }

    pub fn with_annotations(mut self, annotations: Annotations) -> Self {
        self.annotations = Some(annotations);
        self
    }
}

/// Audio content with base64-encoded data (spec `AudioContent`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct AudioContent {
    /// The base64-encoded audio data.
    pub data: String,
    /// The MIME type of the audio (e.g. `audio/wav`).
    pub mime_type: String,
    /// Optional protocol-level metadata for this content block.
    #[serde(rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub meta: Option<MetaObject>,
    /// Optional annotations describing how the client should use this content.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub annotations: Option<Annotations>,
}

impl AudioContent {
    pub fn new(data: impl Into<String>, mime_type: impl Into<String>) -> Self {
        Self {
            data: data.into(),
            mime_type: mime_type.into(),
            meta: None,
            annotations: None,
        }
    }

    pub fn with_meta(mut self, meta: MetaObject) -> Self {
        self.meta = Some(meta);
        self
    }

    pub fn with_annotations(mut self, annotations: Annotations) -> Self {
        self.annotations = Some(annotations);
        self
    }
}

/// Embedded resource content (spec `EmbeddedResource`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct EmbeddedResource {
    /// The embedded resource contents (text or blob).
    pub resource: ResourceContents,
    /// Optional protocol-level metadata for this content block.
    #[serde(rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub meta: Option<MetaObject>,
    /// Optional annotations describing how the client should use this content.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub annotations: Option<Annotations>,
}

impl EmbeddedResource {
    pub fn new(resource: ResourceContents) -> Self {
        Self {
            resource,
            meta: None,
            annotations: None,
        }
    }

    pub fn get_text(&self) -> String {
        match &self.resource {
            ResourceContents::TextResourceContents { text, .. } => text.clone(),
            _ => String::new(),
        }
    }

    pub fn with_meta(mut self, meta: MetaObject) -> Self {
        self.meta = Some(meta);
        self
    }

    pub fn with_annotations(mut self, annotations: Annotations) -> Self {
        self.annotations = Some(annotations);
        self
    }
}

/// Tool call request from assistant (SEP-1577).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[non_exhaustive]
#[deprecated(
    since = "2.0.0",
    note = "Sampling is deprecated by SEP-2577 and will be removed in a future release. See https://github.com/modelcontextprotocol/modelcontextprotocol/pull/2577"
)]
pub struct ToolUseContent {
    pub id: String,
    pub name: String,
    pub input: super::JsonObject,
    #[serde(rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub meta: Option<MetaObject>,
}

/// Tool execution result in user message (SEP-1577).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[non_exhaustive]
#[deprecated(
    since = "2.0.0",
    note = "Sampling is deprecated by SEP-2577 and will be removed in a future release. See https://github.com/modelcontextprotocol/modelcontextprotocol/pull/2577"
)]
pub struct ToolResultContent {
    #[serde(rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub meta: Option<MetaObject>,
    pub tool_use_id: String,
    pub content: Vec<ContentBlock>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structured_content: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
}

impl ToolUseContent {
    pub fn new(id: impl Into<String>, name: impl Into<String>, input: super::JsonObject) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            input,
            meta: None,
        }
    }
}

impl ToolResultContent {
    pub fn new(tool_use_id: impl Into<String>, content: Vec<ContentBlock>) -> Self {
        Self {
            meta: None,
            tool_use_id: tool_use_id.into(),
            content,
            structured_content: None,
            is_error: None,
        }
    }

    pub fn error(tool_use_id: impl Into<String>, content: Vec<ContentBlock>) -> Self {
        Self {
            meta: None,
            tool_use_id: tool_use_id.into(),
            content,
            structured_content: None,
            is_error: Some(true),
        }
    }
}

// ---------------------------------------------------------------------------
// ContentBlock — the unified content union (spec `ContentBlock`)
// ---------------------------------------------------------------------------

/// Unified content block union (spec `ContentBlock`).
///
/// `text | image | audio | resource_link | resource`
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub enum ContentBlock {
    Text(TextContent),
    Image(ImageContent),
    Audio(AudioContent),
    Resource(EmbeddedResource),
    ResourceLink(super::resource::Resource),
}

impl<'de> Deserialize<'de> for ContentBlock {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Clone, Copy)]
        enum ContentTag {
            Text,
            Image,
            Audio,
            Resource,
            ResourceLink,
        }

        impl ContentTag {
            fn from_str(s: &str) -> Option<Self> {
                match s {
                    "text" => Some(Self::Text),
                    "image" => Some(Self::Image),
                    "audio" => Some(Self::Audio),
                    "resource" => Some(Self::Resource),
                    "resource_link" => Some(Self::ResourceLink),
                    _ => None,
                }
            }
        }

        impl<'de> Deserialize<'de> for ContentTag {
            fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
            where
                D: Deserializer<'de>,
            {
                struct ContentTagVisitor;

                impl Visitor<'_> for ContentTagVisitor {
                    type Value = ContentTag;

                    fn expecting(
                        &self,
                        formatter: &mut std::fmt::Formatter<'_>,
                    ) -> std::fmt::Result {
                        formatter.write_str("a content block type string")
                    }

                    fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                        ContentTag::from_str(v).ok_or_else(|| {
                            E::unknown_variant(
                                v,
                                &["text", "image", "audio", "resource", "resource_link"],
                            )
                        })
                    }

                    fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                        ContentTag::from_str(&v).ok_or_else(|| {
                            E::unknown_variant(
                                &v,
                                &["text", "image", "audio", "resource", "resource_link"],
                            )
                        })
                    }
                }

                deserializer.deserialize_str(ContentTagVisitor)
            }
        }

        struct FieldKey<'de>(std::borrow::Cow<'de, str>);

        impl FieldKey<'_> {
            #[inline]
            fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl<'de> Deserialize<'de> for FieldKey<'de> {
            fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
            where
                D: Deserializer<'de>,
            {
                struct FieldKeyVisitor;
                impl<'de> Visitor<'de> for FieldKeyVisitor {
                    type Value = FieldKey<'de>;
                    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        f.write_str("a field name")
                    }
                    fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                        Ok(FieldKey(std::borrow::Cow::Owned(v.to_owned())))
                    }
                    fn visit_borrowed_str<E: de::Error>(
                        self,
                        v: &'de str,
                    ) -> Result<Self::Value, E> {
                        Ok(FieldKey(std::borrow::Cow::Borrowed(v)))
                    }
                    fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                        Ok(FieldKey(std::borrow::Cow::Owned(v)))
                    }
                }
                deserializer.deserialize_identifier(FieldKeyVisitor)
            }
        }

        #[inline]
        fn set_required<E: de::Error, T>(
            slot: &mut Option<T>,
            value: T,
            field: &'static str,
        ) -> Result<(), E> {
            if slot.is_some() {
                return Err(E::duplicate_field(field));
            }
            *slot = Some(value);
            Ok(())
        }

        #[inline]
        fn set_optional<E: de::Error, T>(
            slot: &mut Option<T>,
            value: Option<T>,
            field: &'static str,
        ) -> Result<(), E> {
            if slot.is_some() {
                return Err(E::duplicate_field(field));
            }
            *slot = value;
            Ok(())
        }

        struct ContentBlockVisitor;

        impl<'de> Visitor<'de> for ContentBlockVisitor {
            type Value = ContentBlock;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("internally tagged enum ContentBlock")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let Some(first_key) = map.next_key::<FieldKey<'de>>()? else {
                    return Err(de::Error::missing_field("type"));
                };

                // Fast path: `"type"` is the first field (canonical wire format).
                // Dispatches directly into the concrete variant with zero intermediate buffering.
                if first_key.as_str() == "type" {
                    let tag = map.next_value::<ContentTag>()?;
                    return match tag {
                        ContentTag::Text => {
                            let mut text: Option<String> = None;
                            let mut meta: Option<MetaObject> = None;
                            let mut annotations: Option<Annotations> = None;
                            while let Some(key) = map.next_key::<FieldKey<'de>>()? {
                                match key.as_str() {
                                    "text" => set_required(&mut text, map.next_value()?, "text")?,
                                    "_meta" => set_optional(&mut meta, map.next_value()?, "_meta")?,
                                    "annotations" => set_optional(
                                        &mut annotations,
                                        map.next_value()?,
                                        "annotations",
                                    )?,
                                    _ => {
                                        let _ = map.next_value::<IgnoredAny>()?;
                                    }
                                }
                            }
                            Ok(ContentBlock::Text(TextContent {
                                text: text.ok_or_else(|| de::Error::missing_field("text"))?,
                                meta,
                                annotations,
                            }))
                        }
                        ContentTag::Image => {
                            let mut data: Option<String> = None;
                            let mut mime_type: Option<String> = None;
                            let mut meta: Option<MetaObject> = None;
                            let mut annotations: Option<Annotations> = None;
                            while let Some(key) = map.next_key::<FieldKey<'de>>()? {
                                match key.as_str() {
                                    "data" => set_required(&mut data, map.next_value()?, "data")?,
                                    "mimeType" => {
                                        set_required(&mut mime_type, map.next_value()?, "mimeType")?
                                    }
                                    "_meta" => set_optional(&mut meta, map.next_value()?, "_meta")?,
                                    "annotations" => set_optional(
                                        &mut annotations,
                                        map.next_value()?,
                                        "annotations",
                                    )?,
                                    _ => {
                                        let _ = map.next_value::<IgnoredAny>()?;
                                    }
                                }
                            }
                            Ok(ContentBlock::Image(ImageContent {
                                data: data.ok_or_else(|| de::Error::missing_field("data"))?,
                                mime_type: mime_type
                                    .ok_or_else(|| de::Error::missing_field("mimeType"))?,
                                meta,
                                annotations,
                            }))
                        }
                        ContentTag::Audio => {
                            let mut data: Option<String> = None;
                            let mut mime_type: Option<String> = None;
                            let mut meta: Option<MetaObject> = None;
                            let mut annotations: Option<Annotations> = None;
                            while let Some(key) = map.next_key::<FieldKey<'de>>()? {
                                match key.as_str() {
                                    "data" => set_required(&mut data, map.next_value()?, "data")?,
                                    "mimeType" => {
                                        set_required(&mut mime_type, map.next_value()?, "mimeType")?
                                    }
                                    "_meta" => set_optional(&mut meta, map.next_value()?, "_meta")?,
                                    "annotations" => set_optional(
                                        &mut annotations,
                                        map.next_value()?,
                                        "annotations",
                                    )?,
                                    _ => {
                                        let _ = map.next_value::<IgnoredAny>()?;
                                    }
                                }
                            }
                            Ok(ContentBlock::Audio(AudioContent {
                                data: data.ok_or_else(|| de::Error::missing_field("data"))?,
                                mime_type: mime_type
                                    .ok_or_else(|| de::Error::missing_field("mimeType"))?,
                                meta,
                                annotations,
                            }))
                        }
                        ContentTag::Resource => {
                            let mut resource: Option<ResourceContents> = None;
                            let mut meta: Option<MetaObject> = None;
                            let mut annotations: Option<Annotations> = None;
                            while let Some(key) = map.next_key::<FieldKey<'de>>()? {
                                match key.as_str() {
                                    "resource" => {
                                        set_required(&mut resource, map.next_value()?, "resource")?
                                    }
                                    "_meta" => set_optional(&mut meta, map.next_value()?, "_meta")?,
                                    "annotations" => set_optional(
                                        &mut annotations,
                                        map.next_value()?,
                                        "annotations",
                                    )?,
                                    _ => {
                                        let _ = map.next_value::<IgnoredAny>()?;
                                    }
                                }
                            }
                            Ok(ContentBlock::Resource(EmbeddedResource {
                                resource: resource
                                    .ok_or_else(|| de::Error::missing_field("resource"))?,
                                meta,
                                annotations,
                            }))
                        }
                        ContentTag::ResourceLink => {
                            let mut uri: Option<String> = None;
                            let mut name: Option<String> = None;
                            let mut title: Option<String> = None;
                            let mut description: Option<String> = None;
                            let mut mime_type: Option<String> = None;
                            let mut size: Option<u64> = None;
                            let mut icons: Option<Vec<Icon>> = None;
                            let mut meta: Option<MetaObject> = None;
                            let mut annotations: Option<Annotations> = None;
                            while let Some(key) = map.next_key::<FieldKey<'de>>()? {
                                match key.as_str() {
                                    "uri" => set_required(&mut uri, map.next_value()?, "uri")?,
                                    "name" => set_required(&mut name, map.next_value()?, "name")?,
                                    "title" => {
                                        set_optional(&mut title, map.next_value()?, "title")?
                                    }
                                    "description" => set_optional(
                                        &mut description,
                                        map.next_value()?,
                                        "description",
                                    )?,
                                    "mimeType" => {
                                        set_optional(&mut mime_type, map.next_value()?, "mimeType")?
                                    }
                                    "size" => set_optional(&mut size, map.next_value()?, "size")?,
                                    "icons" => {
                                        set_optional(&mut icons, map.next_value()?, "icons")?
                                    }
                                    "_meta" => set_optional(&mut meta, map.next_value()?, "_meta")?,
                                    "annotations" => set_optional(
                                        &mut annotations,
                                        map.next_value()?,
                                        "annotations",
                                    )?,
                                    _ => {
                                        let _ = map.next_value::<IgnoredAny>()?;
                                    }
                                }
                            }
                            Ok(ContentBlock::ResourceLink(super::resource::Resource {
                                uri: uri.ok_or_else(|| de::Error::missing_field("uri"))?,
                                name: name.ok_or_else(|| de::Error::missing_field("name"))?,
                                title,
                                description,
                                mime_type,
                                size,
                                icons,
                                meta,
                                annotations,
                            }))
                        }
                    };
                }

                // General path: `"type"` was not the first key. Collect pre-`"type"` fields
                // into typed values without building a `serde::__private::de::Content` tree.
                parse_content_block_out_of_order(map, first_key)
            }
        }

        enum PreValue {
            Null,
            Str(String),
            U64(u64),
            Icons(Vec<Icon>),
            Map(crate::model::JsonObject),
            Invalid,
        }

        struct PreVisitor;

        impl<'de> Visitor<'de> for PreVisitor {
            type Value = PreValue;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("any JSON value")
            }

            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(PreValue::Null)
            }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(PreValue::Null)
            }
            fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
                d.deserialize_any(self)
            }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(PreValue::Invalid)
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
                Ok(u64::try_from(v).map_or(PreValue::Invalid, PreValue::U64))
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
                Ok(PreValue::U64(v))
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(PreValue::Invalid)
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(PreValue::Str(v.to_owned()))
            }
            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(PreValue::Str(v))
            }
            fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut icons = Vec::new();
                let mut valid = true;
                while let Some(item) = seq.next_element::<Option<Icon>>()? {
                    match item {
                        Some(icon) => icons.push(icon),
                        None => valid = false,
                    }
                }
                Ok(if valid {
                    PreValue::Icons(icons)
                } else {
                    PreValue::Invalid
                })
            }
            fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut obj = crate::model::JsonObject::new();
                while let Some((k, v)) = map.next_entry::<String, Value>()? {
                    obj.insert(k, v);
                }
                Ok(PreValue::Map(obj))
            }
        }

        #[expect(clippy::too_many_lines)]
        fn parse_content_block_out_of_order<'de, A>(
            mut map: A,
            first_key: FieldKey<'de>,
        ) -> Result<ContentBlock, A::Error>
        where
            A: MapAccess<'de>,
        {
            let mut pre: Vec<(&'static str, PreValue)> = Vec::with_capacity(8);
            let mut dup: Vec<&'static str> = Vec::new();

            let mut push_pre = |k: &str, map: &mut A| -> Result<(), A::Error> {
                let static_key = match k {
                    "text" => Some("text"),
                    "data" => Some("data"),
                    "mimeType" => Some("mimeType"),
                    "resource" => Some("resource"),
                    "uri" => Some("uri"),
                    "name" => Some("name"),
                    "title" => Some("title"),
                    "description" => Some("description"),
                    "size" => Some("size"),
                    "icons" => Some("icons"),
                    "_meta" => Some("_meta"),
                    "annotations" => Some("annotations"),
                    _ => None,
                };
                if let Some(sk) = static_key {
                    if pre.iter().any(|(existing, _)| *existing == sk) {
                        if !dup.contains(&sk) {
                            dup.push(sk);
                        }
                        let _ = map.next_value::<IgnoredAny>()?;
                    } else {
                        pre.push((sk, map.next_value::<PreValue>()?));
                    }
                } else {
                    let _ = map.next_value::<IgnoredAny>()?;
                }
                Ok(())
            };

            push_pre(first_key.as_str(), &mut map)?;

            let tag = loop {
                let Some(key) = map.next_key::<FieldKey<'de>>()? else {
                    return Err(de::Error::missing_field("type"));
                };
                if key.as_str() == "type" {
                    break map.next_value::<ContentTag>()?;
                }
                push_pre(key.as_str(), &mut map)?;
            };

            while let Some(key) = map.next_key::<FieldKey<'de>>()? {
                push_pre(key.as_str(), &mut map)?;
            }

            let check_dup = |field: &'static str| -> Result<(), A::Error> {
                if dup.contains(&field) {
                    Err(<A::Error as de::Error>::duplicate_field(field))
                } else {
                    Ok(())
                }
            };

            let take_str = |pre: &mut Vec<(&'static str, PreValue)>,
                            field: &'static str|
             -> Result<Option<String>, A::Error> {
                check_dup(field)?;
                let Some(idx) = pre.iter().position(|(k, _)| *k == field) else {
                    return Ok(None);
                };
                match pre.swap_remove(idx).1 {
                    PreValue::Str(s) => Ok(Some(s)),
                    PreValue::Null => {
                        Err(de::Error::invalid_type(de::Unexpected::Unit, &"a string"))
                    }
                    _ => Err(de::Error::invalid_type(
                        de::Unexpected::Other("value"),
                        &"a string",
                    )),
                }
            };

            let mut meta: Option<MetaObject> = None;
            let mut annotations: Option<Annotations> = None;
            if let Some(idx) = pre.iter().position(|(k, _)| *k == "_meta") {
                check_dup("_meta")?;
                if let PreValue::Map(obj) = pre.swap_remove(idx).1 {
                    meta = Some(MetaObject(obj));
                }
            }
            if let Some(idx) = pre.iter().position(|(k, _)| *k == "annotations") {
                check_dup("annotations")?;
                if let PreValue::Map(obj) = pre.swap_remove(idx).1 {
                    annotations = serde_json::from_value(Value::Object(obj)).ok();
                }
            }

            match tag {
                ContentTag::Text => {
                    let text = take_str(&mut pre, "text")?;
                    Ok(ContentBlock::Text(TextContent {
                        text: text.ok_or_else(|| de::Error::missing_field("text"))?,
                        meta,
                        annotations,
                    }))
                }
                ContentTag::Image => {
                    let data = take_str(&mut pre, "data")?;
                    let mime_type = take_str(&mut pre, "mimeType")?;
                    Ok(ContentBlock::Image(ImageContent {
                        data: data.ok_or_else(|| de::Error::missing_field("data"))?,
                        mime_type: mime_type.ok_or_else(|| de::Error::missing_field("mimeType"))?,
                        meta,
                        annotations,
                    }))
                }
                ContentTag::Audio => {
                    let data = take_str(&mut pre, "data")?;
                    let mime_type = take_str(&mut pre, "mimeType")?;
                    Ok(ContentBlock::Audio(AudioContent {
                        data: data.ok_or_else(|| de::Error::missing_field("data"))?,
                        mime_type: mime_type.ok_or_else(|| de::Error::missing_field("mimeType"))?,
                        meta,
                        annotations,
                    }))
                }
                ContentTag::Resource => {
                    check_dup("resource")?;
                    let resource = match pre.iter().position(|(k, _)| *k == "resource") {
                        Some(idx) => match pre.swap_remove(idx).1 {
                            PreValue::Map(obj) => serde_json::from_value(Value::Object(obj))
                                .map_err(|_| {
                                    de::Error::invalid_type(
                                        de::Unexpected::Other("value"),
                                        &"ResourceContents",
                                    )
                                })?,
                            PreValue::Null => {
                                return Err(de::Error::invalid_type(
                                    de::Unexpected::Unit,
                                    &"ResourceContents",
                                ));
                            }
                            _ => {
                                return Err(de::Error::invalid_type(
                                    de::Unexpected::Other("value"),
                                    &"ResourceContents",
                                ));
                            }
                        },
                        None => None,
                    };
                    Ok(ContentBlock::Resource(EmbeddedResource {
                        resource: resource.ok_or_else(|| de::Error::missing_field("resource"))?,
                        meta,
                        annotations,
                    }))
                }
                ContentTag::ResourceLink => {
                    let uri = take_str(&mut pre, "uri")?;
                    let name = take_str(&mut pre, "name")?;
                    let title = take_str(&mut pre, "title")?;
                    let description = take_str(&mut pre, "description")?;
                    let mime_type = take_str(&mut pre, "mimeType")?;
                    let size = if let Some(idx) = pre.iter().position(|(k, _)| *k == "size") {
                        check_dup("size")?;
                        match pre.swap_remove(idx).1 {
                            PreValue::U64(n) => Some(n),
                            _ => None,
                        }
                    } else {
                        None
                    };
                    let icons = if let Some(idx) = pre.iter().position(|(k, _)| *k == "icons") {
                        check_dup("icons")?;
                        match pre.swap_remove(idx).1 {
                            PreValue::Icons(v) => Some(v),
                            _ => None,
                        }
                    } else {
                        None
                    };
                    Ok(ContentBlock::ResourceLink(super::resource::Resource {
                        uri: uri.ok_or_else(|| de::Error::missing_field("uri"))?,
                        name: name.ok_or_else(|| de::Error::missing_field("name"))?,
                        title,
                        description,
                        mime_type,
                        size,
                        icons,
                        meta,
                        annotations,
                    }))
                }
            }
        }

        impl<'de> Deserialize<'de> for PreValue {
            fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
            where
                D: Deserializer<'de>,
            {
                deserializer.deserialize_any(PreVisitor)
            }
        }

        deserializer.deserialize_map(ContentBlockVisitor)
    }
}

impl ContentBlock {
    pub fn json<S: Serialize>(json: S) -> Result<Self, crate::ErrorData> {
        let json = serde_json::to_string(&json).map_err(|e| {
            crate::ErrorData::internal_error(
                "fail to serialize response to json",
                Some(json!(
                    {"reason": e.to_string()}
                )),
            )
        })?;
        Ok(ContentBlock::text(json))
    }

    pub fn text(text: impl Into<String>) -> Self {
        ContentBlock::Text(TextContent::new(text))
    }

    pub fn image(data: impl Into<String>, mime_type: impl Into<String>) -> Self {
        ContentBlock::Image(ImageContent::new(data, mime_type))
    }

    pub fn audio(data: impl Into<String>, mime_type: impl Into<String>) -> Self {
        ContentBlock::Audio(AudioContent::new(data, mime_type))
    }

    pub fn resource(resource: ResourceContents) -> Self {
        ContentBlock::Resource(EmbeddedResource::new(resource))
    }

    pub fn embedded_text(uri: impl Into<String>, content: impl Into<String>) -> Self {
        ContentBlock::Resource(EmbeddedResource::new(
            ResourceContents::TextResourceContents {
                uri: uri.into(),
                mime_type: Some("text/plain".to_string()),
                text: content.into(),
                meta: None,
            },
        ))
    }

    pub fn resource_link(resource: super::resource::Resource) -> Self {
        ContentBlock::ResourceLink(resource)
    }

    pub fn as_text(&self) -> Option<&TextContent> {
        match self {
            ContentBlock::Text(text) => Some(text),
            _ => None,
        }
    }

    pub fn as_image(&self) -> Option<&ImageContent> {
        match self {
            ContentBlock::Image(image) => Some(image),
            _ => None,
        }
    }

    pub fn as_resource(&self) -> Option<&EmbeddedResource> {
        match self {
            ContentBlock::Resource(resource) => Some(resource),
            _ => None,
        }
    }

    pub fn as_resource_link(&self) -> Option<&super::resource::Resource> {
        match self {
            ContentBlock::ResourceLink(link) => Some(link),
            _ => None,
        }
    }

    pub fn as_audio(&self) -> Option<&AudioContent> {
        match self {
            ContentBlock::Audio(audio) => Some(audio),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// JsonContent (unchanged)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsonContent<S: Serialize>(S);

// ---------------------------------------------------------------------------
// IntoContents
// ---------------------------------------------------------------------------

/// Types that can be converted into a list of content blocks.
pub trait IntoContents {
    fn into_contents(self) -> Vec<ContentBlock>;
}

impl IntoContents for ContentBlock {
    fn into_contents(self) -> Vec<ContentBlock> {
        vec![self]
    }
}

impl IntoContents for String {
    fn into_contents(self) -> Vec<ContentBlock> {
        vec![ContentBlock::text(self)]
    }
}

impl IntoContents for () {
    fn into_contents(self) -> Vec<ContentBlock> {
        vec![]
    }
}

#[cfg(test)]
mod tests {
    use serde_json;

    use super::*;

    #[test]
    fn test_image_content_serialization() {
        let image = ImageContent::new("base64data", "image/png");
        let json = serde_json::to_string(&image).unwrap();
        assert!(json.contains("mimeType"));
        assert!(!json.contains("mime_type"));
    }

    #[test]
    fn test_audio_content_serialization() {
        let audio = AudioContent::new("base64audiodata", "audio/wav");
        let json = serde_json::to_string(&audio).unwrap();
        assert!(json.contains("mimeType"));
        assert!(!json.contains("mime_type"));
    }

    #[test]
    fn test_audio_content_has_meta() {
        let audio = AudioContent::new("data", "audio/wav").with_meta(MetaObject::default());
        let json = serde_json::to_value(&audio).unwrap();
        assert!(json.get("_meta").is_some());
    }

    #[test]
    fn test_resource_link_serialization() {
        use super::super::resource::Resource;

        let resource_link = ContentBlock::ResourceLink(Resource {
            uri: "file:///test.txt".to_string(),
            name: "test.txt".to_string(),
            title: None,
            description: Some("A test file".to_string()),
            mime_type: Some("text/plain".to_string()),
            size: Some(100),
            icons: None,
            meta: None,
            annotations: None,
        });

        let json = serde_json::to_string(&resource_link).unwrap();
        assert!(json.contains("\"type\":\"resource_link\""));
        assert!(json.contains("\"uri\":\"file:///test.txt\""));
        assert!(json.contains("\"name\":\"test.txt\""));
    }

    #[test]
    fn test_resource_link_deserialization() {
        let json = r#"{
            "type": "resource_link",
            "uri": "file:///example.txt",
            "name": "example.txt",
            "description": "Example file",
            "mimeType": "text/plain"
        }"#;

        let content: ContentBlock = serde_json::from_str(json).unwrap();

        if let ContentBlock::ResourceLink(resource) = content {
            assert_eq!(resource.uri, "file:///example.txt");
            assert_eq!(resource.name, "example.txt");
            assert_eq!(resource.description, Some("Example file".to_string()));
            assert_eq!(resource.mime_type, Some("text/plain".to_string()));
        } else {
            panic!("Expected ResourceLink variant");
        }
    }

    #[test]
    fn test_content_block_text_with_annotations() {
        let block = ContentBlock::Text(
            TextContent::new("hello").with_annotations(Annotations::default().with_priority(0.8)),
        );
        let json = serde_json::to_value(&block).unwrap();
        assert_eq!(json["type"], "text");
        assert_eq!(json["text"], "hello");
        assert_eq!(json["annotations"]["priority"], 0.8_f32);
    }
}
