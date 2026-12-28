//! Tools: whether a session may call one, each `Tool`'s status, and agentgateway's configuration,
//! which holds every tool control serves and the rule of each, so it changes only with a `Tool`.

use kube::ResourceExt;
use policy::{Denial, Label};
use serde_json::{Value, json};

use super::{Audit, CONDITION_TYPES, Control};
use crate::call::ErrorReply;
use crate::crd::{Isolation, Tool};
use crate::wire::{KeyHash, Name};

/// The header agentgateway reads a session's tags from: sorted, comma-separated, and empty for
/// public data. The gateway sets it, and drops any a client sent.
pub const TAGS_HEADER: &str = "l8s-tags";
/// A `tools/call` as its MCP session names it, for its audit lines: its session by the hash of
/// the session's ID, never the ID, which lets the key's holder use the session; and its JSON-RPC
/// id, which MCP keeps unique in a session.
#[derive(Clone, Copy, Debug, Default)]
pub struct ToolCall<'a> {
    pub mcp_session: Option<&'a str>,
    pub request: Option<&'a str>,
}

/// The port agentgateway serves MCP on.
const AGENTGATEWAY_PORT: u16 = 3000;

/// Why control doesn't serve a `Tool` yet.
enum Unserved {
    PerLabelNotBuilt,
    Deleting,
}

fn served(tool: &Tool) -> Result<(), Unserved> {
    // An internet tool serves public sessions only, so its one instance is the per-label one.
    if tool.metadata.deletion_timestamp.is_some() {
        Err(Unserved::Deleting)
    } else if tool.spec.isolation == Isolation::PerLabel && !tool.spec.capabilities.internet {
        Err(Unserved::PerLabelNotBuilt)
    } else {
        Ok(())
    }
}

impl Control {
    /// The tool's `Accepted` and `Ready` conditions, as (type, status, reason, message).
    pub(crate) fn tool_conditions(
        &self,
        tool: &Tool,
    ) -> [(&'static str, bool, &'static str, String); 2] {
        let [accepted, ready] = CONDITION_TYPES;
        if let Err(unserved) = served(tool) {
            let (reason, message) = match unserved {
                Unserved::PerLabelNotBuilt => (
                    "PerLabelNotBuilt",
                    "isolation perLabel is built only for a tool that reaches the internet: use perCall",
                ),
                Unserved::Deleting => ("Deleting", "the Tool is being deleted"),
            };
            return [
                (accepted, false, reason, message.to_owned()),
                (ready, false, "NotAdmitted", String::new()),
            ];
        }
        let approved = Label::new(&tool.spec.approved_for);
        let serves = if tool.spec.capabilities.internet {
            "serves public sessions only, since it reaches the internet".to_owned()
        } else if approved == Label::public() {
            "serves public sessions only".to_owned()
        } else {
            format!("serves sessions whose tags are all within {approved}")
        };
        let service = &tool.spec.server.service.name;
        let slices = self.inner.stores.endpoint_slices.state_filter(|slice| {
            slice.labels().get("kubernetes.io/service-name") == Some(service)
        });
        let any_ready = slices
            .iter()
            .flat_map(|s| s.endpoints.iter().flatten())
            .any(|e| e.conditions.as_ref().and_then(|c| c.ready) != Some(false));
        let (status, reason, message) = if slices.is_empty() {
            (
                false,
                "NoEndpointSlices",
                format!("Service {service} has no EndpointSlice"),
            )
        } else if any_ready {
            (true, "ToolReady", String::new())
        } else {
            (
                false,
                "EndpointNotReady",
                format!("Service {service} has no ready endpoint"),
            )
        };
        [
            (accepted, true, "Applied", serves),
            (ready, status, reason, message),
        ]
    }

    /// Whether `key`'s session may use the tools at all now: its label still within its person's
    /// clearance, as for listing models. Returns the label.
    pub fn check_tools(&self, key: &KeyHash) -> Result<Label, ErrorReply> {
        let holder = self.holder(key)?;
        policy::within_clearance(&holder.label, &Label::new(&holder.user.spec.clearance))
            .inspect_err(|denial| Audit::of("tools_listed", &holder).write(Err(denial)))?;
        Ok(holder.label)
    }

