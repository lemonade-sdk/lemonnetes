//! The operator's configuration as Kubernetes custom resources (`l8s.lemonade-server.ai/v1alpha1`), applied
//! with Helm or kubectl and watched by control, and the sessions that hold people's keys. The API
//! server enforces their shape and transition rules (`OpenAPI` patterns and CEL).

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;

use k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{Condition, Time};
use kube::core::CustomResourceExt;
use kube::{CustomResource, KubeSchema};
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::Name;

/// The schema of a resource's list of tags: a set of at most 64, each a `Name`, which the API server
/// compares in any order and keeps free of repeats.
#[derive(JsonSchema)]
pub struct Tags(
    #[schemars(length(max = 64), extend("x-kubernetes-list-type" = "set"))] pub Vec<Name>,
);

/// A person, named by `metadata.name`. Deleting it revokes them: their sessions are deleted with
/// it, and a `User` created again under the same name is someone new, with no keys.
#[derive(CustomResource, KubeSchema, Serialize, Deserialize, Clone, Debug, PartialEq)]
#[kube(
    group = "l8s.lemonade-server.ai",
    version = "v1alpha1",
    kind = "User",
    namespaced,
    shortname = "l8suser",
    printcolumn = r#"{"name":"Clearance","type":"string","jsonPath":".spec.clearance"}"#,
    printcolumn = r#"{"name":"Age","type":"date","jsonPath":".metadata.creationTimestamp"}"#
)]
#[serde(rename_all = "camelCase")]
pub struct UserSpec {
    /// Tags the user is cleared for (empty: public only).
    #[schemars(with = "Tags")]
    pub clearance: Vec<String>,
}

/// One conversation's key, named by the key's SHA-256 in lowercase hex and owned by its `User`.
#[derive(CustomResource, KubeSchema, Serialize, Deserialize, Clone, Debug, PartialEq)]
#[kube(
    group = "l8s.lemonade-server.ai",
    version = "v1alpha1",
    kind = "Session",
    namespaced,
    printcolumn = r#"{"name":"User","type":"string","jsonPath":".metadata.ownerReferences[0].name"}"#,
    printcolumn = r#"{"name":"Label","type":"string","jsonPath":".spec.label"}"#,
    printcolumn = r#"{"name":"Expires","type":"string","jsonPath":".spec.expiresAt"}"#,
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
    pub expires_at: Time,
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
    status = "ResourceStatus",
    shortname = "mdep",
    printcolumn = r#"{"name":"Node","type":"string","jsonPath":".spec.node"}"#,
    printcolumn = r#"{"name":"Model","type":"string","jsonPath":".spec.model"}"#,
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
    pub node: String,
    /// The `metadata.name` of the Model it serves.
    #[schemars(length(min = 1, max = 253))]
    pub model: String,
    /// Tags this engine serves. The engine's label is the tags both here and in its Model's
    /// `approvedFor`, and it serves only sessions of exactly that label: a `[finance]` session
    /// never goes to a `[finance, legal]` engine. Empty: public sessions only.
    #[schemars(with = "Tags")]
    pub trusted_for: Vec<String>,
    /// The Service in front of the engine pod, in this namespace: the engine is ready when its
    /// `EndpointSlices`, whoever keeps them, list ready endpoints on `node` and on no other Node,
    /// and the gateway connects to one of them, at its port named `http` or the slice's only
    /// port. Without one, control has no readiness signal and never places work on the engine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_service: Option<ServiceRef>,
    /// With several hosts, the kind of host the chart placed the engine on by `node`'s labels.
    /// Control then serves it only while `node` is labeled
    /// `node-restriction.kubernetes.io/l8s-host-kind` with this kind, and
    /// `node-restriction.kubernetes.io/l8s-tag-<tag>=true` for every tag of its label, at each
    /// decision. Unset: control reads none of `node`'s labels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(
        length(min = 1, max = 63),
        pattern(r"^[A-Za-z0-9]([-A-Za-z0-9_.]*[A-Za-z0-9])?$")
    )]
    pub host_kind: Option<String>,
    /// Requests the engine works on at once, which the gateway admits to it. Unset: the gateway's
    /// own count, which the chart sets to a Lemonade engine's slots.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 256))]
    pub slots: Option<u16>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, KubeSchema)]
