//! The tool registry: every tool as data (name, title, description, toolset, effect, scopes, budget) plus
//! a typed handler, with the JSON Schemas of its input and output generated from the Rust types.
//!
//! The server lists and calls tools only through a [`Registry`]; filters (scopes, toolsets) decide per
//! request which of them exist ([`crate::ToolFilter`]). A tool is registered with [`Registry::add`]:
//!
//! ```ignore
//! pub const GET_USER: ToolSpec = ToolSpec {
//!     name: "get_user",
//!     title: "Get a user",
//!     description: "Get one user's profile by name or id. ...",
//!     toolset: "users",
//!     effect: Effect::Read,
//!     open_world: false,
//!     scopes: &[READ_USER, READ_ADMIN],
//!     budget: Budget::DEFAULT,
//! };
//!
//! registry.add(GET_USER, |call: ToolCall, input: GetUserInput| async move {
//!     let user = users::get_user(call.ctx(), call.actor(), input.user.into()).await?;
//!     Ok(UserOutput::from(user))
//! });
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};

use cove_core::Scope;
use rmcp::handler::server::tool::{schema_for_input, schema_for_output};
use rmcp::model::{JsonObject, Tool, ToolAnnotations};
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::ToolOutput;

/// A group of tools a client can switch on and off as a whole (docs/concept/03-mcp.md, "Toolsets").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Toolset {
    /// The name: `snake_case` or `kebab-case` words (`users`, `code-write`).
    pub name: &'static str,
    /// A short human-readable title.
    pub title: &'static str,
    /// What the tools of the set are for, one or two sentences for a model choosing toolsets.
    pub description: &'static str,
}

/// What calling a tool does to the forge. It decides the annotations a client sees and which tokens may
/// see the tool (a read-only token never sees a tool that mutates).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Reads only.
    Read,
    /// Creates or changes something without destroying anything (create, update, comment).
    Write {
        /// Whether calling it again with the same arguments changes nothing more.
        idempotent: bool,
    },
    /// May destroy or overwrite something (delete, force-update, revoke). Such tools take a `confirm`
    /// argument naming their target (docs/mcp/design.md).
    Destructive {
        /// Whether calling it again with the same arguments changes nothing more.
        idempotent: bool,
    },
}

impl Effect {
    /// Whether calling the tool changes state.
    pub fn mutates(self) -> bool {
        !matches!(self, Effect::Read)
    }

    /// The annotations of the effect (MCP's hints).
    fn annotations(self, title: &str, open_world: bool) -> ToolAnnotations {
        let annotations = ToolAnnotations::with_title(title).open_world(open_world);
        match self {
            Effect::Read => annotations.read_only(true),
            Effect::Write { idempotent } => annotations
                .read_only(false)
                .destructive(false)
                .idempotent(idempotent),
            Effect::Destructive { idempotent } => annotations
                .read_only(false)
                .destructive(true)
                .idempotent(idempotent),
        }
    }
}

/// The output budget of a tool: the most bytes its structured result may have. Lists cut their pages to
/// fit ([`ToolCall::page`]), long texts are cut with a marker ([`crate::Untrusted::bounded`]); a
/// result over the budget is refused with `result_too_large`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Budget(pub usize);

impl Budget {
    /// 24 KiB, about 6,000 tokens: the default for every tool.
    pub const DEFAULT: Budget = Budget(24 * 1024);

    /// The budget in bytes.
    pub fn bytes(self) -> usize {
        self.0
    }
}

/// Everything the server needs to know about a tool besides its handler: data, so filters and the
/// generated reference read it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ToolSpec {
    /// The name: `snake_case`, verb first (`list_users`, `get_user`, `create_repository`).
    pub name: &'static str,
    /// A short human-readable title (`List users`).
    pub title: &'static str,
    /// For the model: what the tool does, when to use it (and when not), what it returns. Short.
    pub description: &'static str,
    /// The name of the toolset the tool belongs to.
    pub toolset: &'static str,
    /// What calling it does.
    pub effect: Effect,
    /// Whether the tool reaches outside the forge (fetches a URL, delivers a webhook).
    pub open_world: bool,
    /// The token scopes of which at least one is needed for the tool to exist for a connection; empty
    /// when no scope is needed. Only a filter of the tool list: the services still decide every call.
    pub scopes: &'static [Scope],
    /// The output budget.
    pub budget: Budget,
}