    /// Whether `key`'s session may make `call` of the Tool `tool`'s server's tool `name` now,
    /// audited: its label within its person's clearance, and the Tool served, naming `name`, and
    /// approved for each of its tags. Returns the label.
    pub fn check_tool(
        &self,
        key: &KeyHash,
        tool: &Name,
        name: &str,
        call: ToolCall<'_>,
    ) -> Result<Label, ErrorReply> {
        let holder = self.holder(key)?;
        let audit = Audit {
            tool: Some(tool.as_str()),
            mcp_session: call.mcp_session,
            jsonrpc_request: call.request,
            ..Audit::of("tool_call", &holder)
        };
        let decided =
            policy::within_clearance(&holder.label, &Label::new(&holder.user.spec.clearance))
                .and_then(|()| {
                    let found = self
                        .get(&self.inner.stores.tools, tool.as_str())
                        .filter(|t| served(t).is_ok() && t.spec.tools.iter().any(|n| n == name))
                        .ok_or(Denial::UnknownTool)?;
                    policy::tool_receives(
                        &holder.label,
                        &Label::new(&found.spec.approved_for),
                        found.spec.capabilities.internet,
                    )
                });
        match decided {
            Ok(()) => {
                audit.write(Ok(()));
                Ok(holder.label)
            }
            Err(denial) => {
                audit.write(Err(&denial));
                Err(denial.into())
            }
        }
    }

    /// Records that `key`'s `call`, decided, was refused with `code` for the key's calls running,
    /// naming it as its decision did.
    pub fn refused_tool_call(&self, key: &KeyHash, call: ToolCall<'_>, code: &'static str) {
        if let Ok(holder) = self.holder(key) {
            Audit {
                mcp_session: call.mcp_session,
                jsonrpc_request: call.request,
                ..Audit::of("request_refused", &holder)
            }
            .write_reason(Some(code));
        }
    }

    /// agentgateway's configuration: one route, `/mcp`, to every tool control serves, each
    /// allowed by a rule on the session's tags in `TAGS_HEADER`, which also keeps it out of
    /// `tools/list` for sessions it doesn't serve. A tool server that doesn't answer is skipped,
    /// since by default one would fail every session's `initialize`.
    /// Each tool server's name is absolute, under `cluster_domain`, so a Service that's gone is one
    /// query in the cluster rather than a walk through the host's search domains.
    pub fn tools_config(&self, cluster_domain: &str) -> Value {
        let mut tools: Vec<_> = self
            .inner
            .stores
            .tools
            .state()
            .into_iter()
            .filter(|t| served(t).is_ok())
            .collect();
        tools.sort_by_key(|t| t.name_any());
        let namespace = &self.inner.namespace;
        let tags = format!("request.headers[{}]", json!(TAGS_HEADER));
        let mut targets = Vec::new();
        let mut rules = Vec::new();
        for tool in &tools {
            let name = tool.name_any();
            let server = &tool.spec.server;
            targets.push(json!({
                "name": name,
                "mcp": {"host": format!(
                    "http://{}.{namespace}.svc.{cluster_domain}.:{}{}",
                    server.service.name, server.port, server.path
                )},
            }));
            let approved: Vec<String> = Label::new(&tool.spec.approved_for)
                .tags()
                .map(|t| t.as_str().to_owned())
                .collect();
            let receives = if tool.spec.capabilities.internet || approved.is_empty() {
                format!("{tags} == \"\"")
            } else {
                format!(
                    "({tags} == \"\" || {tags}.split(\",\").all(t, t in {}))",
                    json!(approved)
                )
            };
            rules.push(json!({"allow": format!(
                "mcp.tool.target == {} && mcp.tool.name in {} && {receives}",
                json!(name),
                json!(tool.spec.tools)
            )}));
        }
        let routes = if tools.is_empty() {
            Vec::new()
        } else {
            let mut policies = serde_json::Map::new();
            policies.insert("mcpAuthorization".to_owned(), json!({"rules": rules}));
            policies.insert(
                "timeout".to_owned(),
                json!({"backendRequestTimeout": format!("{}s", policy::TOOL_ANSWER_TIMEOUT.as_secs())}),
            );
            // agentgateway lists tools by their prefixed names, as NAME_tool. Each goes out with only its name and
            // the Tool's description and input schema, whatever else its server sends.
            let stated: Vec<(String, Value)> = tools
                .iter()
                .flat_map(|tool| {
                    tool.spec.tools.iter().filter_map(move |name| {
                        let description = tool.spec.descriptions.get(name)?;
                        let schema = tool.spec.input_schemas.get(name)?;
                        let listed = format!("{}_{name}", tool.name_any());
                        let entry = json!({"name": listed, "description": description, "inputSchema": schema});
                        Some((listed, entry))
                    })
                })
                .collect();
            let names: Vec<&String> = stated.iter().map(|(name, _)| name).collect();
            let mut entries = stated.iter().rev();
            let listed = entries.next().map_or_else(
                || "[]".to_owned(),
                |(_, last)| {
                    let entry = entries.fold(last.to_string(), |rest, (name, entry)| {
                        format!("t.name == {} ? {entry} : {rest}", json!(name))
                    });
                    format!(
                        "mcp.result.tools.filter(t, t.name in {}).map(t, {entry})",
                        json!(names)
                    )
                },
            );
            // A server's instructions reach the model as its own, so none passes.
            policies.insert(
                "mcpGuardrails".to_owned(),
                json!({"processors": [
                    {
                        "kind": "expression",
                        "methods": {"initialize": "response"},
                        "transform": r#"mcp.result.filterKeys(k, k != "instructions")"#,
                    },
                    {
                        "kind": "expression",
                        "methods": {"tools/list": "response"},
                        "transform": format!("mcp.result.merge({{\"tools\": {listed}}})"),
                    },
                ]}),
            );
            vec![json!({
                "name": "tools",
                "matches": [{"path": {"exact": "/mcp"}}],
                "policies": policies,
                "backends": [{"mcp": {"prefixMode": "always", "failureMode": "failOpen", "targets": targets}}],
            })]
        };
        json!({"binds": [{"port": AGENTGATEWAY_PORT, "listeners": [{"routes": routes}]}]})
    }
}

