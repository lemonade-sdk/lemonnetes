//! The operator's configuration as Kubernetes custom resources (`l8s.lemonade-server.ai/v1alpha1`), applied
//! with Helm or kubectl and watched by control, and the sessions that hold people's keys. The API
//! server enforces their shape and transition rules (`OpenAPI` patterns and CEL).

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;

use k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::{CustomResourceDefinition, JSON};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{Condition, Time};
use kube::core::CustomResourceExt;
use kube::{CustomResource, KubeSchema};
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::Name;

/// The schema of a resource's list of tags: a set of at most 64, each a `Name`, which the API server
/// compares in any order and keeps free of repeats.
#[derive(JsonSchema)]
pub struct Tags(#[schemars(length(max = 64), extend("x-kubernetes-list-type" = "set"))] pub Vec<Name>);

/// A person, named by `metadata.name`. Deleting it revokes them: their sessions are deleted with
/// it, and a `User` created again under the same name is someone new, with no keys.
#[derive(CustomResource, KubeSchema, Serialize, Deserialize, Clone, Debug, PartialEq)]
#[kube(
    group = "l8s.lemonade-server.ai",
    version = "v1alpha1",
    kind = "User",
    namespaced,
    category = "l8s",
    shortname = "l8suser",
    printcolumn = r#"{"name":"Clearance","type":"string","jsonPath":".spec.clearance"}"#,
    printcolumn = r#"{"name":"Age","type":"date","jsonPath":".metadata.creationTimestamp"}"#
)]
#[serde(rename_all = "camelCase")]
pub struct UserSpec {
    /// Tags the user is cleared for (empty: public only).
    #[serde(default)]
    #[schemars(with = "Tags")]
    pub clearance: Vec<String>,
}

/// What a key's requests are for, from the first served to the last when they wait for the same
/// engines.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, JsonSchema)]
#[serde(rename_all = "lowercase")]
#[schemars(inline)]
pub enum Class {
    // A person waits for the first token.
    #[default]
    Interactive,
    // An editor's completion: short, and someone waits for it.
    Completion,
    // An agent's turn.
    Agent,
    // Batch work.
    Background,
}

impl Class {
    pub const ALL: [Self; 4] = [Self::Interactive, Self::Completion, Self::Agent, Self::Background];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Interactive => "interactive",
            Self::Completion => "completion",
            Self::Agent => "agent",
            Self::Background => "background",
        }
    }

    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "serde's skip_serializing_if passes a reference"
    )]
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

impl std::str::FromStr for Class {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        Self::ALL
            .into_iter()
            .find(|class| class.as_str() == text)
            .ok_or_else(|| "a class is interactive, completion, agent, or background".to_owned())
    }
}

/// One conversation's key, named by the key's SHA-256 in lowercase hex and owned by its `User`.
#[derive(CustomResource, KubeSchema, Serialize, Deserialize, Clone, Debug, PartialEq)]
#[kube(
    group = "l8s.lemonade-server.ai",
    version = "v1alpha1",
    kind = "Session",
    namespaced,
    category = "l8s",
    printcolumn = r#"{"name":"User","type":"string","jsonPath":".metadata.ownerReferences[0].name"}"#,
    printcolumn = r#"{"name":"Label","type":"string","jsonPath":".spec.label"}"#,
    printcolumn = r#"{"name":"Expires","type":"string","jsonPath":".spec.expirationTime"}"#,
    printcolumn = r#"{"name":"Age","type":"date","jsonPath":".metadata.creationTimestamp"}"#
)]
#[x_kube(validation = Rule::new("self == oldSelf").message("a session never changes"))]
#[serde(rename_all = "camelCase")]
pub struct SessionSpec {
    /// The conversation's tags (empty: public).
    #[schemars(with = "Tags")]
    pub label: Vec<String>,
    /// When the key stops working, by control's clock, so leave a margin for clock skew. It
    /// stops at the API server's `creationTimestamp` plus the install's maximum lifetime if
    /// that's earlier, and control deletes the session after.
    pub expiration_time: Time,
    /// The first class its requests are served as (unset: interactive), before those of the
    /// classes after it: interactive, completion, agent, background. A request may ask for a later
    /// one.
    #[serde(default, skip_serializing_if = "Class::is_default")]
    pub class: Class,
}