/// The longest tool name MCP clients accept everywhere.
const NAME_MAX_LEN: usize = 64;

/// A boxed, sendable future (tool handlers, authenticators).
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A successful result in its two forms.
#[derive(Debug)]
pub(crate) struct Rendered {
    pub(crate) structured: Value,
    pub(crate) text: String,
    pub(crate) links: Vec<crate::output::ResourceLink>,
}

/// A type-erased handler: arguments as JSON in, rendered output out.
trait Handler: Send + Sync {
    fn call(&self, call: ToolCall, arguments: JsonObject) -> BoxFuture<'static, Result<Rendered, ToolError>>;
}

struct FnHandler<I, O, F> {
    f: F,
    types: PhantomData<fn(I) -> O>,
}

impl<I, O, F, Fut> Handler for FnHandler<I, O, F>
where
    I: DeserializeOwned + Send + 'static,
    O: ToolOutput,
    F: Fn(ToolCall, I) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<O, ToolError>> + Send + 'static,
{
    fn call(&self, call: ToolCall, arguments: JsonObject) -> BoxFuture<'static, Result<Rendered, ToolError>> {
        let input = match serde_json::from_value::<I>(Value::Object(arguments)) {
            Ok(input) => input,
            Err(error) => return Box::pin(std::future::ready(Err(ToolError::arguments(&error)))),
        };
        let future = (self.f)(call, input);
        Box::pin(async move {
            let output = future.await?;
            let mut structured = serde_json::to_value(&output).map_err(|error| {
                tracing::error!(%error, "a tool output does not serialize");
                ToolError::internal()
            })?;
            // Absent means none: results never hold `null` members (the schemas say so, see `portable`).
            strip_nulls(&mut structured);
            Ok(Rendered {
                text: output.text(&structured),
                links: output.links(),
                structured,
            })
        })
    }
}

/// A tool in the registry: its spec, its MCP definition and its handler.
#[derive(Clone)]
pub struct RegisteredTool {
    spec: ToolSpec,
    /// The MCP definition with its JSON Schemas, built on first use: generating the schemas of every tool
    /// at start cost about 25 ms and 25 MiB of resident memory (docs/perf/README.md).
    definition: Arc<LazyDefinition>,
    handler: Arc<dyn Handler>,
}

/// The definition of a tool, built from its input and output types the first time it is needed.
struct LazyDefinition {
    build: fn(&ToolSpec) -> Built,
    built: OnceLock<Built>,
}

/// What the schemas of a tool give: its definition and the input fields it declares secret.
struct Built {
    tool: Tool,
    secret_fields: Vec<String>,
}

impl LazyDefinition {
    fn get(&self, spec: &ToolSpec) -> &Built {
        self.built.get_or_init(|| (self.build)(spec))
    }
}

/// Generates the definition of a tool from the types of its handler.
///
/// # Panics
/// When a schema does not meet the rules of the registry (programming errors, caught by the registry
/// tests, which build every definition).
fn build_definition<I, O>(spec: &ToolSpec) -> Built
where
    I: JsonSchema + 'static,
    O: ToolOutput,
{
    let name = spec.name;
    let mut input_schema = schema_for_input::<I>()
        .unwrap_or_else(|error| panic!("the input schema of tool {name:?}: {error}"));
    let mut output_schema = schema_for_output::<O>();
    portable(Arc::make_mut(&mut input_schema));
    portable(Arc::make_mut(&mut output_schema));
    assert_eq!(
        output_schema.get("type"),
        Some(&Value::String("object".into())),
        "the output of tool {name:?} must be a JSON object"
    );
    let mut secret_fields = Vec::new();
    collect_secret_fields(&Value::Object((*input_schema).clone()), &mut secret_fields);
    let tool = Tool::new(spec.name, spec.description, input_schema)
        .with_title(spec.title)
        .with_raw_output_schema(output_schema)
        .with_annotations(spec.effect.annotations(spec.title, spec.open_world));
    Built { tool, secret_fields }
}

impl std::fmt::Debug for RegisteredTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegisteredTool")
            .field("spec", &self.spec)
            .finish_non_exhaustive()
    }
}

impl RegisteredTool {
    /// The spec.
    pub fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    /// The definition as `tools/list` shows it (name, title, description, schemas, annotations).
    pub fn definition(&self) -> &Tool {
        &self.definition.get(&self.spec).tool
    }