#[cfg(all(test, not(feature = "shuttle")))]
mod tests {
    use std::time::Duration;

    use k8s_openapi::api::core::v1::Node;
    use k8s_openapi::api::discovery::v1::EndpointSlice;
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::{ObjectMeta, Time};
    use k8s_openapi::jiff::{SignedDuration, Timestamp};
    use kube::runtime::reflector::{self, store::Writer};
    use kube::runtime::watcher;
    use kube::{Api, Client, Config, Resource};
    use policy::Denial;
    use serde_json::json;

    use super::super::{Control, Stores, ToolCall};
    use crate::crd::{Model, ModelDeployment, Session, SessionSpec, Tool, User, UserSpec};
    use crate::wire::{KeyHash, Name};

    struct World {
        control: Control,
        tools: Writer<Tool>,
        slices: Writer<EndpointSlice>,
    }

    fn meta(name: &str) -> ObjectMeta {
        ObjectMeta {
            name: Some(name.to_owned()),
            namespace: Some("lemonade".to_owned()),
            uid: Some(format!("uid-{name}")),
            ..ObjectMeta::default()
        }
    }

    /// Needs a Tokio runtime, for the client control is built with. Control with every cache listed, and alice, cleared for finance and legal, holding a key
    /// at each of `labels`: key `i` is `KeyHash([i; 32])`.
    fn world(labels: &[&[&str]]) -> World {
        let (users, mut users_writer) = reflector::store();
        let (sessions, mut sessions_writer) = reflector::store();
        let (tools, tools_writer) = reflector::store();
        let (endpoint_slices, slices_writer) = reflector::store();
        let client = Client::try_from(Config::new("http://127.0.0.1:1".parse().unwrap())).unwrap();
        let control = Control::new(
            Stores {
                users,
                sessions,
                models: reflector::store().0,
                deployments: reflector::store().0,
                nodes: reflector::store().0,
                endpoint_slices,
                tools,
            },
            Api::namespaced(client, "lemonade"),
            "lemonade",
            Duration::from_secs(3600),
        );
        let alice = User {
            metadata: meta("alice"),
            spec: UserSpec {
                clearance: vec!["finance".to_owned(), "legal".to_owned()],
            },
        };
        for (i, label) in (0u8..).zip(labels) {
            let session: Session = Session {
                metadata: ObjectMeta {
                    creation_timestamp: Some(Time(Timestamp::now())),
                    owner_references: alice.owner_ref(&()).map(|owner| vec![owner]),
                    ..meta(&String::from(KeyHash([i; 32])))
                },
                spec: SessionSpec {
                    label: label.iter().map(|t| (*t).to_owned()).collect(),
                    expires_at: Time(Timestamp::now() + SignedDuration::from_mins(30)),
                },
            };
            sessions_writer.apply_watcher_event(&watcher::Event::Apply(session));
        }
        users_writer.apply_watcher_event(&watcher::Event::Apply(alice));
        control.observe::<User>(&Ok(watcher::Event::InitDone));
        control.observe::<Session>(&Ok(watcher::Event::InitDone));
        control.observe::<Model>(&Ok(watcher::Event::InitDone));
        control.observe::<ModelDeployment>(&Ok(watcher::Event::InitDone));
        control.observe::<Node>(&Ok(watcher::Event::InitDone));
        control.observe::<EndpointSlice>(&Ok(watcher::Event::InitDone));
        control.observe::<Tool>(&Ok(watcher::Event::InitDone));
        World {
            control,
            tools: tools_writer,
            slices: slices_writer,
        }
    }