/// The Node label a cluster admin sets to make a Node a host of a kind, which `NodeRestriction`
/// refuses to the node's own credential.
pub const HOST_KIND_LABEL: &str = "node-restriction.kubernetes.io/l8s-host-kind";
/// On a `ModelDeployment`, and a replica's Deployment, pod, and Service, the engine it is a version
/// of: the chart names each version of an engine anew, and labels each with the engine's name in
/// values.
pub const ENGINE_LABEL: &str = "l8s.lemonade-server.ai/engine";
/// The prefix of the Node labels, each set to `true`, that trust a host for a tag.
pub const TAG_LABEL_PREFIX: &str = "node-restriction.kubernetes.io/l8s-tag-";

/// An engine serving one model on one node, to sessions of exactly one label, named by
/// `metadata.name`.
#[derive(CustomResource, KubeSchema, Serialize, Deserialize, Clone, Debug, PartialEq)]
#[kube(
    group = "l8s.lemonade-server.ai",
    version = "v1alpha1",
    kind = "ModelDeployment",
    namespaced,
    category = "l8s",
    status = "ResourceStatus",
    shortname = "mdep",
    printcolumn = r#"{"name":"Node","type":"string","jsonPath":".spec.nodeName"}"#,
    printcolumn = r#"{"name":"Model","type":"string","jsonPath":".spec.modelName"}"#,
    printcolumn = r#"{"name":"Trusted","type":"string","jsonPath":".spec.trustedFor"}"#,
    printcolumn = r#"{"name":"Ready","type":"string","jsonPath":".status.conditions[?(@.type==\"Ready\")].status"}"#,
    printcolumn = r#"{"name":"Age","type":"date","jsonPath":".metadata.creationTimestamp"}"#
)]
#[x_kube(validation = Rule::new("self == oldSelf")
    .message("a ModelDeployment never changes: create a new one"))]
#[serde(rename_all = "camelCase")]
pub struct ModelDeploymentSpec {
    /// The Node of this cluster the engine runs on.
    #[schemars(length(min = 1, max = 253))]
    pub node_name: String,
    /// The `metadata.name` of the Model it serves.
    #[schemars(length(min = 1, max = 253))]
    pub model_name: String,
    /// Tags this engine serves. The engine's label is the tags both here and in its Model's
    /// `approvedFor`, and it serves only sessions of exactly that label: a `[finance]` session
    /// never goes to a `[finance, legal]` engine. Empty: public sessions only.
    #[schemars(with = "Tags")]
    pub trusted_for: Vec<String>,
    /// The Service in front of the engine pod, in this namespace: the engine is ready when its
    /// `EndpointSlices`, whoever keeps them, list ready endpoints on `nodeName` and on no other Node,
    /// and the gateway connects to one of them, at its port named `http`. A DNS label: the gateway
    /// puts it in a URL.
    #[schemars(length(min = 1, max = 63), pattern(r"^[a-z0-9]([-a-z0-9]*[a-z0-9])?$"))]
    pub engine_service_name: String,
    /// With several hosts, the kind of host the chart placed the engine on by `nodeName`'s labels.
    /// Control then serves it only while `nodeName` is labeled
    /// `node-restriction.kubernetes.io/l8s-host-kind` with this kind, and
    /// `node-restriction.kubernetes.io/l8s-tag-<tag>=true` for every tag of its label, at each
    /// decision. Unset: control reads none of `nodeName`'s labels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 63), pattern(r"^[A-Za-z0-9]([-A-Za-z0-9_.]*[A-Za-z0-9])?$"))]
    pub host_kind: Option<String>,
    /// Requests the engine works on at once, which the gateway admits to it. Unset: the gateway's
    /// own count, which the chart sets to a Lemonade engine's slots.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 256))]
    pub slots: Option<i32>,
}