#[serde(rename_all = "camelCase")]
pub struct ServiceRef {
    /// A Service's name, a DNS label: the gateway puts it in a URL.
    #[schemars(length(min = 1, max = 63), pattern(r"^[a-z0-9]([-a-z0-9]*[a-z0-9])?$"))]
    pub name: String,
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
#[x_kube(validation = Rule::new("self.engine == 'replica' ? has(self.routes) : !has(self.routes)")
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
    #[schemars(length(max = 32), inner(length(min = 1, max = 63)))]
    pub labels: Vec<String>,
    /// The registry every checkpoint comes from, as Lemonade names it.
    #[serde(default = "huggingface")]
    #[schemars(length(min = 1, max = 63))]
    pub source: String,
    /// Each file the model needs, by its role in Lemonade (`main`, `mmproj`, `vae`, and so on).
    #[schemars(with = "Checkpoints")]
    pub checkpoints: BTreeMap<String, Checkpoint>,
    /// Tags whose data this model is approved to receive. Each engine of it serves the tags both
    /// here and in its own `trustedFor`, and only sessions of exactly that label.
    #[schemars(with = "Tags")]
    pub approved_for: Vec<String>,
    /// How it thinks before it answers: `optional`, by a chat template that takes
    /// `enable_thinking`, which the gateway sets from a request's reasoning effort; or `always`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<Thinking>,
    /// Its card's sampling for an answer without thinking, which the gateway adds to a request
    /// that turns thinking off, beside the fields it sets itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sampling: Option<Sampling>,
    /// Its card's sampling for an answer with thinking, which the gateway adds to a request that
    /// turns thinking on, beside the fields it sets itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_sampling: Option<Sampling>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "lowercase")]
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
#[serde(rename_all = "lowercase")]
pub enum Thinking {
    Optional,
    Always,
}

/// Sampling by llama-server's request fields.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, JsonSchema)]
pub struct Sampling {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_k: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_p: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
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

/// The schema of `ModelSpec::recipe_options`: any object, kept as it is.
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

/// The schema of `ModelSpec::checkpoints`: roles in Lemonade's spelling, `main` among them.
struct Checkpoints;

impl JsonSchema for Checkpoints {
    fn schema_name() -> Cow<'static, str> {
        "Checkpoints".into()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "object",
            "maxProperties": 32,
            "additionalProperties": generator.subschema_for::<Checkpoint>(),
            "x-kubernetes-validations": [
                {"rule": "'main' in self", "message": "every model has a main checkpoint"},
                {
                    "rule": "self.all(role, role.size() <= 63 && role.matches('^[a-z0-9_]+$'))",
                    "message": "a role is lowercase letters, digits, and underscores",
                },
            ],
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
#[x_kube(validation = Rule::new("self.server == oldSelf.server && self.capabilities == oldSelf.capabilities && self.approvedFor == oldSelf.approvedFor && self.isolation == oldSelf.isolation && (!has(oldSelf.tools) || self.tools == oldSelf.tools)")
    .message("only descriptions and inputSchemas change, and tools only on a Tool without them: create a new Tool"))]
#[x_kube(validation = Rule::new("self.tools.all(t, t in self.descriptions)")
    .message("descriptions needs one for each tool in tools"))]
#[x_kube(validation = Rule::new("self.tools.all(t, t in self.inputSchemas)")
    .message("inputSchemas needs one for each tool in tools"))]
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
    /// `perCall`: each call runs somewhere new, deleted after it. `perLabel`: one server instance
    /// per label in use.
    pub isolation: Isolation,
    /// The server's tools this Tool approves, by the server's names, such as `fetch`. agentgateway
    /// lists and calls no other, so a tool the server adds later needs a new Tool.
    #[serde(default)]
    #[schemars(with = "ToolNames")]
    pub tools: Vec<String>,
    /// Descriptions for each tool in `tools`, by the server's name, which a model reads in place
    /// of the server's own, so a server can't change what an approved tool says.
    #[serde(default)]
    #[schemars(with = "Descriptions")]
    pub descriptions: BTreeMap<String, String>,
    /// The JSON Schema of each tool's arguments, by the server's name, which a model reads in place
    /// of the server's own, so a server can't change what an approved tool's arguments say.
    #[serde(default)]
    #[schemars(with = "InputSchemas")]
    pub input_schemas: BTreeMap<String, Map<String, Value>>,
}