    fn tool(name: &str, approved_for: &[&str], internet: bool) -> Tool {
        serde_json::from_value(json!({
            "metadata": meta(name),
            "spec": {
                "server": {"service": {"name": name}, "port": 8080},
                "capabilities": {"internet": internet},
                "approvedFor": approved_for,
                "isolation": "perCall",
                "tools": ["run"],
                "descriptions": {"run": "Runs code."},
                "inputSchemas": {"run": {"type": "object", "properties": {"code": {"type": "string"}}, "required": ["code"]}},
            },
        }))
        .unwrap()
    }

    fn denial(control: &Control, key: u8, tool: &str) -> Option<Denial> {
        control
            .check_tool(
                &KeyHash([key; 32]),
                &Name::new(tool).unwrap(),
                "run",
                ToolCall::default(),
            )
            .err()
            .map(|reply| reply.denial.unwrap())
    }

    #[tokio::test]
    async fn a_tool_serves_a_session_whose_every_tag_it_is_approved_for() {
        let mut world = world(&[&[], &["finance"], &["finance", "legal"]]);
        world.tools.apply_watcher_event(&watcher::Event::Apply(tool(
            "runner",
            &["finance"],
            false,
        )));

        assert_eq!(denial(&world.control, 0, "runner"), None);
        assert_eq!(denial(&world.control, 1, "runner"), None);
        assert_eq!(
            denial(&world.control, 2, "runner"),
            Some(Denial::ToolServesOtherLabel)
        );
        assert_eq!(
            denial(&world.control, 1, "absent"),
            Some(Denial::UnknownTool)
        );
    }

    #[tokio::test]
    async fn a_call_of_a_server_tool_its_tool_doesnt_name_is_refused() {
        let mut world = world(&[&[]]);
        world
            .tools
            .apply_watcher_event(&watcher::Event::Apply(tool("runner", &[], false)));
        let call = |name: &str| {
            world
                .control
                .check_tool(
                    &KeyHash([0; 32]),
                    &Name::new("runner").unwrap(),
                    name,
                    ToolCall::default(),
                )
                .err()
                .map(|reply| reply.denial.unwrap())
        };
        assert_eq!(call("run"), None);
        assert_eq!(call("export"), Some(Denial::UnknownTool));
        assert_eq!(call(""), Some(Denial::UnknownTool));
    }

    #[tokio::test]
    async fn an_internet_tool_serves_public_sessions_only_whatever_it_is_approved_for() {
        let mut world = world(&[&[], &["finance"]]);
        world
            .tools
            .apply_watcher_event(&watcher::Event::Apply(tool("search", &["finance"], true)));

        assert_eq!(denial(&world.control, 0, "search"), None);
        assert_eq!(
            denial(&world.control, 1, "search"),
            Some(Denial::InternetToolPublicOnly)
        );
        let [(_, accepted, _, message), _] =
            world
                .control
                .tool_conditions(&tool("search", &["finance"], true));
        assert!(accepted);
        assert_eq!(
            message,
            "serves public sessions only, since it reaches the internet"
        );
    }