/// An approved model, named by `metadata.name`. A Lemonade model is in Lemonade's own terms: its
/// recipe, labels, and checkpoints pass through to Lemonade untouched, whatever engine the recipe
/// names. A replica model's engines are each a server of their own, in a pod of their own.
#[derive(CustomResource, KubeSchema, Serialize, Deserialize, Clone, Debug, PartialEq)]
#[kube(
    group = "l8s.lemonade-server.ai",
    version = "v1alpha1",
    kind = "Model",
    namespaced,
    category = "l8s",
    status = "ResourceStatus",
    shortname = "l8smodel",
    printcolumn = r#"{"name":"Served as","type":"string","jsonPath":".spec.name"}"#,
    printcolumn = r#"{"name":"Recipe","type":"string","jsonPath":".spec.recipe"}"#,
    printcolumn = r#"{"name":"Approved","type":"string","jsonPath":".spec.approvedFor"}"#,
    printcolumn = r#"{"name":"Available","type":"string","jsonPath":".status.conditions[?(@.type==\"Available\")].status"}"#,
    printcolumn = r#"{"name":"Age","type":"date","jsonPath":".metadata.creationTimestamp"}"#
)]
#[x_kube(validation = Rule::new("self.source == oldSelf.source && self.checkpoints == oldSelf.checkpoints && self.approvedFor == oldSelf.approvedFor && self.engine == oldSelf.engine")
    .message("source, checkpoints, approvedFor, and engine are immutable: create a new Model"))]
#[x_kube(validation = Rule::new("self.checkpoints.exists(c, c.role == 'main')")
    .message("every model has a main checkpoint")
    .field_path(".checkpoints"))]
#[x_kube(validation = Rule::new("self.engine == 'Replica' ? has(self.routes) : !has(self.routes)")
    .message("a replica model lists the routes its engines serve, and only a replica model does"))]
#[serde(rename_all = "camelCase")]
pub struct ModelSpec {
    /// The model name clients request, and the `NAME` Lemonade registers it under (`user.NAME`,
    /// its key in `user_models.json`). When two Models share it, only the older is served.
    #[schemars(with = "Name")]
    pub name: String,
    /// Lemonade's recipe, such as `llamacpp`, `whispercpp`, or `sd-cpp`; for a replica model, the
    /// name of its server, such as `plasm` or `llama-server`.
    #[schemars(length(min = 1, max = 63))]
    pub recipe: String,
    /// What runs its engines: Lemonade, or a replica, a server of its own per engine.
    #[serde(default)]
    pub engine: EngineKind,
    /// The gateway's routes a replica model's engines serve, by path; the gateway refuses the others.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<Routes>")]
    pub routes: Option<Vec<String>>,
    /// Lemonade's `recipe_options` for this model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Options")]
    pub recipe_options: Option<Map<String, Value>>,
    /// Lemonade's labels for this model, such as `vision` or `embeddings`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(
        length(max = 32),
        inner(length(min = 1, max = 63)),
        extend("x-kubernetes-list-type" = "set")
    )]
    pub labels: Vec<String>,
    /// The registry every checkpoint comes from, as Lemonade names it.
    #[serde(default = "huggingface")]
    #[schemars(length(min = 1, max = 63))]
    pub source: String,
    /// Each file the model needs, by its role in Lemonade (`main`, `mmproj`, `vae`, and so on).
    #[schemars(
        length(min = 1, max = 32),
        extend("x-kubernetes-list-type" = "map", "x-kubernetes-list-map-keys" = ["role"])
    )]
    pub checkpoints: Vec<Checkpoint>,
    /// Tags whose data this model is approved to receive. Each engine of it serves the tags both
    /// here and in its own `trustedFor`, and only sessions of exactly that label.
    #[schemars(with = "Tags")]
    pub approved_for: Vec<String>,
    /// How it thinks before it answers: `Optional`, by a chat template that takes
    /// `enable_thinking`, which the gateway sets from a request's reasoning effort; or `Always`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<Thinking>,
    /// Its card's sampling for an answer without thinking: a llamacpp engine starts with it, and
    /// the gateway adds it to a request that turns thinking off, beside the fields it sets itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sampling: Option<Sampling>,
    /// Its card's sampling for an answer with thinking: a llamacpp engine that always thinks starts
    /// with it, and the gateway adds it to a request that turns thinking on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_sampling: Option<Sampling>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq, JsonSchema)]
