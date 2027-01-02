use std::collections::BTreeMap;
#[cfg(any(feature = "server", feature = "macros"))]
use std::marker::PhantomData;

#[cfg(any(feature = "server", feature = "macros"))]
use pastey::paste;
use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{MapAccess, Visitor},
    ser::SerializeMap,
};
use serde_json::Value;

use super::{JsonObject, SkillsCapability};
pub type ExperimentalCapabilities = BTreeMap<String, JsonObject>;

/// MCP extension capabilities map.
///
/// Keys are extension identifiers in the format `{vendor-prefix}/{extension-name}`
/// (e.g., `io.modelcontextprotocol/ui`, `io.modelcontextprotocol/oauth-client-credentials`).
/// Values are per-extension settings objects. An empty object indicates support with no settings.
///
/// # Example
///
/// ```rust
/// use rmcp::model::ExtensionCapabilities;
/// use serde_json::json;
///
/// let mut extensions = ExtensionCapabilities::new();
/// extensions.insert(
///     "io.modelcontextprotocol/ui".to_string(),
///     serde_json::from_value(json!({
///         "mimeTypes": ["text/html;profile=mcp-app"]
///     })).unwrap()
/// );
/// ```
pub type ExtensionCapabilities = BTreeMap<String, JsonObject>;

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct PromptsCapability {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub list_changed: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct ResourcesCapability {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subscribe: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub list_changed: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct ToolsCapability {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub list_changed: Option<bool>,
}

/// Roots capability. Deprecated by SEP-2577; remains functional and will be
/// removed in a future release.
/// See <https://github.com/modelcontextprotocol/modelcontextprotocol/pull/2577>.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct RootsCapabilities {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub list_changed: Option<bool>,
}

/// Capability for handling elicitation requests from servers.
/// Elicitation allows servers to request interactive input from users during tool execution.
/// This capability indicates that a client can handle elicitation requests and present
/// appropriate UI to users for collecting the requested information.
///
/// Capability for form mode elicitation.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct FormElicitationCapability {
    /// Whether the client supports JSON Schema validation for elicitation responses.
    /// When true, the client will validate user input against the requested_schema
    /// before sending the response back to the server.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schema_validation: Option<bool>,
}

impl FormElicitationCapability {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_schema_validation(mut self, enabled: bool) -> Self {
        self.schema_validation = Some(enabled);
        self
    }
}

/// Capability for URL mode elicitation.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Default)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct UrlElicitationCapability {}

impl UrlElicitationCapability {
    pub fn new() -> Self {
        Self::default()
    }
}

/// Elicitation allows servers to request interactive input from users during tool execution.
/// This capability indicates that a client can handle elicitation requests and present
/// appropriate UI to users for collecting the requested information.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct ElicitationCapability {
    /// Whether client supports form-based elicitation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub form: Option<FormElicitationCapability>,
    /// Whether client supports URL-based elicitation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<UrlElicitationCapability>,
}

impl ElicitationCapability {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_form(mut self, form: FormElicitationCapability) -> Self {
        self.form = Some(form);
        self
    }

    pub fn with_url(mut self, url: UrlElicitationCapability) -> Self {
        self.url = Some(url);
        self
    }

    /// Whether form mode is declared. An empty object means form mode only.
    pub fn supports_form(&self) -> bool {
        self.form.is_some() || self.url.is_none()
    }

    /// Whether URL mode is declared.
    pub fn supports_url(&self) -> bool {
        self.url.is_some()
    }
}

/// Sampling capability with optional sub-capabilities (SEP-1577).
///
/// Deprecated by SEP-2577; remains functional and will be removed in a future
/// release.
/// See <https://github.com/modelcontextprotocol/modelcontextprotocol/pull/2577>.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct SamplingCapability {
    /// Support for `tools` and `toolChoice` parameters
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<JsonObject>,
    /// Support for `includeContext` (soft-deprecated)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<JsonObject>,
}

///
/// # Builder
/// ```rust
/// # use rmcp::model::ClientCapabilities;
/// let cap = ClientCapabilities::builder()
///     .enable_experimental()
///     .build();
/// ```
#[derive(Debug, Clone, PartialEq, Default)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct ClientCapabilities {
    pub experimental: Option<ExperimentalCapabilities>,
    /// Optional MCP extensions that the client supports (SEP-1724).
    /// Keys are extension identifiers (e.g., `"io.modelcontextprotocol/ui"`),
    /// values are per-extension settings objects. An empty object indicates
    /// support with no settings.
    pub extensions: Option<ExtensionCapabilities>,
    /// Capability for filesystem roots (deprecated by SEP-2577).
    pub roots: Option<RootsCapabilities>,
    /// Capability for LLM sampling requests (SEP-1577, deprecated by SEP-2577).
    pub sampling: Option<SamplingCapability>,
    /// Capability to handle elicitation requests from servers for interactive user input
    pub elicitation: Option<ElicitationCapability>,
    /// Capabilities not modeled above. The schema leaves the set open, so they
    /// are kept as-is and survive a deserialize/serialize round trip.
    #[cfg_attr(feature = "schemars", schemars(flatten))]
    pub extra: JsonObject,
}