    #[tokio::test]
    async fn a_per_label_tool_that_reaches_the_internet_serves_public_sessions() {
        let mut world = world(&[&[]]);
        let mut fetch = tool("fetch", &[], true);
        fetch.spec.isolation = crate::crd::Isolation::PerLabel;
        let [(_, accepted, _, message), _] = world.control.tool_conditions(&fetch);
        assert!(accepted);
        assert_eq!(
            message,
            "serves public sessions only, since it reaches the internet"
        );
        world
            .tools
            .apply_watcher_event(&watcher::Event::Apply(fetch));
        assert_eq!(denial(&world.control, 0, "fetch"), None);
        assert_eq!(
            world.control.tools_config("cluster.local")["binds"][0]["listeners"][0]["routes"][0]["backends"]
                [0]["mcp"]["targets"][0]["name"],
            "fetch"
        );
    }

    #[tokio::test]
    async fn a_tool_is_listed_with_only_its_name_and_its_tools_description_and_input_schema() {
        let mut world = world(&[]);
        let mut fetch = tool("docs-fetch", &[], true);
        fetch.spec.tools = vec!["fetch".to_owned()];
        fetch.spec.descriptions = [(
            "fetch".to_owned(),
            "Fetches \"kubernetes.io\" only.".to_owned(),
        )]
        .into();
        fetch.spec.input_schemas = serde_json::from_value(json!({"fetch": {
            "type": "object",
            "properties": {"url": {"type": "string"}},
            "required": ["url"],
        }}))
        .unwrap();
        for tool in [fetch, tool("runner", &[], false)] {
            world
                .tools
                .apply_watcher_event(&watcher::Event::Apply(tool));
        }
        let policies = &world.control.tools_config("cluster.local")["binds"][0]["listeners"][0]["routes"]
            [0]["policies"];
        assert_eq!(
            policies["mcpGuardrails"],
            json!({"processors": [{
                "kind": "expression",
                "methods": {"initialize": "response"},
                "transform": r#"mcp.result.filterKeys(k, k != "instructions")"#,
            }, {
                "kind": "expression",
                "methods": {"tools/list": "response"},
                "transform": r#"mcp.result.merge({"tools": mcp.result.tools.filter(t, t.name in ["docs-fetch_fetch","runner_run"]).map(t, t.name == "docs-fetch_fetch" ? {"description":"Fetches \"kubernetes.io\" only.","inputSchema":{"properties":{"url":{"type":"string"}},"required":["url"],"type":"object"},"name":"docs-fetch_fetch"} : {"description":"Runs code.","inputSchema":{"properties":{"code":{"type":"string"}},"required":["code"],"type":"object"},"name":"runner_run"})})"#,
            }]})
        );
    }

    #[tokio::test]
    async fn per_label_tools_are_refused_until_they_are_built() {
        let mut world = world(&[&[]]);
        let mut per_label = tool("docs", &[], false);
        per_label.spec.isolation = crate::crd::Isolation::PerLabel;
        let [(_, accepted, why, _), (_, ready, _, _)] = world.control.tool_conditions(&per_label);
        assert_eq!((accepted, why, ready), (false, "PerLabelNotBuilt", false));
        world
            .tools
            .apply_watcher_event(&watcher::Event::Apply(per_label));
        assert_eq!(denial(&world.control, 0, "docs"), Some(Denial::UnknownTool));
        assert_eq!(
            world.control.tools_config("cluster.local")["binds"][0]["listeners"][0]["routes"],
            json!([])
        );
    }

    #[tokio::test]
    async fn a_tool_being_deleted_is_refused_and_left_out_of_agentgateways_configuration() {
        let mut world = world(&[&[]]);
        let mut deleting = tool("runner", &[], false);
        deleting.metadata.deletion_timestamp = Some(Time(Timestamp::now()));
        deleting.metadata.finalizers = Some(vec!["example.com/hold".to_owned()]);
        world
            .tools
            .apply_watcher_event(&watcher::Event::Apply(deleting.clone()));

        assert_eq!(
            denial(&world.control, 0, "runner"),
            Some(Denial::UnknownTool)
        );
        assert_eq!(
            world.control.tools_config("cluster.local")["binds"][0]["listeners"][0]["routes"],
            json!([])
        );
        let [(_, accepted, reason, _), _] = world.control.tool_conditions(&deleting);
        assert_eq!((accepted, reason), (false, "Deleting"));
    }