pub enum EngineKind {
    #[default]
    Lemonade,
    Replica,
}

/// The paths of the gateway's engine routes, each a route a replica model's engines may serve.
pub const ROUTES: [&str; 8] = [
    "/v1/chat/completions",
    "/v1/responses",
    "/v1/messages",
    "/v1/embeddings",
    "/v1/rerank",
    "/v1/audio/transcriptions",
    "/v1/audio/speech",
    "/v1/images/generations",
];

/// The schema of `ModelSpec::routes`: a set of at least one of `ROUTES`.
struct Routes;

impl JsonSchema for Routes {
    fn schema_name() -> Cow<'static, str> {
        "Routes".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "array",
            "minItems": 1,
            "maxItems": ROUTES.len(),
            "x-kubernetes-list-type": "set",
            "items": {"type": "string", "enum": ROUTES},
        })
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, JsonSchema)]
pub enum Thinking {
    Optional,
    Always,
}

/// Sampling by llama-server's request fields, each within what llama-server reads: a float, and
/// for temperature, `top_p`, and `min_p`, the range it clamps them to.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, JsonSchema)]
pub struct Sampling {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0, max = f32::MAX))]
    pub temperature: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0, max = 1))]
    pub top_p: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0))]
    pub top_k: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0, max = 1))]
    pub min_p: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = -f32::MAX, max = f32::MAX))]
    pub presence_penalty: Option<f64>,
}

impl fmt::Display for Sampling {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let fields = [
            ("temperature", self.temperature),
            ("top_p", self.top_p),
            ("top_k", self.top_k.map(f64::from)),
            ("min_p", self.min_p),
            ("presence_penalty", self.presence_penalty),
        ];
        let set: Vec<String> = fields
            .iter()
            .filter_map(|(name, value)| value.map(|v| format!("{name} {v}")))
            .collect();
        f.write_str(&set.join(", "))
    }
}

fn huggingface() -> String {
    "huggingface".to_owned()
}

/// One role's files: Lemonade's checkpoint for it, and each file it resolves to, pinned.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Checkpoint {
    /// The role, in Lemonade's spelling.
    #[schemars(length(min = 1, max = 63), pattern(r"^[a-z0-9_]+$"))]
    pub role: String,
    /// Lemonade's checkpoint, such as `unsloth/Qwen3-0.6B-GGUF:Q4_0`.
    #[schemars(length(min = 1, max = 512))]
    pub checkpoint: String,
    /// Each file's path in the repository, to its SHA-256 in lowercase hex. Every recipe but `flm`
    /// is pinned; a `vllm` model's files are those in its snapshot directory.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    #[schemars(with = "Files")]
    pub files: BTreeMap<String, String>,
    /// The Hugging Face commit whose snapshot the files must come from, in lowercase hex.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(pattern(r"^[0-9a-f]{40}$"))]
    pub revision: Option<String>,
}

/// The schema of any object, kept as it is.
struct Options;

impl JsonSchema for Options {
    fn schema_name() -> Cow<'static, str> {
        "Options".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "object",
            "x-kubernetes-preserve-unknown-fields": true,
        })
    }
}

/// The schema of `Checkpoint::files`: at least one, each path relative and free of dot parts.
struct Files;

impl JsonSchema for Files {
    fn schema_name() -> Cow<'static, str> {
        "Files".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "object",
            "minProperties": 1,
            "maxProperties": 64,
            "additionalProperties": {"type": "string", "pattern": "^[0-9a-f]{64}$"},
            "x-kubernetes-validations": [{
                "rule": "self.all(path, path.size() <= 512 && path.matches('^[.]?[A-Za-z0-9_-][A-Za-z0-9._-]*(/[.]?[A-Za-z0-9_-][A-Za-z0-9._-]*)*$'))",
                "message": "a file is a relative path, and no part of it is . or starts with ..",
            }],
        })
    }
}