/// Requires `tools`, `descriptions`, and `inputSchemas` of every Tool the API server admits, which
/// control reads as empty only on a Tool made before they existed.
fn required_of_new_tools(schema: &mut Schema) {
    const NEW: [&str; 3] = ["tools", "descriptions", "inputSchemas"];
    if let Some(Value::Object(properties)) = schema.get_mut("properties") {
        for field in NEW {
            if let Some(Value::Object(property)) = properties.get_mut(field) {
                property.remove("default");
            }
        }
    }
    if let Some(Value::Array(required)) = schema.get_mut("required") {
        required.extend(NEW.map(Value::from));
        required.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    }
}

/// The schema of `ToolSpec::tools`: a set of 1 to 32 names, as the server names its tools.
struct ToolNames;

impl JsonSchema for ToolNames {
    fn schema_name() -> Cow<'static, str> {
        "ToolNames".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "array",
            "minItems": 1,
            "maxItems": 32,
            "x-kubernetes-list-type": "set",
            "items": {"type": "string", "maxLength": 128, "pattern": "^[A-Za-z0-9_.-]+$"},
        })
    }
}

/// The schema of `ToolSpec::descriptions`: at most 32, each of at most 4,096 characters, and
/// 8,192 together, so every Tool's fit agentgateway's configuration in one `ConfigMap`.
struct Descriptions;

impl JsonSchema for Descriptions {
    fn schema_name() -> Cow<'static, str> {
        "Descriptions".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "object",
            "maxProperties": 32,
            "additionalProperties": {"type": "string", "maxLength": 4096},
            "x-kubernetes-validations": [
                {
                    "rule": "self.all(tool, tool.size() <= 128 && tool.matches('^[A-Za-z0-9_.-]+$'))",
                    "message": "a tool's name is letters, digits, dots, hyphens, and underscores",
                },
                {
                    "rule": "self.map(tool, self[tool].size()).sum() <= 8192",
                    "message": "a Tool's descriptions hold at most 8,192 characters together",
                },
            ],
        })
    }
}

/// The schema of `ToolSpec::input_schemas`: at most 32 JSON Schemas, each an object.
struct InputSchemas;

impl JsonSchema for InputSchemas {
    fn schema_name() -> Cow<'static, str> {
        "InputSchemas".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "object",
            "maxProperties": 32,
            "additionalProperties": {"type": "object", "x-kubernetes-preserve-unknown-fields": true},
            "x-kubernetes-validations": [{
                "rule": "self.all(tool, tool.size() <= 128 && tool.matches('^[A-Za-z0-9_.-]+$'))",
                "message": "a tool's name is letters, digits, dots, hyphens, and underscores",
            }],
        })
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, KubeSchema)]
#[serde(rename_all = "camelCase")]
pub struct ToolServer {
    /// The Service in front of the server, in this namespace.
    pub service: ServiceRef,
    #[schemars(range(min = 1, max = 65535))]
    pub port: u16,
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
#[serde(rename_all = "camelCase")]
pub enum Isolation {
    PerCall,
    PerLabel,
}

/// Conditions in the Kubernetes convention. On a `ModelDeployment`, control's `Accepted` (its
/// `Model` exists, or why not) and `Ready` (the engine can take work). On a `Tool`, control's
/// `Accepted` (control serves it, or why not) and `Ready` (its server can take calls). On a
/// `Model`, with several hosts, the chart's `Available`: reason `InRegistry` when the registry
/// holds every image of it, or `NotInRegistry`, naming those it lacks.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default, schemars::JsonSchema)]
pub struct ResourceStatus {
    /// Keyed by `type`, so control's server-side apply leaves other writers' conditions alone.
    #[serde(default)]
    #[schemars(extend("x-kubernetes-list-type" = "map", "x-kubernetes-list-map-keys" = ["type"]))]
    pub conditions: Vec<Condition>,
}

/// Every Lemonnetes custom resource definition, each of which `helm uninstall` of the CRD chart
/// keeps, since deleting one deletes every object of its kind, each User and Session among them.
pub fn definitions() -> Vec<CustomResourceDefinition> {
    let mut definitions = vec![
        User::crd(),
        Session::crd(),
        ModelDeployment::crd(),
        Model::crd(),
        Tool::crd(),
    ];
    for definition in &mut definitions {
        definition.metadata.annotations = Some(BTreeMap::from([(
            "helm.sh/resource-policy".to_owned(),
            "keep".to_owned(),
        )]));
    }
    definitions
}