    /// The input fields the tool declares secret (`#[schemars(extend("x-secret" = true))]`), at any depth.
    /// The audit trail never stores their values, besides those of fields whose names say secret.
    pub fn secret_fields(&self) -> &[String] {
        &self.definition.get(&self.spec).secret_fields
    }

    /// The JSON Schema of the input.
    pub fn input_schema(&self) -> &JsonObject {
        &self.definition().input_schema
    }

    /// The JSON Schema of the structured output.
    pub fn output_schema(&self) -> &JsonObject {
        self.definition()
            .output_schema
            .as_deref()
            .expect("every registered tool has an output schema")
    }

    pub(crate) fn call(
        &self,
        call: ToolCall,
        arguments: JsonObject,
    ) -> BoxFuture<'static, Result<Rendered, ToolError>> {
        self.handler.call(call, arguments)
    }
}

/// The toolsets and tools of a server. Built once at start; immutable while serving.
#[derive(Clone, Debug, Default)]
pub struct Registry {
    toolsets: Vec<Toolset>,
    tools: Vec<RegisteredTool>,
    by_name: BTreeMap<&'static str, usize>,
}

impl Registry {
    /// An empty registry.
    pub fn new() -> Registry {
        Registry::default()
    }

    /// Adds a toolset. Tools name their toolset; add it first.
    ///
    /// # Panics
    /// When a toolset of that name exists or the name is malformed or reserved (`all`, `default`): a
    /// programming error, caught by the registry tests.
    pub fn toolset(&mut self, toolset: Toolset) -> &mut Registry {
        assert!(
            valid_toolset_name(toolset.name),
            "toolset name {:?} is not lower-case words joined by - or _",
            toolset.name
        );
        assert!(
            self.find_toolset(toolset.name).is_none(),
            "toolset {:?} is registered twice",
            toolset.name
        );
        assert!(
            !matches!(toolset.name, "all" | "default"),
            "the toolset names `all` and `default` are reserved for selections"
        );
        assert!(
            !toolset.title.is_empty() && !toolset.description.is_empty(),
            "toolset {:?} needs a title and a description",
            toolset.name
        );
        self.toolsets.push(toolset);
        self
    }

    /// Adds a tool: `handler` gets the call's context and the typed input and returns the typed output
    /// or a [`ToolError`]. The schemas come from `I` (what it deserializes) and `O` (what it serializes).
    ///
    /// # Panics
    /// When the tool breaks a rule of the registry: a duplicate or malformed name, an unknown toolset, a
    /// missing title or description, an input or output schema whose root is not an object (programming
    /// errors, caught by the registry tests).
    pub fn add<I, O, F, Fut>(&mut self, spec: ToolSpec, handler: F) -> &mut Registry
    where
        I: DeserializeOwned + JsonSchema + Send + 'static,
        O: ToolOutput,
        F: Fn(ToolCall, I) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<O, ToolError>> + Send + 'static,
    {
        let name = spec.name;
        assert!(
            valid_tool_name(name),
            "tool name {name:?} is not snake_case of at most {NAME_MAX_LEN} characters"
        );
        assert!(
            !self.by_name.contains_key(name),
            "tool {name:?} is registered twice"
        );
        assert!(
            self.find_toolset(spec.toolset).is_some(),
            "tool {name:?} names the unknown toolset {:?}",
            spec.toolset
        );
        assert!(
            !spec.title.is_empty() && !spec.description.is_empty(),
            "tool {name:?} needs a title and a description"
        );
        self.by_name.insert(name, self.tools.len());
        self.tools.push(RegisteredTool {
            spec,
            definition: Arc::new(LazyDefinition {
                build: build_definition::<I, O>,
                built: OnceLock::new(),
            }),
            handler: Arc::new(FnHandler {
                f: handler,
                types: PhantomData,
            }),
        });
        self
    }

    /// The toolsets, in the order they were added.
    pub fn toolsets(&self) -> &[Toolset] {
        &self.toolsets
    }

    /// The toolset named `name`.
    pub fn find_toolset(&self, name: &str) -> Option<&Toolset> {
        self.toolsets.iter().find(|toolset| toolset.name == name)
    }

    /// The tools, in the order they were added.
    pub fn tools(&self) -> &[RegisteredTool] {
        &self.tools
    }