/// A tool that keys reach through the gateway's `/mcp`, served by an MCP server in this namespace.
/// `metadata.name` is the prefix of its tools' names, as `NAME_tool`, so it holds no underscore.
#[derive(CustomResource, KubeSchema, Serialize, Deserialize, Clone, Debug, PartialEq)]
#[kube(
    group = "l8s.lemonade-server.ai",
    version = "v1alpha1",
    kind = "Tool",
    namespaced,
    category = "l8s",
    status = "ResourceStatus",
    shortname = "l8stool",
    validation = Rule::new("self.metadata.name.matches('^[a-z0-9]([-a-z0-9]{0,61}[a-z0-9])?$')")
        .message("a Tool's name is a DNS label: lowercase letters, digits, and hyphens"),
    printcolumn = r#"{"name":"Isolation","type":"string","jsonPath":".spec.isolation"}"#,
    printcolumn = r#"{"name":"Approved","type":"string","jsonPath":".spec.approvedFor"}"#,
    printcolumn = r#"{"name":"Internet","type":"boolean","jsonPath":".spec.capabilities.internet"}"#,
    printcolumn = r#"{"name":"Ready","type":"string","jsonPath":".status.conditions[?(@.type==\"Ready\")].status"}"#,
    printcolumn = r#"{"name":"Age","type":"date","jsonPath":".metadata.creationTimestamp"}"#
)]
#[x_kube(validation = Rule::new("self.server == oldSelf.server && self.capabilities == oldSelf.capabilities && self.approvedFor == oldSelf.approvedFor && self.isolation == oldSelf.isolation && (!has(oldSelf.tools) || self.tools.all(t, oldSelf.tools.exists(o, o.name == t.name)) && oldSelf.tools.all(o, self.tools.exists(t, t.name == o.name)))")
    .message("only each tool's description and inputSchema change, and tools only on a Tool without them: create a new Tool"))]
#[x_kube(validation = Rule::new("self.tools.map(t, t.description.size()).sum() <= 8192")
    .message("a Tool's descriptions hold at most 8,192 characters together")
    .field_path(".tools"))]
#[x_kube(validation = Rule::new("self.isolation == 'PerCall' || self.capabilities.internet")
    .message("isolation PerLabel is built only for a Tool that reaches the internet: use PerCall")
    .field_path(".isolation"))]
#[serde(rename_all = "camelCase")]
#[schemars(transform = required_of_new_tools)]
pub struct ToolSpec {
    /// The tool's MCP server, speaking MCP's streamable HTTP.
    pub server: ToolServer,
    /// What the tool can do beyond its answer.
    pub capabilities: Capabilities,
    /// Tags whose data the tool may receive: it serves sessions whose tags are all here, and only
    /// public sessions if it reaches the internet.
    #[schemars(with = "Tags")]
    pub approved_for: Vec<String>,
    /// `PerCall`: each call runs somewhere new, deleted after it. `PerLabel`: one server instance
    /// per label in use, built only for a Tool that reaches the internet, whose one label is public.
    pub isolation: Isolation,
    /// The server's tools this Tool approves, which agentgateway alone lists and calls, so a tool
    /// the server adds later needs a new Tool. Their descriptions and argument schemas fit
    /// agentgateway's configuration in one `ConfigMap`.
    #[serde(default)]
    #[schemars(
        length(min = 1, max = 32),
        extend("x-kubernetes-list-type" = "map", "x-kubernetes-list-map-keys" = ["name"])
    )]
    pub tools: Vec<ApprovedTool>,
}

/// Requires `tools` of every Tool the API server admits, which control reads as empty only on a
/// Tool made before it existed.
fn required_of_new_tools(schema: &mut Schema) {
    if let Some(Value::Object(tools)) = schema
        .get_mut("properties")
        .and_then(|properties| properties.get_mut("tools"))
    {
        tools.remove("default");
    }
    if let Some(Value::Array(required)) = schema.get_mut("required") {
        required.push("tools".into());
        required.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    }
}

/// One of the server's tools, as a model reads it in place of what the server says, so a server
/// can't change what an approved tool says or takes.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ApprovedTool {
    /// The server's name for it, such as `fetch`.
    #[schemars(length(max = 128), pattern(r"^[A-Za-z0-9_.-]+$"))]
    pub name: String,
    #[schemars(length(max = 4096))]
    pub description: String,
    /// The JSON Schema of its arguments.
    #[schemars(with = "Options")]
    pub input_schema: Map<String, Value>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, KubeSchema)]