impl Serialize for ClientCapabilities {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let len = usize::from(self.experimental.is_some())
            + usize::from(self.extensions.is_some())
            + usize::from(self.roots.is_some())
            + usize::from(self.sampling.is_some())
            + usize::from(self.elicitation.is_some())
            + self.extra.len();
        let mut map = serializer.serialize_map(Some(len))?;
        if let Some(experimental) = &self.experimental {
            map.serialize_entry("experimental", experimental)?;
        }
        if let Some(extensions) = &self.extensions {
            map.serialize_entry("extensions", extensions)?;
        }
        if let Some(roots) = &self.roots {
            map.serialize_entry("roots", roots)?;
        }
        if let Some(sampling) = &self.sampling {
            map.serialize_entry("sampling", sampling)?;
        }
        if let Some(elicitation) = &self.elicitation {
            map.serialize_entry("elicitation", elicitation)?;
        }
        for (k, v) in &self.extra {
            map.serialize_entry(k, v)?;
        }
        map.end()
    }
}

mod client_capabilities_serde {
    use super::*;

    enum Field {
        Experimental,
        Extensions,
        Roots,
        Sampling,
        Elicitation,
        Other(String),
    }

    impl<'de> Deserialize<'de> for Field {
        fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
        where
            D: Deserializer<'de>,
        {
            struct FieldVisitor;

            impl Visitor<'_> for FieldVisitor {
                type Value = Field;

                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("a client capability field name")
                }

                #[inline]
                fn visit_str<E>(self, value: &str) -> Result<Field, E> {
                    Ok(match value {
                        "experimental" => Field::Experimental,
                        "extensions" => Field::Extensions,
                        "roots" => Field::Roots,
                        "sampling" => Field::Sampling,
                        "elicitation" => Field::Elicitation,
                        _ => Field::Other(value.to_owned()),
                    })
                }

                #[inline]
                fn visit_string<E>(self, value: String) -> Result<Field, E> {
                    Ok(match value.as_str() {
                        "experimental" => Field::Experimental,
                        "extensions" => Field::Extensions,
                        "roots" => Field::Roots,
                        "sampling" => Field::Sampling,
                        "elicitation" => Field::Elicitation,
                        _ => Field::Other(value),
                    })
                }
            }

            deserializer.deserialize_identifier(FieldVisitor)
        }
    }

    pub(super) struct ClientCapabilitiesVisitor;

    impl<'de> Visitor<'de> for ClientCapabilitiesVisitor {
        type Value = ClientCapabilities;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("struct ClientCapabilities")
        }

        #[inline]
        fn visit_map<A>(self, mut map: A) -> Result<ClientCapabilities, A::Error>
        where
            A: MapAccess<'de>,
        {
            let mut experimental: Option<ExperimentalCapabilities> = None;
            let mut extensions: Option<ExtensionCapabilities> = None;
            let mut roots: Option<RootsCapabilities> = None;
            let mut sampling: Option<SamplingCapability> = None;
            let mut elicitation: Option<ElicitationCapability> = None;
            let mut extra = JsonObject::new();

            while let Some(key) = map.next_key::<Field>()? {
                match key {
                    Field::Experimental => {
                        if experimental.is_some() {
                            return Err(serde::de::Error::duplicate_field("experimental"));
                        }
                        experimental = map.next_value()?;
                    }
                    Field::Extensions => {
                        if extensions.is_some() {
                            return Err(serde::de::Error::duplicate_field("extensions"));
                        }
                        extensions = map.next_value()?;
                    }
                    Field::Roots => {
                        if roots.is_some() {
                            return Err(serde::de::Error::duplicate_field("roots"));
                        }
                        roots = map.next_value()?;
                    }
                    Field::Sampling => {
                        if sampling.is_some() {
                            return Err(serde::de::Error::duplicate_field("sampling"));
                        }
                        sampling = map.next_value()?;
                    }
                    Field::Elicitation => {
                        if elicitation.is_some() {
                            return Err(serde::de::Error::duplicate_field("elicitation"));
                        }
                        elicitation = map.next_value()?;
                    }
                    Field::Other(k) => {
                        extra.insert(k, map.next_value()?);
                    }
                }
            }

            Ok(ClientCapabilities {
                experimental,
                extensions,
                roots,
                sampling,
                elicitation,
                extra,
            })
        }
    }
}

impl<'de> Deserialize<'de> for ClientCapabilities {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_map(client_capabilities_serde::ClientCapabilitiesVisitor)
    }
}

impl ClientCapabilities {
    /// Returns `true` if the `io.modelcontextprotocol/tasks` extension
    /// (SEP-2663) is declared in [`Self::extensions`].
    pub fn supports_tasks(&self) -> bool {
        self.extensions
            .as_ref()
            .is_some_and(|e| e.contains_key(super::TASKS_EXTENSION_ID))
    }

    /// Validates whether a raw JSON [`Value`] decodes as a [`ClientCapabilities`]
    /// without allocating intermediate maps or strings.
    pub(crate) fn is_valid_json_value(value: &Value) -> bool {
        let Some(obj) = value.as_object() else {
            return false;
        };
        for (k, v) in obj {
            match k.as_str() {
                "experimental" | "extensions" if !is_optional_map_of_json_objects(v) => {
                    return false;
                }
                "roots" if !is_optional_roots_capability(v) => {
                    return false;
                }
                "sampling" if !is_optional_sampling_capability(v) => {
                    return false;
                }
                "elicitation" if !is_optional_elicitation_capability(v) => {
                    return false;
                }
                _ => {}
            }
        }
        true
    }
}

#[inline]
fn is_optional_map_of_json_objects(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Object(map) => map.values().all(Value::is_object),
        _ => false,
    }
}

#[inline]
fn is_optional_roots_capability(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Object(map) => {
            matches!(
                map.get("listChanged"),
                None | Some(Value::Null | Value::Bool(_))
            )
        }
        _ => false,
    }
}