    /// The tool named `name`.
    pub fn get(&self, name: &str) -> Option<&RegisteredTool> {
        self.by_name.get(name).map(|&index| &self.tools[index])
    }

    /// The toolset of the discovery tools (the one holding `enable_toolset`, if the registry has it). It
    /// is always enabled: without it a session could not enable anything.
    pub fn discovery_toolset(&self) -> Option<&'static str> {
        self.get(DISCOVERY_TOOL).map(|tool| tool.spec().toolset)
    }

    /// The toolsets a new session starts with: the ones the instance setting `mcp_default_toolsets` names
    /// (`configured`; names this registry does not know are left out) and the discovery toolset.
    pub fn default_toolsets<S: AsRef<str>>(&self, configured: &[S]) -> BTreeSet<&'static str> {
        self.toolsets
            .iter()
            .filter(|toolset| configured.iter().any(|name| name.as_ref() == toolset.name))
            .map(|toolset| toolset.name)
            .chain(self.discovery_toolset())
            .collect()
    }

    /// The toolsets a connection asks for, as text (`users,repositories`): names separated by commas,
    /// spaces and empty items ignored; `all` stands for every toolset and `default` for the default
    /// ones, `defaults` (the instance setting, see [`default_toolsets`](Self::default_toolsets)). The
    /// discovery toolset is always added.
    ///
    /// # Errors
    /// [`UnknownToolset`] for a name that is none of these.
    pub fn select_toolsets(
        &self,
        text: &str,
        defaults: &BTreeSet<&'static str>,
    ) -> Result<BTreeSet<&'static str>, UnknownToolset> {
        let mut selected: BTreeSet<&'static str> = self.discovery_toolset().into_iter().collect();
        for name in text.split(',').map(str::trim).filter(|name| !name.is_empty()) {
            match name {
                "all" => selected.extend(self.toolsets.iter().map(|toolset| toolset.name)),
                "default" => selected.extend(defaults.iter().copied()),
                _ => match self.find_toolset(name) {
                    Some(toolset) => {
                        selected.insert(toolset.name);
                    }
                    None => return Err(self.unknown_toolset(name)),
                },
            }
        }
        Ok(selected)
    }

    /// The error for a toolset name the registry does not know.
    pub fn unknown_toolset(&self, name: &str) -> UnknownToolset {
        UnknownToolset {
            // Echo only what looks like a toolset name; anything else could be anything.
            name: (name.len() <= NAME_MAX_LEN && valid_toolset_name(name)).then(|| name.to_owned()),
            known: self.toolsets.iter().map(|toolset| toolset.name).collect(),
        }
    }
}

/// The tool whose toolset is always enabled ([`Registry::discovery_toolset`]).
const DISCOVERY_TOOL: &str = "enable_toolset";

/// A toolset name the registry does not know (in `?toolsets=`, `X-MCP-Toolsets` or `enable_toolset`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnknownToolset {
    /// The name as given, when it is shaped like a toolset name.
    pub name: Option<String>,
    /// The toolsets that exist.
    pub known: Vec<&'static str>,
}

impl std::fmt::Display for UnknownToolset {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.name {
            Some(name) => write!(f, "unknown toolset `{name}`")?,
            None => f.write_str("a malformed toolset name")?,
        }
        write!(
            f,
            "; the toolsets are: {} (or `all`, `default`)",
            self.known.join(", ")
        )
    }
}

impl std::error::Error for UnknownToolset {}