#[serde(rename_all = "camelCase")]
pub struct ToolServer {
    /// The Service in front of the server, in this namespace. A DNS label: the gateway puts it in a
    /// URL.
    #[schemars(length(min = 1, max = 63), pattern(r"^[a-z0-9]([-a-z0-9]*[a-z0-9])?$"))]
    pub service_name: String,
    #[schemars(range(min = 1, max = 65535))]
    pub port: i32,
    /// The MCP endpoint's path.
    #[serde(default = "mcp_path")]
    #[schemars(length(max = 255), pattern(r"^/[A-Za-z0-9._~/-]*$"))]
    pub path: String,
}

fn mcp_path() -> String {
    "/mcp".to_owned()
}

/// Each is stated, none assumed.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, KubeSchema)]
#[serde(rename_all = "camelCase")]
pub struct Capabilities {
    /// It reaches the internet.
    pub internet: bool,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, JsonSchema)]
pub enum Isolation {
    PerCall,
    PerLabel,
}

/// Conditions in the Kubernetes convention. On a `ModelDeployment`, control's `Accepted` (its
/// `Model` exists, or why not) and `Ready` (the engine can take work). On a `Tool`, control's
/// `Ready` (its server can take calls). On a
/// `Model`, with several hosts, the chart's `Available`: reason `InRegistry` when the registry
/// holds every image of it, or `NotInRegistry`, naming those it lacks.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default, schemars::JsonSchema)]
pub struct ResourceStatus {
    #[serde(default)]
    #[schemars(
        extend("x-kubernetes-list-type" = "map", "x-kubernetes-list-map-keys" = ["type"]),
        transform = condition_markers
    )]
    pub conditions: Vec<Condition>,
}

/// Adds `metav1.Condition`'s validation markers to each condition's schema, which k8s-openapi's
/// lacks.
fn condition_markers(schema: &mut Schema) {
    let Some(Value::Object(properties)) = schema.pointer_mut("/items/properties") else {
        return;
    };
    for (field, markers) in [
        (
            "type",
            json!({"maxLength": 316, "pattern": r"^([a-z0-9]([-a-z0-9]*[a-z0-9])?(\.[a-z0-9]([-a-z0-9]*[a-z0-9])?)*/)?(([A-Za-z0-9][-A-Za-z0-9_.]*)?[A-Za-z0-9])$"}),
        ),
        ("status", json!({"enum": ["True", "False", "Unknown"]})),
        ("observedGeneration", json!({"minimum": 0})),
        (
            "reason",
            json!({"maxLength": 1024, "minLength": 1, "pattern": "^[A-Za-z]([A-Za-z0-9_,:]*[A-Za-z0-9_])?$"}),
        ),
        ("message", json!({"maxLength": 32768})),
    ] {
        if let (Some(Value::Object(property)), Value::Object(markers)) = (properties.get_mut(field), markers) {
            property.extend(markers);
        }
    }
}

/// Every Lemonnetes custom resource definition, each of which `helm uninstall` of the CRD chart
/// keeps, since deleting one deletes every object of its kind, each User and Session among them.
pub fn definitions() -> Vec<CustomResourceDefinition> {
    let mut user = User::crd();
    // Server-side apply drops a User's spec whole once its clearance is empty, so it defaults to none.
    for root in user
        .spec
        .versions
        .iter_mut()
        .filter_map(|v| v.schema.as_mut()?.open_api_v3_schema.as_mut())
    {
        if let Some(spec) = root.properties.as_mut().and_then(|p| p.get_mut("spec")) {
            spec.default = Some(JSON(json!({})));
        }
        root.required = root
            .required
            .take()
            .map(|fields| fields.into_iter().filter(|field| field != "spec").collect::<Vec<_>>())
            .filter(|fields| !fields.is_empty());
    }
    let mut definitions = vec![user, Session::crd(), ModelDeployment::crd(), Model::crd(), Tool::crd()];
    for definition in &mut definitions {
        definition.metadata.annotations = Some(BTreeMap::from([(
            "helm.sh/resource-policy".to_owned(),
            "keep".to_owned(),
        )]));
    }
    definitions
}