#[inline]
fn is_optional_sampling_capability(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Object(map) => {
            map.get("tools")
                .is_none_or(|t| matches!(t, Value::Null) || t.is_object())
                && map
                    .get("context")
                    .is_none_or(|c| matches!(c, Value::Null) || c.is_object())
        }
        _ => false,
    }
}

#[inline]
fn is_optional_elicitation_capability(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Object(map) => {
            let form_ok = match map.get("form") {
                None | Some(Value::Null) => true,
                Some(Value::Object(form)) => matches!(
                    form.get("schemaValidation"),
                    None | Some(Value::Null | Value::Bool(_))
                ),
                Some(_) => false,
            };
            let url_ok = match map.get("url") {
                None | Some(Value::Null) => true,
                Some(Value::Object(_)) => true,
                Some(_) => false,
            };
            form_ok && url_ok
        }
        _ => false,
    }
}

///
/// ## Builder
/// ```rust
/// # use rmcp::model::ServerCapabilities;
/// let cap = ServerCapabilities::builder()
///     .enable_experimental()
///     .enable_prompts()
///     .enable_resources()
///     .enable_tools()
///     .enable_tool_list_changed()
///     .build();
/// ```
#[derive(Debug, Clone, PartialEq, Default)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schemars", schemars(rename_all = "camelCase"))]
#[non_exhaustive]
pub struct ServerCapabilities {
    pub experimental: Option<ExperimentalCapabilities>,
    /// Optional MCP extensions that the server supports (SEP-1724).
    /// Keys are extension identifiers (e.g., `"io.modelcontextprotocol/apps"`),
    /// values are per-extension settings objects. An empty object indicates
    /// support with no settings.
    pub extensions: Option<ExtensionCapabilities>,
    /// Capability for server log message notifications (deprecated by SEP-2577).
    pub logging: Option<JsonObject>,
    pub completions: Option<JsonObject>,
    pub prompts: Option<PromptsCapability>,
    pub resources: Option<ResourcesCapability>,
    pub tools: Option<ToolsCapability>,
    /// Capabilities not modeled above, such as `events`. The schema leaves the set
    /// open, so they are kept as-is and survive a deserialize/serialize round trip.
    #[cfg_attr(feature = "schemars", schemars(flatten))]
    pub extra: JsonObject,
}

impl Serialize for ServerCapabilities {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let len = usize::from(self.experimental.is_some())
            + usize::from(self.extensions.is_some())
            + usize::from(self.logging.is_some())
            + usize::from(self.completions.is_some())
            + usize::from(self.prompts.is_some())
            + usize::from(self.resources.is_some())
            + usize::from(self.tools.is_some())
            + self.extra.len();
        let mut map = serializer.serialize_map(Some(len))?;
        if let Some(experimental) = &self.experimental {
            map.serialize_entry("experimental", experimental)?;
        }
        if let Some(extensions) = &self.extensions {
            map.serialize_entry("extensions", extensions)?;
        }
        if let Some(logging) = &self.logging {
            map.serialize_entry("logging", logging)?;
        }
        if let Some(completions) = &self.completions {
            map.serialize_entry("completions", completions)?;
        }
        if let Some(prompts) = &self.prompts {
            map.serialize_entry("prompts", prompts)?;
        }
        if let Some(resources) = &self.resources {
            map.serialize_entry("resources", resources)?;
        }
        if let Some(tools) = &self.tools {
            map.serialize_entry("tools", tools)?;
        }
        for (k, v) in &self.extra {
            map.serialize_entry(k, v)?;
        }
        map.end()
    }
}

mod server_capabilities_serde {
    use super::*;

    enum Field {
        Experimental,
        Extensions,
        Logging,
        Completions,
        Prompts,
        Resources,
        Tools,
        Other(String),
    }

    impl<'de> Deserialize<'de> for Field {
        fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
        where
            D: Deserializer<'de>,
        {
            struct FieldVisitor;

            impl Visitor<'_> for FieldVisitor {
                type Value = Field;

                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("a server capability field name")
                }

                #[inline]
                fn visit_str<E>(self, value: &str) -> Result<Field, E> {
                    Ok(match value {
                        "experimental" => Field::Experimental,
                        "extensions" => Field::Extensions,
                        "logging" => Field::Logging,
                        "completions" => Field::Completions,
                        "prompts" => Field::Prompts,
                        "resources" => Field::Resources,
                        "tools" => Field::Tools,
                        _ => Field::Other(value.to_owned()),
                    })
                }

                #[inline]
                fn visit_string<E>(self, value: String) -> Result<Field, E> {
                    Ok(match value.as_str() {
                        "experimental" => Field::Experimental,
                        "extensions" => Field::Extensions,
                        "logging" => Field::Logging,
                        "completions" => Field::Completions,
                        "prompts" => Field::Prompts,
                        "resources" => Field::Resources,
                        "tools" => Field::Tools,
                        _ => Field::Other(value),
                    })
                }
            }