/// Makes a generated schema portable to clients that map schemas onto a narrower dialect (one `type` per
/// schema, the standard formats only): an optional property is not also nullable (absent means none; the
/// handler still accepts `null` in arguments, and results never hold `null` members, see [`strip_nulls`]),
/// and the integer formats of the generator (`int64`, `uint32`) and the `$schema` key are left out.
fn portable(schema: &mut JsonObject) {
    // JSON Schema 2020-12 is the default dialect of MCP tool schemas: the `$schema` key only costs tokens.
    schema.remove("$schema");
    if let Some(Value::Object(properties)) = schema.get_mut("properties") {
        for property in properties.values_mut() {
            if let Value::Object(property) = property {
                portable(property);
            }
        }
    }
    let required: Vec<String> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|names| {
            names
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    if let Some(Value::Object(properties)) = schema.get_mut("properties") {
        for (name, property) in properties.iter_mut() {
            if let Value::Object(property) = property
                && !required.contains(name)
            {
                not_nullable(property);
            }
        }
    }
    for key in ["$defs", "definitions"] {
        if let Some(Value::Object(defs)) = schema.get_mut(key) {
            for def in defs.values_mut() {
                if let Value::Object(def) = def {
                    portable(def);
                }
            }
        }
    }
    for key in ["anyOf", "oneOf", "allOf"] {
        if let Some(Value::Array(variants)) = schema.get_mut(key) {
            for variant in variants {
                if let Value::Object(variant) = variant {
                    portable(variant);
                }
            }
        }
    }
    if let Some(Value::Object(items)) = schema.get_mut("items") {
        portable(items);
    }
    if schema
        .get("format")
        .and_then(Value::as_str)
        .is_some_and(|format| INTEGER_FORMATS.contains(&format))
    {
        schema.remove("format");
    }
}

/// The formats `schemars` gives integers; not formats of JSON Schema.
const INTEGER_FORMATS: &[&str] = &[
    "int8", "int16", "int32", "int64", "int128", "uint", "uint8", "uint16", "uint32", "uint64", "uint128",
];

/// An optional property's schema without its `null` alternative and its `default: null`.
fn not_nullable(property: &mut JsonObject) {
    if property.get("default") == Some(&Value::Null) {
        property.remove("default");
    }
    if let Some(Value::Array(types)) = property.get("type") {
        let rest: Vec<Value> = types
            .iter()
            .filter(|t| t.as_str() != Some("null"))
            .cloned()
            .collect();
        if rest.len() < types.len() {
            let narrowed = match <[Value; 1]>::try_from(rest) {
                Ok([one]) => one,
                Err(rest) => Value::Array(rest),
            };
            property.insert("type".to_owned(), narrowed);
        }
    }
    let is_null = |variant: &Value| variant.get("type").and_then(Value::as_str) == Some("null");
    if let Some(Value::Array(variants)) = property.get("anyOf")
        && variants.iter().any(is_null)
    {
        let mut rest: Vec<Value> = variants.iter().filter(|v| !is_null(v)).cloned().collect();
        property.remove("anyOf");
        if rest.len() == 1 {
            if let Some(Value::Object(only)) = rest.pop() {
                for (key, value) in only {
                    property.entry(key).or_insert(value);
                }
            }
        } else {
            property.insert("anyOf".to_owned(), Value::Array(rest));
        }
    }
}

/// Removes every object member whose value is `null`, at any depth.
pub(crate) fn strip_nulls(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.retain(|_, member| !member.is_null());
            map.values_mut().for_each(strip_nulls);
        }
        Value::Array(items) => items.iter_mut().for_each(strip_nulls),
        _ => {}
    }
}

/// `snake_case`, starting with a letter, at most [`NAME_MAX_LEN`] characters.
fn valid_tool_name(name: &str) -> bool {
    name.len() <= NAME_MAX_LEN
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        && !name.ends_with('_')
        && !name.contains("__")
}