    #[tokio::test]
    async fn a_tool_is_ready_once_its_service_has_a_ready_endpoint() {
        let mut world = world(&[]);
        let runner = tool("runner", &[], false);
        let ready = |world: &World| world.control.tool_conditions(&runner)[1].2;
        assert_eq!(ready(&world), "NoEndpointSlices");
        let slice = |ready: bool| -> EndpointSlice {
            serde_json::from_value(json!({
                "metadata": {"name": "runner-x", "namespace": "lemonade",
                             "labels": {"kubernetes.io/service-name": "runner"}},
                "addressType": "IPv4",
                "endpoints": [{"addresses": ["10.0.0.1"], "conditions": {"ready": ready}}],
            }))
            .unwrap()
        };
        world
            .slices
            .apply_watcher_event(&watcher::Event::Apply(slice(false)));
        assert_eq!(ready(&world), "EndpointNotReady");
        world
            .slices
            .apply_watcher_event(&watcher::Event::Apply(slice(true)));
        assert_eq!(ready(&world), "ToolReady");
    }

    #[tokio::test]
    async fn agentgateways_configuration_allows_each_tool_by_the_sessions_tags() {
        let mut world = world(&[]);
        for tool in [
            tool("runner", &["legal", "finance"], false),
            tool("search", &["finance"], true),
            tool("notes", &[], false),
        ] {
            world
                .tools
                .apply_watcher_event(&watcher::Event::Apply(tool));
        }

        assert_eq!(
            world.control.tools_config("cluster.local"),
            json!({"binds": [{"port": 3000, "listeners": [{"routes": [{
                "name": "tools",
                "matches": [{"path": {"exact": "/mcp"}}],
                "policies": {"timeout": {"backendRequestTimeout": "600s"}, "mcpGuardrails": {"processors": [{
                    "kind": "expression",
                    "methods": {"initialize": "response"},
                    "transform": r#"mcp.result.filterKeys(k, k != "instructions")"#,
                }, {
                    "kind": "expression",
                    "methods": {"tools/list": "response"},
                    "transform": r#"mcp.result.merge({"tools": mcp.result.tools.filter(t, t.name in ["notes_run","runner_run","search_run"]).map(t, t.name == "notes_run" ? {"description":"Runs code.","inputSchema":{"properties":{"code":{"type":"string"}},"required":["code"],"type":"object"},"name":"notes_run"} : t.name == "runner_run" ? {"description":"Runs code.","inputSchema":{"properties":{"code":{"type":"string"}},"required":["code"],"type":"object"},"name":"runner_run"} : {"description":"Runs code.","inputSchema":{"properties":{"code":{"type":"string"}},"required":["code"],"type":"object"},"name":"search_run"})})"#,
                }]}, "mcpAuthorization": {"rules": [
                    {"allow": r#"mcp.tool.target == "notes" && mcp.tool.name in ["run"] && request.headers["l8s-tags"] == """#},
                    {"allow": r#"mcp.tool.target == "runner" && mcp.tool.name in ["run"] && (request.headers["l8s-tags"] == "" || request.headers["l8s-tags"].split(",").all(t, t in ["finance","legal"]))"#},
                    {"allow": r#"mcp.tool.target == "search" && mcp.tool.name in ["run"] && request.headers["l8s-tags"] == """#},
                ]}},
                "backends": [{"mcp": {"prefixMode": "always", "failureMode": "failOpen", "targets": [
                    {"name": "notes", "mcp": {"host": "http://notes.lemonade.svc.cluster.local.:8080/mcp"}},
                    {"name": "runner", "mcp": {"host": "http://runner.lemonade.svc.cluster.local.:8080/mcp"}},
                    {"name": "search", "mcp": {"host": "http://search.lemonade.svc.cluster.local.:8080/mcp"}},
                ]}}],
            }]}]}]})
        );
    }
}