            deserializer.deserialize_identifier(FieldVisitor)
        }
    }

    pub(super) struct ServerCapabilitiesVisitor;

    impl<'de> Visitor<'de> for ServerCapabilitiesVisitor {
        type Value = ServerCapabilities;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("struct ServerCapabilities")
        }

        #[inline]
        fn visit_map<A>(self, mut map: A) -> Result<ServerCapabilities, A::Error>
        where
            A: MapAccess<'de>,
        {
            let mut experimental: Option<ExperimentalCapabilities> = None;
            let mut extensions: Option<ExtensionCapabilities> = None;
            let mut logging: Option<JsonObject> = None;
            let mut completions: Option<JsonObject> = None;
            let mut prompts: Option<PromptsCapability> = None;
            let mut resources: Option<ResourcesCapability> = None;
            let mut tools: Option<ToolsCapability> = None;
            let mut extra = JsonObject::new();

            while let Some(key) = map.next_key::<Field>()? {
                match key {
                    Field::Experimental => {
                        if experimental.is_some() {
                            return Err(serde::de::Error::duplicate_field("experimental"));
                        }
                        experimental = map.next_value()?;
                    }
                    Field::Extensions => {
                        if extensions.is_some() {
                            return Err(serde::de::Error::duplicate_field("extensions"));
                        }
                        extensions = map.next_value()?;
                    }
                    Field::Logging => {
                        if logging.is_some() {
                            return Err(serde::de::Error::duplicate_field("logging"));
                        }
                        logging = map.next_value()?;
                    }
                    Field::Completions => {
                        if completions.is_some() {
                            return Err(serde::de::Error::duplicate_field("completions"));
                        }
                        completions = map.next_value()?;
                    }
                    Field::Prompts => {
                        if prompts.is_some() {
                            return Err(serde::de::Error::duplicate_field("prompts"));
                        }
                        prompts = map.next_value()?;
                    }
                    Field::Resources => {
                        if resources.is_some() {
                            return Err(serde::de::Error::duplicate_field("resources"));
                        }
                        resources = map.next_value()?;
                    }
                    Field::Tools => {
                        if tools.is_some() {
                            return Err(serde::de::Error::duplicate_field("tools"));
                        }
                        tools = map.next_value()?;
                    }
                    Field::Other(k) => {
                        extra.insert(k, map.next_value()?);
                    }
                }
            }

            Ok(ServerCapabilities {
                experimental,
                extensions,
                logging,
                completions,
                prompts,
                resources,
                tools,
                extra,
            })
        }
    }
}

impl<'de> Deserialize<'de> for ServerCapabilities {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_map(server_capabilities_serde::ServerCapabilitiesVisitor)
    }
}

impl ServerCapabilities {
    /// Returns `true` if the `io.modelcontextprotocol/tasks` extension
    /// (SEP-2663) is declared in [`Self::extensions`].
    pub fn supports_tasks(&self) -> bool {
        self.extensions
            .as_ref()
            .is_some_and(|e| e.contains_key(super::TASKS_EXTENSION_ID))
    }

    /// The settings of the skills extension (SEP-2640), if declared.
    ///
    /// Settings that do not parse count as declared with the defaults.
    pub fn skills(&self) -> Option<SkillsCapability> {
        let settings = self.extensions.as_ref()?.get(super::SKILLS_EXTENSION_ID)?;
        Some(SkillsCapability::deserialize(settings).unwrap_or_default())
    }

    /// Returns `true` if the skills extension (SEP-2640) is declared.
    pub fn supports_skills(&self) -> bool {
        self.extensions
            .as_ref()
            .is_some_and(|e| e.contains_key(super::SKILLS_EXTENSION_ID))
    }

    /// Returns `true` if the server serves `resources/directory/read`.
    pub fn supports_directory_read(&self) -> bool {
        let Some(settings) = self
            .extensions
            .as_ref()
            .and_then(|e| e.get(super::SKILLS_EXTENSION_ID))
        else {
            return false;
        };
        settings
            .get("directoryRead")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }
}