/// Lower-case words joined by `-` or `_`.
fn valid_toolset_name(name: &str) -> bool {
    !name.is_empty()
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// The names of the properties marked `"x-secret": true` anywhere in a schema.
fn collect_secret_fields(schema: &Value, found: &mut Vec<String>) {
    match schema {
        Value::Object(object) => {
            if let Some(Value::Object(properties)) = object.get("properties") {
                for (name, property) in properties {
                    if property.get("x-secret") == Some(&Value::Bool(true)) && !found.contains(name) {
                        found.push(name.clone());
                    }
                }
            }
            object
                .values()
                .for_each(|value| collect_secret_fields(value, found));
        }
        Value::Array(items) => items.iter().for_each(|value| collect_secret_fields(value, found)),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toolsets() -> Registry {
        let mut registry = Registry::new();
        for name in ["instance", "users", "repositories", "admin"] {
            registry.toolset(Toolset {
                name,
                title: "T",
                description: "D.",
            });
        }
        registry
    }

    #[test]
    fn selections_name_toolsets_all_or_default() {
        let registry = toolsets();
        let set = |names: &[&'static str]| names.iter().copied().collect::<BTreeSet<_>>();
        let defaults = registry.default_toolsets(&["instance", "repositories", "gone"]);
        assert_eq!(
            defaults,
            set(&["instance", "repositories"]),
            "unknown names are left out"
        );
        assert_eq!(
            registry.select_toolsets("users", &defaults).unwrap(),
            set(&["users"])
        );
        assert_eq!(
            registry.select_toolsets(" users ,, default", &defaults).unwrap(),
            set(&["instance", "repositories", "users"])
        );
        assert_eq!(registry.select_toolsets("all", &defaults).unwrap().len(), 4);
        assert_eq!(registry.select_toolsets("", &defaults).unwrap(), set(&[]));
        let unknown = registry.select_toolsets("users,nope", &defaults).unwrap_err();
        assert_eq!(unknown.name.as_deref(), Some("nope"));
        assert_eq!(
            unknown.to_string(),
            "unknown toolset `nope`; the toolsets are: instance, users, repositories, admin (or `all`, `default`)"
        );
        let malformed = registry.select_toolsets("Users<script>", &defaults).unwrap_err();
        assert_eq!(malformed.name, None);
        assert!(malformed.to_string().starts_with("a malformed toolset name"));
    }

    #[test]
    #[should_panic(expected = "reserved")]
    fn all_and_default_are_no_toolset_names() {
        toolsets().toolset(Toolset {
            name: "all",
            title: "All",
            description: "All.",
        });
    }

    #[test]
    fn names_follow_the_rules() {
        for good in ["list_users", "get_user", "a", "list_v2_things"] {
            assert!(valid_tool_name(good), "{good}");
        }
        for bad in [
            "",
            "ListUsers",
            "list-users",
            "_list",
            "list_",
            "list__users",
            "1list",
        ] {
            assert!(!valid_tool_name(bad), "{bad}");
        }
        assert!(!valid_tool_name(&"a".repeat(65)));
        assert!(valid_toolset_name("code-write") && valid_toolset_name("users"));
        assert!(!valid_toolset_name("Users") && !valid_toolset_name("-x"));
    }

    #[test]
    fn effects_become_annotations() {
        let read = Effect::Read.annotations("Get", false);
        assert_eq!(read.read_only_hint, Some(true));
        assert_eq!(read.open_world_hint, Some(false));
        let delete = Effect::Destructive { idempotent: true }.annotations("Delete", false);
        assert_eq!(
            (
                delete.read_only_hint,
                delete.destructive_hint,
                delete.idempotent_hint
            ),
            (Some(false), Some(true), Some(true))
        );
        let create = Effect::Write { idempotent: false }.annotations("Create", true);
        assert_eq!(
            (
                create.destructive_hint,
                create.idempotent_hint,
                create.open_world_hint
            ),
            (Some(false), Some(false), Some(true))
        );
        assert!(!Effect::Read.mutates() && create.read_only_hint == Some(false));
    }

    #[test]
    fn optional_properties_are_not_nullable() {
        let mut schema = serde_json::json!({
            "type": "object",
            "required": ["id"],
            "properties": {
                "id": { "type": "integer", "format": "int64" },
                "name": { "type": ["string", "null"], "default": null },
                "user": { "anyOf": [{ "$ref": "#/$defs/User" }, { "type": "null" }], "description": "Who." },
                "both": { "type": ["string", "integer", "null"] },
                "kept": { "type": ["string", "null"] }
            },
            "$defs": { "User": { "type": "object", "properties": { "n": { "type": ["integer", "null"], "format": "uint32" } } } }
        });
        let Value::Object(object) = &mut schema else {
            unreachable!()
        };
        object["required"] = serde_json::json!(["id", "kept"]);
        portable(object);
        assert_eq!(
            schema,
            serde_json::json!({
                "type": "object",
                "required": ["id", "kept"],
                "properties": {
                    "id": { "type": "integer" },
                    "name": { "type": "string" },
                    "user": { "$ref": "#/$defs/User", "description": "Who." },
                    "both": { "type": ["string", "integer"] },
                    "kept": { "type": ["string", "null"] }
                },
                "$defs": { "User": { "type": "object", "properties": { "n": { "type": "integer" } } } }
            })
        );
        let mut value = serde_json::json!({ "a": null, "b": [{ "c": null, "d": 1 }, null] });
        strip_nulls(&mut value);
        assert_eq!(value, serde_json::json!({ "b": [{ "d": 1 }, null] }));
    }
}