#[cfg(any(feature = "server", feature = "macros"))]
macro_rules! builder {
    ($Target: ident {$($(#[$fa:meta])* $f: ident: $T: ty),* $(,)?}) => {
        paste! {
            #[derive(Default, Clone, Copy, Debug)]
            #[expect(clippy::exhaustive_structs, reason = "intentionally exhaustive")]
            pub struct [<$Target BuilderState>]<
                $(const [<$f:upper>]: bool = false,)*
            >;
            #[derive(Debug, Default)]
            #[expect(clippy::exhaustive_structs, reason = "intentionally exhaustive")]
            pub struct [<$Target Builder>]<S = [<$Target BuilderState>]> {
                $(pub $f: Option<$T>,)*
                pub state: PhantomData<S>
            }
            impl $Target {
                #[doc = "Create a new [`" $Target "`] builder."]
                pub fn builder() -> [<$Target Builder>] {
                    <[<$Target Builder>]>::default()
                }
            }
            impl<S> [<$Target Builder>]<S> {
                pub fn build(self) -> $Target {
                    $Target {
                        $( $f: self.$f, )*
                        extra: JsonObject::default(),
                    }
                }
            }
            impl<S> From<[<$Target Builder>]<S>> for $Target {
                fn from(builder: [<$Target Builder>]<S>) -> Self {
                    builder.build()
                }
            }
        }
        builder!($Target @toggle $($(#[$fa])* $f: $T,)*);

    };
    ($Target: ident @toggle $(#[$fa0:meta])* $f0: ident: $T0: ty, $($(#[$fa:meta])* $f: ident: $T: ty,)*) => {
        builder!($Target @toggle [][$(#[$fa0])* $f0: $T0][$($(#[$fa])* $f: $T,)*]);
    };
    ($Target: ident @toggle [$($ff: ident: $Tf: ty,)*][$(#[$fna:meta])* $fn: ident: $TN: ty][$(#[$fn1a:meta])* $fn_1: ident: $Tn_1: ty, $($(#[$fta:meta])* $ft: ident: $Tt: ty,)*]) => {
        builder!($Target @impl_toggle [$($ff: $Tf,)*][$(#[$fna])* $fn: $TN][$fn_1: $Tn_1, $($ft:$Tt,)*]);
        builder!($Target @toggle [$($ff: $Tf,)* $fn: $TN,][$(#[$fn1a])* $fn_1: $Tn_1][$($(#[$fta])* $ft: $Tt,)*]);
    };
    ($Target: ident @toggle [$($ff: ident: $Tf: ty,)*][$(#[$fna:meta])* $fn: ident: $TN: ty][]) => {
        builder!($Target @impl_toggle [$($ff: $Tf,)*][$(#[$fna])* $fn: $TN][]);
    };
    ($Target: ident @impl_toggle [$($ff: ident: $Tf: ty,)*][$(#[$fna:meta])* $fn: ident: $TN: ty][$($ft: ident: $Tt: ty,)*]) => {
        paste! {
            impl<
                $(const [<$ff:upper>]: bool,)*
                $(const [<$ft:upper>]: bool,)*
            > [<$Target Builder>]<[<$Target BuilderState>]<
                $([<$ff:upper>],)*
                false,
                $([<$ft:upper>],)*
            >> {
                $(#[$fna])*
                pub fn [<enable_ $fn>](self) -> [<$Target Builder>]<[<$Target BuilderState>]<
                    $([<$ff:upper>],)*
                    true,
                    $([<$ft:upper>],)*
                >> {
                    [<$Target Builder>] {
                        $( $ff: self.$ff, )*
                        $fn: Some($TN::default()),
                        $( $ft: self.$ft, )*
                        state: PhantomData
                    }
                }
                $(#[$fna])*
                pub fn [<enable_ $fn _with>](self, $fn: $TN) -> [<$Target Builder>]<[<$Target BuilderState>]<
                    $([<$ff:upper>],)*
                    true,
                    $([<$ft:upper>],)*
                >> {
                    [<$Target Builder>] {
                        $( $ff: self.$ff, )*
                        $fn: Some($fn),
                        $( $ft: self.$ft, )*
                        state: PhantomData
                    }
                }
            }
            // do we really need to disable some thing in builder?
            // impl<
            //     $(const [<$ff:upper>]: bool,)*
            //     $(const [<$ft:upper>]: bool,)*
            // > [<$Target Builder>]<[<$Target BuilderState>]<
            //     $([<$ff:upper>],)*
            //     true,
            //     $([<$ft:upper>],)*
            // >> {
            //     pub fn [<disable_ $fn>](self) -> [<$Target Builder>]<[<$Target BuilderState>]<
            //         $([<$ff:upper>],)*
            //         false,
            //         $([<$ft:upper>],)*
            //     >> {
            //         [<$Target Builder>] {
            //             $( $ff: self.$ff, )*
            //             $fn: None,
            //             $( $ft: self.$ft, )*
            //             state: PhantomData
            //         }
            //     }
            // }
        }
    }
}

#[cfg(any(feature = "server", feature = "macros"))]
builder! {
    ServerCapabilities {
        experimental: ExperimentalCapabilities,
        extensions: ExtensionCapabilities,
        #[deprecated(
            since = "1.8.0",
            note = "Logging is deprecated by SEP-2577 and will be removed in a future release. See https://github.com/modelcontextprotocol/modelcontextprotocol/pull/2577"
        )]
        logging: JsonObject,
        completions: JsonObject,
        prompts: PromptsCapability,
        resources: ResourcesCapability,
        tools: ToolsCapability,
    }
}

#[cfg(any(feature = "server", feature = "macros"))]
impl<const E: bool, const EXT: bool, const L: bool, const C: bool, const P: bool, const R: bool>
    ServerCapabilitiesBuilder<ServerCapabilitiesBuilderState<E, EXT, L, C, P, R, true>>
{
    pub fn enable_tool_list_changed(mut self) -> Self {
        if let Some(c) = self.tools.as_mut() {
            c.list_changed = Some(true);
        }
        self
    }
}

#[cfg(any(feature = "server", feature = "macros"))]
impl<const E: bool, const EXT: bool, const L: bool, const C: bool, const R: bool, const T: bool>
    ServerCapabilitiesBuilder<ServerCapabilitiesBuilderState<E, EXT, L, C, true, R, T>>
{
    pub fn enable_prompts_list_changed(mut self) -> Self {
        if let Some(c) = self.prompts.as_mut() {
            c.list_changed = Some(true);
        }
        self
    }
}

#[cfg(any(feature = "server", feature = "macros"))]
impl<const E: bool, const EXT: bool, const L: bool, const C: bool, const P: bool, const T: bool>
    ServerCapabilitiesBuilder<ServerCapabilitiesBuilderState<E, EXT, L, C, P, true, T>>
{
    pub fn enable_resources_list_changed(mut self) -> Self {
        if let Some(c) = self.resources.as_mut() {
            c.list_changed = Some(true);
        }
        self
    }

    pub fn enable_resources_subscribe(mut self) -> Self {
        if let Some(c) = self.resources.as_mut() {
            c.subscribe = Some(true);
        }
        self
    }
}

#[cfg(any(feature = "server", feature = "macros"))]
impl<S> ServerCapabilitiesBuilder<S> {
    /// Declare support for the `io.modelcontextprotocol/tasks` extension
    /// (SEP-2663) in the `extensions` capability map.
    pub fn enable_tasks(mut self) -> Self {
        self.extensions
            .get_or_insert_with(ExtensionCapabilities::new)
            .insert(super::TASKS_EXTENSION_ID.to_string(), JsonObject::new());
        self
    }

    /// Declare the skills extension (SEP-2640) without directory reads.
    ///
    /// Skills ride on resources: the server must also enable `resources` and
    /// serve the skill files through `resources/read`.
    pub fn enable_skills(self) -> Self {
        self.enable_skills_with(SkillsCapability::new())
    }

    /// Declare the skills extension (SEP-2640) with `resources/directory/read`.
    pub fn enable_skills_with_directory_read(self) -> Self {
        self.enable_skills_with(SkillsCapability::new().with_directory_read())
    }

    fn enable_skills_with(mut self, skills: SkillsCapability) -> Self {
        let Ok(Value::Object(settings)) = serde_json::to_value(skills) else {
            unreachable!("SkillsCapability serializes to an object")
        };
        self.extensions
            .get_or_insert_with(ExtensionCapabilities::new)
            .insert(super::SKILLS_EXTENSION_ID.to_string(), settings);
        self
    }
}

#[cfg(any(feature = "server", feature = "macros"))]
builder! {
    ClientCapabilities{
        experimental: ExperimentalCapabilities,
        extensions: ExtensionCapabilities,
        #[deprecated(
            since = "1.8.0",
            note = "Roots is deprecated by SEP-2577 and will be removed in a future release. See https://github.com/modelcontextprotocol/modelcontextprotocol/pull/2577"
        )]
        roots: RootsCapabilities,
        #[deprecated(
            since = "1.8.0",
            note = "Sampling is deprecated by SEP-2577 and will be removed in a future release. See https://github.com/modelcontextprotocol/modelcontextprotocol/pull/2577"
        )]
        sampling: SamplingCapability,
        elicitation: ElicitationCapability,
    }
}

#[cfg(any(feature = "server", feature = "macros"))]
impl<S> ClientCapabilitiesBuilder<S> {
    /// Declare support for the `io.modelcontextprotocol/tasks` extension
    /// (SEP-2663) in the `extensions` capability map.
    pub fn enable_tasks(mut self) -> Self {
        self.extensions
            .get_or_insert_with(ExtensionCapabilities::new)
            .insert(super::TASKS_EXTENSION_ID.to_string(), JsonObject::new());
        self
    }
}

#[cfg(any(feature = "server", feature = "macros"))]
impl<const E: bool, const EXT: bool, const S: bool, const EL: bool>
    ClientCapabilitiesBuilder<ClientCapabilitiesBuilderState<E, EXT, true, S, EL>>
{
    #[deprecated(
        since = "1.8.0",
        note = "Roots is deprecated by SEP-2577 and will be removed in a future release. See https://github.com/modelcontextprotocol/modelcontextprotocol/pull/2577"
    )]
    pub fn enable_roots_list_changed(mut self) -> Self {
        if let Some(c) = self.roots.as_mut() {
            c.list_changed = Some(true);
        }
        self
    }
}

#[cfg(any(feature = "server", feature = "macros"))]
impl<const E: bool, const EXT: bool, const R: bool, const EL: bool>
    ClientCapabilitiesBuilder<ClientCapabilitiesBuilderState<E, EXT, R, true, EL>>
{
    /// Enable tool calling in sampling requests
    #[deprecated(
        since = "1.8.0",
        note = "Sampling is deprecated by SEP-2577 and will be removed in a future release. See https://github.com/modelcontextprotocol/modelcontextprotocol/pull/2577"
    )]
    pub fn enable_sampling_tools(mut self) -> Self {
        if let Some(c) = self.sampling.as_mut() {
            c.tools = Some(JsonObject::default());
        }
        self
    }

    /// Enable context inclusion in sampling (soft-deprecated)
    #[deprecated(
        since = "1.8.0",
        note = "Sampling is deprecated by SEP-2577 and will be removed in a future release. See https://github.com/modelcontextprotocol/modelcontextprotocol/pull/2577"
    )]
    pub fn enable_sampling_context(mut self) -> Self {
        if let Some(c) = self.sampling.as_mut() {
            c.context = Some(JsonObject::default());
        }
        self
    }
}

#[cfg(all(feature = "elicitation", any(feature = "server", feature = "macros")))]
impl<const E: bool, const EXT: bool, const R: bool, const S: bool>
    ClientCapabilitiesBuilder<ClientCapabilitiesBuilderState<E, EXT, R, S, true>>
{
    /// Enable JSON Schema validation for elicitation responses in form mode.
    /// When enabled, the client will validate user input against the requested_schema
    /// before sending responses back to the server.
    pub fn enable_elicitation_schema_validation(mut self) -> Self {
        if let Some(c) = self.elicitation.as_mut() {
            c.form = Some(FormElicitationCapability {
                schema_validation: Some(true),
            });
        }
        self
    }
}

#[cfg(test)]
#[cfg(any(feature = "server", feature = "macros"))]
mod test {
    use super::*;
    #[test]
    #[allow(deprecated)]
    fn test_builder() {
        let builder = <ServerCapabilitiesBuilder>::default()
            .enable_logging()
            .enable_experimental()
            .enable_prompts()
            .enable_resources()
            .enable_tools()
            .enable_tool_list_changed();
        assert_eq!(builder.logging, Some(JsonObject::default()));
        assert_eq!(builder.prompts, Some(PromptsCapability::default()));
        assert_eq!(builder.resources, Some(ResourcesCapability::default()));
        assert_eq!(
            builder.tools,
            Some(ToolsCapability {
                list_changed: Some(true),
            })
        );
        assert_eq!(
            builder.experimental,
            Some(ExperimentalCapabilities::default())
        );
        let client_builder = <ClientCapabilitiesBuilder>::default()
            .enable_experimental()
            .enable_roots()
            .enable_roots_list_changed()
            .enable_sampling();
        assert_eq!(
            client_builder.experimental,
            Some(ExperimentalCapabilities::default())
        );
        assert_eq!(
            client_builder.roots,
            Some(RootsCapabilities {
                list_changed: Some(true),
            })
        );
    }

    #[test]
    fn test_tasks_extension_capability() {
        // SEP-2663: tasks are declared via the extensions map.
        let capabilities = ClientCapabilities::builder().enable_tasks().build();
        assert!(capabilities.supports_tasks());
        let json = serde_json::to_value(&capabilities).unwrap();
        assert_eq!(
            json["extensions"][crate::model::TASKS_EXTENSION_ID],
            serde_json::json!({})
        );

        let server = ServerCapabilities::builder().enable_tasks().build();
        assert!(server.supports_tasks());
        let json = serde_json::to_value(&server).unwrap();
        assert_eq!(
            json["extensions"][crate::model::TASKS_EXTENSION_ID],
            serde_json::json!({})
        );
    }

    #[test]
    fn enable_skills_declares_the_extension_with_empty_settings() {
        let server = ServerCapabilities::builder().enable_skills().build();
        let json = serde_json::to_value(&server).unwrap();
        assert_eq!(
            json["extensions"][crate::model::SKILLS_EXTENSION_ID],
            serde_json::json!({})
        );
    }

    #[test]
    fn enable_skills_with_directory_read_declares_the_setting() {
        let server = ServerCapabilities::builder()
            .enable_skills_with_directory_read()
            .build();
        let json = serde_json::to_value(&server).unwrap();
        assert_eq!(
            json["extensions"][crate::model::SKILLS_EXTENSION_ID],
            serde_json::json!({ "directoryRead": true })
        );
    }

    #[test]
    fn supports_skills_is_false_without_the_extension() {
        assert!(
            !ServerCapabilities::builder()
                .enable_tasks()
                .build()
                .supports_skills()
        );
    }

    #[test]
    fn supports_directory_read_is_false_for_plain_skills() {
        let server = ServerCapabilities::builder().enable_skills().build();
        assert!(server.supports_skills() && !server.supports_directory_read());
    }

    #[test]
    fn skills_reads_directory_read_from_the_wire() {
        let json = serde_json::json!({
            "extensions": { crate::model::SKILLS_EXTENSION_ID: { "directoryRead": true } }
        });
        let server: ServerCapabilities = serde_json::from_value(json).unwrap();
        assert!(server.supports_directory_read());
    }

    #[test]
    fn skills_treats_malformed_settings_as_declared_with_defaults() {
        let json = serde_json::json!({
            "extensions": { crate::model::SKILLS_EXTENSION_ID: { "directoryRead": "yes" } }
        });
        let server: ServerCapabilities = serde_json::from_value(json).unwrap();
        assert_eq!(server.skills(), Some(SkillsCapability::new()));
    }

    #[test]
    fn server_capabilities_keep_unknown_fields() {
        let json = serde_json::json!({ "tools": {}, "events": { "subscribe": true } });
        let server: ServerCapabilities = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(
            server.extra["events"],
            serde_json::json!({ "subscribe": true })
        );
        assert_eq!(serde_json::to_value(&server).unwrap(), json);
    }

    #[test]
    fn client_capabilities_keep_unknown_fields() {
        let json = serde_json::json!({ "roots": {}, "custom": { "level": 2 } });
        let client: ClientCapabilities = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(serde_json::to_value(&client).unwrap(), json);
    }

    #[test]
    fn built_capabilities_serialize_without_extra_fields() {
        let server = ServerCapabilities::builder().enable_tools().build();
        assert_eq!(
            serde_json::to_value(&server).unwrap(),
            serde_json::json!({ "tools": {} })
        );
    }

    #[test]
    #[allow(deprecated)]
    fn test_client_extensions_capability() {
        // Test building ClientCapabilities with extensions (MCP Apps support)
        let mut extensions = ExtensionCapabilities::new();
        extensions.insert(
            "io.modelcontextprotocol/ui".to_string(),
            serde_json::from_value(serde_json::json!({
                "mimeTypes": ["text/html;profile=mcp-app"]
            }))
            .unwrap(),
        );

        let capabilities = ClientCapabilities::builder()
            .enable_extensions_with(extensions)
            .enable_sampling()
            .build();

        // Verify serialization matches MCP Apps spec format
        let json = serde_json::to_value(&capabilities).unwrap();
        assert_eq!(
            json["extensions"]["io.modelcontextprotocol/ui"]["mimeTypes"],
            serde_json::json!(["text/html;profile=mcp-app"])
        );
        assert!(json["sampling"].is_object());
    }

    #[test]
    fn test_server_extensions_capability() {
        // Test building ServerCapabilities with extensions
        let mut extensions = ExtensionCapabilities::new();
        extensions.insert(
            "io.modelcontextprotocol/apps".to_string(),
            serde_json::from_value(serde_json::json!({})).unwrap(),
        );

        let capabilities = ServerCapabilities::builder()
            .enable_extensions_with(extensions)
            .enable_tools()
            .build();

        // Verify serialization
        let json = serde_json::to_value(&capabilities).unwrap();
        assert!(json["extensions"]["io.modelcontextprotocol/apps"].is_object());
        assert!(json["tools"].is_object());
    }

    #[test]
    fn test_extensions_deserialization() {
        // Test deserializing capabilities with extensions from JSON
        let json = serde_json::json!({
            "extensions": {
                "io.modelcontextprotocol/ui": {
                    "mimeTypes": ["text/html;profile=mcp-app"]
                }
            },
            "sampling": {}
        });

        let capabilities: ClientCapabilities = serde_json::from_value(json).unwrap();
        assert!(capabilities.extensions.is_some());
        let extensions = capabilities.extensions.unwrap();
        assert!(extensions.contains_key("io.modelcontextprotocol/ui"));
        let ui_ext = extensions.get("io.modelcontextprotocol/ui").unwrap();
        assert!(ui_ext.contains_key("mimeTypes"));
    }

    #[test]
    fn test_extensions_empty_settings() {
        // Test that empty extension settings work (indicates support with no settings)
        let mut extensions = ExtensionCapabilities::new();
        extensions.insert(
            "io.modelcontextprotocol/oauth-client-credentials".to_string(),
            JsonObject::new(),
        );

        let capabilities = ClientCapabilities::builder()
            .enable_extensions_with(extensions)
            .build();

        let json = serde_json::to_value(&capabilities).unwrap();
        assert_eq!(
            json["extensions"]["io.modelcontextprotocol/oauth-client-credentials"],
            serde_json::json!({})
        );
    }

    #[test]
    fn client_and_server_capabilities_serde_edge_cases() {
        // Null known fields decode as None and are omitted on serialize, not moved to extra.
        let json = serde_json::json!({
            "experimental": null,
            "extensions": null,
            "roots": null,
            "sampling": null,
            "elicitation": null,
            "x-custom": { "nested": [1, 2, 3] }
        });
        let client: ClientCapabilities = serde_json::from_value(json.clone()).unwrap();
        assert!(client.experimental.is_none());
        assert!(client.extensions.is_none());
        assert!(client.roots.is_none());
        assert!(client.sampling.is_none());
        assert!(client.elicitation.is_none());
        assert_eq!(client.extra.len(), 1);
        assert_eq!(
            serde_json::to_value(&client).unwrap(),
            serde_json::json!({ "x-custom": { "nested": [1, 2, 3] } })
        );

        // Duplicate known fields are rejected, while duplicate unknown fields keep the last.
        assert!(serde_json::from_str::<ClientCapabilities>(r#"{"roots":{},"roots":{}}"#).is_err());
        assert!(serde_json::from_str::<ServerCapabilities>(r#"{"tools":{},"tools":{}}"#).is_err());
        let dup_extra: ClientCapabilities = serde_json::from_str(r#"{"x-a":1,"x-a":2}"#).unwrap();
        assert_eq!(dup_extra.extra["x-a"], serde_json::json!(2));

        // Invalid known field types fail deserialization rather than falling into extra.
        assert!(serde_json::from_str::<ClientCapabilities>(r#"{"roots":123}"#).is_err());
        assert!(serde_json::from_str::<ServerCapabilities>(r#"{"prompts":"bad"}"#).is_err());
    }

    #[test]
    fn client_capabilities_is_valid_json_value_matches_deserialize() {
        let cases = [
            serde_json::json!({}),
            serde_json::json!({ "roots": { "listChanged": true } }),
            serde_json::json!({ "roots": null }),
            serde_json::json!({ "roots": { "listChanged": null } }),
            serde_json::json!({ "roots": { "listChanged": "bad" } }),
            serde_json::json!({ "roots": 123 }),
            serde_json::json!({ "experimental": { "a": {} } }),
            serde_json::json!({ "experimental": { "a": 123 } }),
            serde_json::json!({ "extensions": { "io.example/ext": { "k": 1 } } }),
            serde_json::json!({ "extensions": { "io.example/ext": true } }),
            serde_json::json!({ "sampling": { "tools": {}, "context": {} } }),
            serde_json::json!({ "sampling": { "tools": 1 } }),
            serde_json::json!({ "sampling": { "context": [] } }),
            serde_json::json!({ "elicitation": { "form": { "schemaValidation": true }, "url": {} } }),
            serde_json::json!({ "elicitation": { "form": { "schemaValidation": "yes" } } }),
            serde_json::json!({ "elicitation": { "url": 42 } }),
            serde_json::json!({ "unknown": [1, "two", { "three": 3 }] }),
            serde_json::json!("not-an-object"),
            serde_json::json!(null),
            serde_json::json!([1, 2, 3]),
        ];

        for case in cases {
            let expected = ClientCapabilities::deserialize(&case).is_ok();
            assert_eq!(
                ClientCapabilities::is_valid_json_value(&case),
                expected,
                "validity mismatch for {case}"
            );
        }
    }

    #[cfg(feature = "schemars")]
    #[test]
    fn capabilities_json_schemas_preserve_expected_shape() {
        let client_schema =
            serde_json::to_value(schemars::schema_for!(ClientCapabilities)).unwrap();
        assert_eq!(
            client_schema["additionalProperties"],
            serde_json::json!(true)
        );
        assert!(client_schema["properties"]["roots"].is_object());
        assert!(client_schema["properties"]["elicitation"].is_object());

        let server_schema =
            serde_json::to_value(schemars::schema_for!(ServerCapabilities)).unwrap();
        assert_eq!(
            server_schema["additionalProperties"],
            serde_json::json!(true)
        );
        assert!(server_schema["properties"]["tools"].is_object());
        assert!(server_schema["properties"]["resources"].is_object());
    }
}
