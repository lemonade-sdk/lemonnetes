//! l8s on a real API server; ignored by default. Run with
//!
//!     L8S_KUBECONFIG=<a test cluster's kubeconfig> cargo test -p cli --test kube -- --ignored

use std::fs;
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use control::{KeyHash, crd};
use k8s_openapi::ByteString;
use k8s_openapi::api::admissionregistration::v1::MutatingAdmissionPolicy;
use k8s_openapi::api::core::v1::{ConfigMap, Namespace, Pod, Secret, Service};
use k8s_openapi::api::networking::v1::NetworkPolicy;
use k8s_openapi::api::rbac::v1::{ClusterRole, ClusterRoleBinding};
use k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition;
use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;
use kube::api::{
    ApiResource, DeleteParams, DynamicObject, GroupVersionKind, Patch, PatchParams, PostParams,
};
use kube::config::{KubeConfigOptions, Kubeconfig};
use kube::runtime::wait::{await_condition, conditions};
use kube::{Api, Client, Config, ResourceExt};
use serde_json::{Value, json};

const READER: &str = "l8s-cli-test-reader";
const ISSUER: &str = "l8s-cli-test-issuer";

/// The test cluster's kubeconfig, from `L8S_KUBECONFIG`, and a client of it.
async fn test_cluster() -> (String, Client) {
    let path = std::env::var("L8S_KUBECONFIG")
        .expect("set L8S_KUBECONFIG to the test cluster's kubeconfig");
    let config = Config::from_custom_kubeconfig(
        Kubeconfig::read_from(&path).unwrap(),
        &KubeConfigOptions::default(),
    )
    .await
    .unwrap();
    (path, Client::try_from(config).unwrap())
}

/// Makes Namespace `name`, and returns the API that deletes it at the test's end.
async fn make_namespace(client: &Client, name: &str) -> Api<Namespace> {
    let namespaces = Api::<Namespace>::all(client.clone());
    namespaces
        .patch(
            name,
            &PatchParams::apply("l8s-cli-test").force(),
            &Patch::Apply(
                json!({"apiVersion": "v1", "kind": "Namespace", "metadata": {"name": name}}),
            ),
        )
        .await
        .unwrap();
    namespaces
}

/// Applies Lemonnetes's custom resource definitions, and waits for each to be served.
async fn define_kinds(client: Client, apply: &PatchParams) {
    let crds = Api::<CustomResourceDefinition>::all(client);
    for definition in crd::definitions() {
        let name = definition.name_any();
        crds.patch(&name, apply, &Patch::Apply(definition))
            .await
            .unwrap();
        let established = await_condition(crds.clone(), &name, conditions::is_crd_established());
        tokio::time::timeout(Duration::from_secs(30), established)
            .await
            .unwrap()
            .unwrap();
    }
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "needs a test cluster in L8S_KUBECONFIG"]
async fn status_reports_a_refused_list_instead_of_no_engines() {
    let (path, client) = test_cluster().await;
    let apply = PatchParams::apply("l8s-cli-test").force();
    define_kinds(client.clone(), &apply).await;
    let namespace = format!("l8s-cli-test-{}", std::process::id());
    let namespaces = make_namespace(&client, &namespace).await;
    // Everything status reads but Lemonnetes's own kinds.
    let roles = Api::<ClusterRole>::all(client.clone());
    roles
        .patch(
            READER,
            &apply,
            &Patch::Apply(json!({
                "apiVersion": "rbac.authorization.k8s.io/v1", "kind": "ClusterRole",
                "metadata": {"name": READER},
                "rules": [
                    {"apiGroups": [""], "resources": ["nodes", "pods"], "verbs": ["get", "list"]},
                    {"apiGroups": ["apps"], "resources": ["deployments"], "verbs": ["get", "list"]},
                    {"apiGroups": ["batch"], "resources": ["jobs"], "verbs": ["get", "list"]}
                ]
            })),
        )
        .await
        .unwrap();
    let bindings = Api::<ClusterRoleBinding>::all(client.clone());
    bindings
        .patch(
            READER,
            &apply,
            &Patch::Apply(json!({
                "apiVersion": "rbac.authorization.k8s.io/v1", "kind": "ClusterRoleBinding",
                "metadata": {"name": READER},
                "roleRef": {"apiGroup": "rbac.authorization.k8s.io", "kind": "ClusterRole", "name": READER},
                "subjects": [{"apiGroup": "rbac.authorization.k8s.io", "kind": "User", "name": READER}]
            })),
        )
        .await
        .unwrap();

    let mut kubeconfig: Value =
        serde_saphyr::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    for user in kubeconfig["users"].as_array_mut().unwrap() {
        user["user"]["as"] = json!(READER);
    }
    let reader = std::env::temp_dir().join(format!("{namespace}.json"));
    fs::write(&reader, kubeconfig.to_string()).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_l8s"))
        .args(["status", "-n", &namespace])
        .env("L8S_KUBECONFIG", &reader)
        .env("XDG_CONFIG_HOME", std::env::temp_dir().join(&namespace))
        .output()
        .unwrap();
    fs::remove_file(&reader).unwrap();
    bindings
        .delete(READER, &DeleteParams::default())
        .await
        .unwrap();
    roles
        .delete(READER, &DeleteParams::default())
        .await
        .unwrap();
    namespaces
        .delete(&namespace, &DeleteParams::default())
        .await
        .unwrap();

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(
        stderr.starts_with("l8s: listing Models: ") && stderr.contains("forbidden"),
        "{stderr}"
    );
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "needs a test cluster in L8S_KUBECONFIG"]
async fn env_and_forward_agree_on_the_service_s_port() {
    let (path, client) = test_cluster().await;
    let apply = PatchParams::apply("l8s-cli-test").force();
    let namespace = format!("l8s-cli-port-{}", std::process::id());
    let namespaces = make_namespace(&client, &namespace).await;
    Api::<Service>::namespaced(client, &namespace)
        .patch(
            "lemonade",
            &apply,
            &Patch::Apply(json!({
                "apiVersion": "v1", "kind": "Service", "metadata": {"name": "lemonade"},
                "spec": {"type": "ClusterIP", "ports": [{"name": "https", "port": 13310}]}
            })),
        )
        .await
        .unwrap();
    let l8s = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_l8s"))
            .args(args)
            .args(["-n", &namespace, "--dry-run"])
            .env("L8S_KUBECONFIG", &path)
            .env("XDG_CONFIG_HOME", std::env::temp_dir().join(&namespace))
            .output()
            .unwrap()
    };
    let env = l8s(&["env", "--shell", "sh", "--ca", "ca.pem"]);
    let forward = l8s(&["forward"]);
    namespaces
        .delete(&namespace, &DeleteParams::default())
        .await
        .unwrap();

    assert!(
        String::from_utf8_lossy(&env.stdout)
            .contains("export OPENAI_BASE_URL='https://localhost:13310/v1'\nexport L8S_MCP_URL='https://localhost:13310/mcp'\n"),
        "{}",
        String::from_utf8_lossy(&env.stderr)
    );
    assert!(
        String::from_utf8_lossy(&forward.stdout)
            .starts_with("would forward https://localhost:13310 "),
        "{}",
        String::from_utf8_lossy(&forward.stderr)
    );
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "needs a test cluster in L8S_KUBECONFIG"]
async fn env_reaches_rancher_desktop_s_load_balancer_at_localhost_and_others_at_their_address() {
    let path = std::env::var("L8S_KUBECONFIG")
        .expect("set L8S_KUBECONFIG to the test cluster's kubeconfig");
    let mut kubeconfig = Kubeconfig::read_from(&path).unwrap();
    let client = Client::try_from(
        Config::from_custom_kubeconfig(kubeconfig.clone(), &KubeConfigOptions::default())
            .await
            .unwrap(),
    )
    .unwrap();
    let apply = PatchParams::apply("l8s-cli-test").force();
    let namespace = format!("l8s-cli-balanced-{}", std::process::id());
    let namespaces = make_namespace(&client, &namespace).await;
    let services = Api::<Service>::namespaced(client, &namespace);
    services
        .patch(
            "lemonade",
            &apply,
            &Patch::Apply(json!({
                "apiVersion": "v1", "kind": "Service", "metadata": {"name": "lemonade"},
                "spec": {"type": "LoadBalancer", "ports": [{"name": "https", "port": 13310}]}
            })),
        )
        .await
        .unwrap();
    services
        .patch_status(
            "lemonade",
            &PatchParams::default(),
            &Patch::Merge(json!({"status": {"loadBalancer": {"ingress": [{"ip": "192.0.2.10"}]}}})),
        )
        .await
        .unwrap();
    let current = kubeconfig.current_context.clone().unwrap();
    for context in &mut kubeconfig.contexts {
        if context.name == current {
            "rancher-desktop".clone_into(&mut context.name);
        }
    }
    kubeconfig.current_context = Some("rancher-desktop".to_owned());
    let dir = std::env::temp_dir().join(&namespace);
    fs::create_dir_all(&dir).unwrap();
    let rancher_desktop = dir.join("rancher-desktop.json");
    fs::write(&rancher_desktop, serde_json::to_vec(&kubeconfig).unwrap()).unwrap();
    let env = |kubeconfig: &std::path::Path| {
        Command::new(env!("CARGO_BIN_EXE_l8s"))
            .args(["env", "--shell", "sh", "--ca", "ca.pem", "-n", &namespace])
            .env("L8S_KUBECONFIG", kubeconfig)
            .env("XDG_CONFIG_HOME", &dir)
            .env_remove("L8S_CONTEXT")
            .env_remove("L8S_GATEWAY_URL")
            .output()
            .unwrap()
    };
    let local = env(&rancher_desktop);
    let elsewhere = env(std::path::Path::new(&path));
    namespaces
        .delete(&namespace, &DeleteParams::default())
        .await
        .unwrap();
    fs::remove_dir_all(&dir).unwrap();

    let stderr = String::from_utf8_lossy(&local.stderr);
    assert!(
        String::from_utf8_lossy(&local.stdout)
            .contains("export OPENAI_BASE_URL='https://localhost:13310/v1'"),
        "{stderr}"
    );
    assert!(!stderr.contains("l8s forward"), "{stderr}");
    // Elsewhere, l8s env checks the load balancer's address against the gateway's certificate.
    let stderr = String::from_utf8_lossy(&elsewhere.stderr);
    assert!(
        stderr.contains("reading Deployment lemonade-gateway"),
        "{stderr}"
    );
}

/// As much of a gateway as `l8s connect` reads, with no pod, in `namespace`, which
/// `fixtures/connect.pem` names, and alice, cleared for finance; returns a client of the cluster.
async fn connect_gateway(namespace: &str) -> Client {
    let (_, client) = test_cluster().await;
    let apply = PatchParams::apply("l8s-cli-test").force();
    define_kinds(client.clone(), &apply).await;
    Api::<Namespace>::all(client.clone())
        .patch(
            namespace,
            &apply,
            &Patch::Apply(
                json!({"apiVersion": "v1", "kind": "Namespace", "metadata": {"name": namespace}}),
            ),
        )
        .await
        .unwrap();
    let certificate = ByteString(include_bytes!("fixtures/connect.pem").to_vec());
    let labels = json!({"app.kubernetes.io/name": "l8s", "app.kubernetes.io/component": "gateway"});
    let objects = [
        json!({
            "apiVersion": "v1", "kind": "Secret", "metadata": {"name": "lemonade-gateway-tls"},
            "data": {"ca.crt": certificate, "tls.crt": certificate}
        }),
        json!({
            "apiVersion": "apps/v1", "kind": "Deployment",
            "metadata": {"name": "lemonade-gateway", "labels": labels},
            "spec": {"replicas": 0, "selector": {"matchLabels": labels}, "template": {
                "metadata": {"labels": labels},
                "spec": {
                    "containers": [{"name": "gateway", "image": "registry.invalid/l8s-gateway",
                        "env": [{"name": "L8S_MAX_SESSION_DAYS", "value": "30"}]}],
                    "volumes": [{"name": "tls", "secret": {"secretName": "lemonade-gateway-tls"}}]
                }
            }}
        }),
        json!({
            "apiVersion": "v1", "kind": "Service", "metadata": {"name": "lemonade"},
            "spec": {"ports": [{"name": "https", "port": 13308}]}
        }),
        json!({
            "apiVersion": "l8s.lemonade-server.ai/v1alpha1", "kind": "User",
            "metadata": {"name": "alice"}, "spec": {"clearance": ["finance"]}
        }),
    ];
    for object in objects {
        let typed: DynamicObject = serde_json::from_value(object.clone()).unwrap();
        let kind = GroupVersionKind::try_from(typed.types.as_ref().unwrap()).unwrap();
        Api::<DynamicObject>::namespaced_with(
            client.clone(),
            namespace,
            &ApiResource::from_gvk(&kind),
        )
        .patch(&typed.name_any(), &apply, &Patch::Apply(object))
        .await
        .unwrap();
    }
    Api::<MutatingAdmissionPolicy>::all(client.clone())
        .patch(
            &format!("l8s-{namespace}-lemonade-gateway-ca"),
            &apply,
            &Patch::Apply(json!({
                "apiVersion": "admissionregistration.k8s.io/v1", "kind": "MutatingAdmissionPolicy",
                "metadata": {"name": format!("l8s-{namespace}-lemonade-gateway-ca"), "annotations": {
                    "l8s.lemonade-server.ai/excluded-cidrs": r#"["10.0.0.0/8","fc00::/7"]"#
                }},
                "spec": {
                    "matchConstraints": {"resourceRules": [{"apiGroups": [""], "apiVersions": ["v1"],
                        "operations": ["CREATE"], "resources": ["pods"]}]},
                    "failurePolicy": "Fail",
                    "reinvocationPolicy": "Never",
                    "mutations": [{"patchType": "ApplyConfiguration",
                        "applyConfiguration": {"expression": "Object{}"}}]
                }
            })),
        )
        .await
        .unwrap();
    client
}

/// Deletes the gateway `connect_gateway` made in `namespace`, and the namespaces `apps`.
async fn disconnect(client: Client, namespace: &str, apps: &[String]) {
    let namespaces = Api::<Namespace>::all(client.clone());
    for namespace in apps.iter().map(String::as_str).chain([namespace]) {
        namespaces
            .delete(namespace, &DeleteParams::default())
            .await
            .unwrap();
    }
    Api::<MutatingAdmissionPolicy>::all(client)
        .delete(
            &format!("l8s-{namespace}-lemonade-gateway-ca"),
            &DeleteParams::default(),
        )
        .await
        .unwrap();
}

/// `l8s` with `args`, for the gateway in `namespace`, its output piped.
fn l8s(namespace: &str, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_l8s"));
    command
        .args(args)
        .args(["-n", namespace])
        .env("XDG_CONFIG_HOME", std::env::temp_dir().join(namespace))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "needs a test cluster in L8S_KUBECONFIG"]
async fn connect_refuses_a_tagged_key_before_it_changes_anything() {
    let gateway = "l8s-cli-refused";
    let client = connect_gateway(gateway).await;
    let apps = format!("{gateway}-apps");
    let namespaces = Api::<Namespace>::all(client.clone());
    let apply = PatchParams::apply("l8s-cli-test").force();
    namespaces
        .patch(
            &apps,
            &apply,
            &Patch::Apply(
                json!({"apiVersion": "v1", "kind": "Namespace", "metadata": {"name": apps}}),
            ),
        )
        .await
        .unwrap();
    let tagged = format!("{apps}/tagged");
    let created = l8s(
        gateway,
        &[
            "key", "create", "--user", "alice", "--label", "finance", "--secret", &tagged,
        ],
    )
    .output()
    .unwrap();
    let connect = [
        "connect",
        &apps,
        "--user",
        "alice",
        "--internet",
        "--secret",
        "tagged",
    ];
    let refused = l8s(gateway, &connect).output().unwrap();
    let untouched = namespaces.get(&apps).await.unwrap();
    let policy = Api::<NetworkPolicy>::namespaced(client.clone(), &apps)
        .get_opt("l8s-gateway")
        .await
        .unwrap();
    let bundle = Api::<ConfigMap>::namespaced(client.clone(), &apps)
        .get_opt("l8s-ca-bundle")
        .await
        .unwrap();
    disconnect(client, gateway, &[apps]).await;

    assert!(
        created.status.success(),
        "{}",
        String::from_utf8_lossy(&created.stderr)
    );
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        !refused.status.success()
            && stderr.starts_with("l8s: Secret ")
            && stderr.contains("alice's live key at finance"),
        "{stderr}"
    );
    assert!(
        !untouched
            .labels()
            .contains_key("pod-security.kubernetes.io/enforce"),
        "{:?}",
        untouched.labels()
    );
    assert!(policy.is_none() && bundle.is_none());
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "needs a test cluster in L8S_KUBECONFIG"]
async fn of_a_tagged_connect_and_an_internet_one_at_once_one_stops_and_no_tagged_key_reaches_the_internet()
 {
    let gateway = "l8s-cli-raced";
    let client = connect_gateway(gateway).await;
    // Odd rounds race in a namespace already open to the internet, for a public key that has
    // expired: 5m5s, less the 5 minutes kept for clock skew, lasts at most 5 s.
    let expired: Vec<Output> = (1..16)
        .step_by(2)
        .map(|round| {
            let apps = format!("{gateway}-apps-{round}");
            let connect = ["connect", &apps, "--user", "alice", "--internet"];
            l8s(gateway, &connect)
                .args(["--expires", "5m5s"])
                .output()
                .unwrap()
        })
        .collect();
    tokio::time::sleep(Duration::from_secs(6)).await;
    let mut raced = Vec::new();
    for round in 0..16 {
        let apps = format!("{gateway}-apps-{round}");
        let runs = [
            l8s(
                gateway,
                &["connect", &apps, "--user", "alice", "--label", "finance"],
            )
            .spawn(),
            l8s(
                gateway,
                &["connect", &apps, "--user", "alice", "--internet"],
            )
            .spawn(),
        ]
        .map(|run| run.unwrap().wait_with_output().unwrap());
        let key = Api::<Secret>::namespaced(client.clone(), &apps)
            .get("l8s-key")
            .await
            .unwrap()
            .data
            .unwrap()
            .remove("key")
            .unwrap();
        let session = Api::<crd::Session>::namespaced(client.clone(), gateway)
            .get(&String::from(KeyHash::of(
                std::str::from_utf8(&key.0).unwrap(),
            )))
            .await
            .unwrap();
        let policy = Api::<NetworkPolicy>::namespaced(client.clone(), &apps)
            .get("l8s-gateway")
            .await
            .unwrap();
        let opened_for = policy
            .annotations()
            .get("l8s.lemonade-server.ai/internet-for-key")
            .cloned();
        let open = policy
            .spec
            .and_then(|s| s.egress)
            .unwrap_or_default()
            .iter()
            .flat_map(|rule| rule.ports.iter().flatten())
            .any(|p| p.port == Some(IntOrString::Int(443)));
        let id = session.name_any();
        raced.push((apps, runs, session.spec.label, open, opened_for, id));
    }
    let apps: Vec<String> = raced.iter().map(|(apps, ..)| apps.clone()).collect();
    disconnect(client, gateway, &apps).await;

    for opened in &expired {
        assert!(
            opened.status.success(),
            "{}",
            String::from_utf8_lossy(&opened.stderr)
        );
    }
    for (apps, [tagged, public], label, open, opened_for, id) in &raced {
        let tagged_said = String::from_utf8_lossy(&tagged.stderr);
        let said = format!(
            "{apps}: the tagged run said {tagged_said}, and the --internet one {}",
            String::from_utf8_lossy(&public.stderr)
        );
        assert_ne!(tagged.status.success(), public.status.success(), "{said}");
        assert_eq!(public.status.success(), label.is_empty(), "{said}");
        assert_eq!(*open, label.is_empty(), "{said}");
        assert_eq!(opened_for.is_some(), *open, "{said}");
        assert!(opened_for.as_ref().is_none_or(|key| key == id), "{said}");
        if tagged.status.success() {
            let closed = tagged_said.find("Applied NetworkPolicy");
            let issued = tagged_said.find("Issued a key");
            assert!(
                matches!((closed, issued), (Some(c), Some(i)) if c < i),
                "{said}"
            );
        }
    }
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "needs a test cluster in L8S_KUBECONFIG"]
async fn an_internet_connect_that_cant_read_its_key_again_closes_the_policy() {
    let gateway = "l8s-cli-unread";
    let client = connect_gateway(gateway).await;
    let apps = format!("{gateway}-apps");
    let apply = PatchParams::apply("l8s-cli-test").force();
    // All connect needs, but reading a Session, which it does only to check a key it found: here,
    // after it wrote one and opened the policy.
    let roles = Api::<ClusterRole>::all(client.clone());
    roles
        .patch(
            ISSUER,
            &apply,
            &Patch::Apply(json!({
                "apiVersion": "rbac.authorization.k8s.io/v1", "kind": "ClusterRole",
                "metadata": {"name": ISSUER},
                "rules": [
                    {"apiGroups": [""], "resources": ["namespaces", "configmaps"],
                        "verbs": ["get", "create", "patch"]},
                    {"apiGroups": [""], "resources": ["secrets"], "verbs": ["get", "create"]},
                    {"apiGroups": [""], "resources": ["services"], "verbs": ["get"]},
                    {"apiGroups": ["apps"], "resources": ["deployments"], "verbs": ["get", "list"]},
                    {"apiGroups": ["networking.k8s.io"], "resources": ["networkpolicies"],
                        "verbs": ["get", "create", "patch"]},
                    {"apiGroups": ["admissionregistration.k8s.io"],
                        "resources": ["mutatingadmissionpolicies"], "verbs": ["get"]},
                    {"apiGroups": ["l8s.lemonade-server.ai"], "resources": ["users"], "verbs": ["get"]},
                    {"apiGroups": ["l8s.lemonade-server.ai"], "resources": ["sessions"],
                        "verbs": ["create"]}
                ]
            })),
        )
        .await
        .unwrap();
    let bindings = Api::<ClusterRoleBinding>::all(client.clone());
    bindings
        .patch(
            ISSUER,
            &apply,
            &Patch::Apply(json!({
                "apiVersion": "rbac.authorization.k8s.io/v1", "kind": "ClusterRoleBinding",
                "metadata": {"name": ISSUER},
                "roleRef": {"apiGroup": "rbac.authorization.k8s.io", "kind": "ClusterRole", "name": ISSUER},
                "subjects": [{"apiGroup": "rbac.authorization.k8s.io", "kind": "User", "name": ISSUER}]
            })),
        )
        .await
        .unwrap();
    let path = std::env::var("L8S_KUBECONFIG")
        .expect("set L8S_KUBECONFIG to the test cluster's kubeconfig");
    let mut kubeconfig: Value =
        serde_saphyr::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    for user in kubeconfig["users"].as_array_mut().unwrap() {
        user["user"]["as"] = json!(ISSUER);
    }
    let issuer = std::env::temp_dir().join(format!("{gateway}.json"));
    fs::write(&issuer, kubeconfig.to_string()).unwrap();
    let output = l8s(
        gateway,
        &["connect", &apps, "--user", "alice", "--internet"],
    )
    .env("L8S_KUBECONFIG", &issuer)
    .output()
    .unwrap();
    fs::remove_file(&issuer).unwrap();
    let policy = Api::<NetworkPolicy>::namespaced(client.clone(), &apps)
        .get_opt("l8s-gateway")
        .await
        .unwrap();
    bindings
        .delete(ISSUER, &DeleteParams::default())
        .await
        .unwrap();
    roles
        .delete(ISSUER, &DeleteParams::default())
        .await
        .unwrap();
    disconnect(client, gateway, std::slice::from_ref(&apps)).await;

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains(&format!("l8s: reading the Session of {apps}/l8s-key's key: "))
            && stderr.contains("cannot get resource \"sessions\"")
            && stderr.contains(&format!(
                ", so l8s can't tell whether Secret {apps}/l8s-key still holds a public key, so NetworkPolicy {apps}/l8s-gateway lets pods reach only cluster DNS, the gateway, and each other again;"
            )),
        "{stderr}"
    );
    let policy = policy.unwrap();
    assert!(
        !policy
            .annotations()
            .contains_key("l8s.lemonade-server.ai/internet-for-key"),
        "{policy:?}"
    );
    assert!(
        !policy
            .spec
            .and_then(|s| s.egress)
            .unwrap_or_default()
            .iter()
            .flat_map(|rule| rule.ports.iter().flatten())
            .any(|p| p.port == Some(IntOrString::Int(443)))
    );
}

#[test]
#[ignore = "needs a test cluster in L8S_KUBECONFIG"]
fn values_go_to_a_fresh_install_where_helm_finds_no_release() {
    let path = std::env::var("L8S_KUBECONFIG")
        .expect("set L8S_KUBECONFIG to the test cluster's kubeconfig");
    let namespace = format!("l8s-cli-absent-{}", std::process::id());
    let dir = std::env::temp_dir().join(&namespace);
    fs::create_dir_all(&dir).unwrap();
    let values = dir.join("values.yaml");
    fs::write(&values, "{}\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_l8s"))
        .args([
            "install",
            "--no-k3s",
            "--cpu",
            "--dry-run",
            "-n",
            &namespace,
        ])
        .args(["--chart", "deploy/chart/lemonnetes", "--values"])
        .arg(&values)
        .env("L8S_KUBECONFIG", &path)
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("XDG_CACHE_HOME", dir.join("cache"))
        .env("USER", "alice")
        .env_remove("L8S_CONTEXT")
        .output()
        .unwrap();
    fs::remove_dir_all(&dir).unwrap();

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains("helm upgrade --install --skip-crds lemonade deploy/chart/lemonnetes "),
        "{stdout}"
    );
}

#[test]
#[ignore = "needs a test cluster in L8S_KUBECONFIG"]
fn an_install_on_a_cluster_of_your_own_keeps_reaching_it_once_another_context_is_current() {
    let path = std::env::var("L8S_KUBECONFIG")
        .expect("set L8S_KUBECONFIG to the test cluster's kubeconfig");
    let namespace = format!("l8s-cli-pinned-{}", std::process::id());
    let dir = std::env::temp_dir().join(&namespace);
    fs::create_dir_all(&dir).unwrap();
    let mut kubeconfig = serde_json::to_value(Kubeconfig::read_from(&path).unwrap()).unwrap();
    let context = kubeconfig["contexts"][0]["context"].clone();
    kubeconfig["clusters"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name": "nowhere", "cluster": {"server": "https://127.0.0.1:1"}}));
    kubeconfig["contexts"] = json!([
        {"name": "pinned", "context": context},
        {"name": "other", "context": {"cluster": "nowhere", "user": context["user"]}},
    ]);
    kubeconfig["current-context"] = json!("pinned");
    let file = dir.join("kubeconfig");
    fs::write(&file, kubeconfig.to_string()).unwrap();
    let l8s = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_l8s"))
            .args(args)
            .args(["-n", &namespace])
            .env("KUBECONFIG", &file)
            .env("XDG_CONFIG_HOME", dir.join("config"))
            .env("XDG_CACHE_HOME", dir.join("cache"))
            .env("USER", "alice")
            .env_remove("L8S_KUBECONFIG")
            .env_remove("L8S_CONTEXT")
            .output()
            .unwrap()
    };
    // A chart that isn't there stops the install at its first Helm step, after it wrote config.json.
    let missing = dir.join("no-chart");
    let installed = l8s(&[
        "install",
        "--no-k3s",
        "--cpu",
        "--chart",
        missing.to_str().unwrap(),
    ]);
    let config: Value =
        serde_json::from_slice(&fs::read(dir.join("config/l8s/config.json")).unwrap()).unwrap();
    kubeconfig["current-context"] = json!("other");
    fs::write(&file, kubeconfig.to_string()).unwrap();
    let status = l8s(&["status"]);
    fs::remove_dir_all(&dir).unwrap();

    let stderr = String::from_utf8_lossy(&installed.stderr);
    assert!(
        stderr.starts_with(&format!("l8s: cluster: pinned, in {}\n", file.display())),
        "{stderr}"
    );
    assert_eq!(config["kubeconfig"], json!(file));
    assert_eq!(config["context"], "pinned");
    let stdout = String::from_utf8_lossy(&status.stdout);
    assert!(
        stdout.contains(&format!("not installed in {namespace}")),
        "{stdout}{}",
        String::from_utf8_lossy(&status.stderr)
    );
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "needs a test cluster in L8S_KUBECONFIG"]
async fn key_close_takes_a_unique_start_of_an_id() {
    let (path, client) = test_cluster().await;
    let apply = PatchParams::apply("l8s-cli-test").force();
    define_kinds(client.clone(), &apply).await;
    let namespace = format!("l8s-cli-test-close-{}", std::process::id());
    let namespaces = make_namespace(&client, &namespace).await;
    let sessions = Api::<crd::Session>::namespaced(client.clone(), &namespace);
    let ids = [
        "abcdef01".to_owned() + &"0".repeat(56),
        "abcdef01".to_owned() + &"1".repeat(56),
    ];
    for id in &ids {
        sessions
            .patch(
                id,
                &apply,
                &Patch::Apply(json!({
                    "apiVersion": "l8s.lemonade-server.ai/v1alpha1", "kind": "Session",
                    "metadata": {"name": id},
                    "spec": {"label": [], "expiresAt": "2099-01-01T00:00:00Z"}
                })),
            )
            .await
            .unwrap();
    }
    let close = |id: &str| {
        Command::new(env!("CARGO_BIN_EXE_l8s"))
            .args(["key", "close", id, "-n", &namespace])
            .env("L8S_KUBECONFIG", &path)
            .env("XDG_CONFIG_HOME", std::env::temp_dir().join(&namespace))
            .output()
            .unwrap()
    };
    let several = close("abcdef01");
    let none = close("12345678");
    let one = close("abcdef010");
    let left: Vec<String> = sessions
        .list(&kube::api::ListParams::default())
        .await
        .unwrap()
        .into_iter()
        .map(|session| session.name_any())
        .collect();
    namespaces
        .delete(&namespace, &DeleteParams::default())
        .await
        .unwrap();

    let said = |output: &Output| String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(!several.status.success());
    assert!(
        said(&several).contains("several keys' IDs start with abcdef01"),
        "{}",
        said(&several)
    );
    assert!(!none.status.success());
    assert!(
        said(&none).contains("no key's ID starts with 12345678"),
        "{}",
        said(&none)
    );
    assert!(one.status.success(), "{}", said(&one));
    assert_eq!(said(&one), format!("Closed key {}.\n", ids[0]));
    assert_eq!(left, [ids[1].clone()]);
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "needs a test cluster in L8S_KUBECONFIG"]
async fn lists_come_in_the_definitions_printer_columns() {
    let (path, client) = test_cluster().await;
    let apply = PatchParams::apply("l8s-cli-test").force();
    define_kinds(client.clone(), &apply).await;
    let namespace = format!("l8s-cli-test-lists-{}", std::process::id());
    let namespaces = make_namespace(&client, &namespace).await;
    Api::<crd::User>::namespaced(client.clone(), &namespace)
        .patch(
            "bob",
            &apply,
            &Patch::Apply(json!({
                "apiVersion": "l8s.lemonade-server.ai/v1alpha1", "kind": "User",
                "metadata": {"name": "bob"}, "spec": {"clearance": ["legal"]}
            })),
        )
        .await
        .unwrap();
    let l8s = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_l8s"))
            .args(args)
            .args(["-n", &namespace])
            .env("L8S_KUBECONFIG", &path)
            .env("XDG_CONFIG_HOME", std::env::temp_dir().join(&namespace))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    let users = l8s(&["user", "list"]);
    let keys = l8s(&["key", "list"]);
    namespaces
        .delete(&namespace, &DeleteParams::default())
        .await
        .unwrap();

    let lines: Vec<Vec<&str>> = users
        .lines()
        .map(|line| line.split_whitespace().collect())
        .collect();
    assert_eq!(lines[0], ["NAME", "CLEARANCE", "AGE"], "{users}");
    assert_eq!(lines[1][..2], ["bob", r#"["legal"]"#], "{users}");
    assert!(lines[1][2].ends_with('s'), "{users}");
    assert_eq!(
        keys.split_whitespace().collect::<Vec<_>>(),
        ["NAME", "USER", "LABEL", "EXPIRES", "AGE"],
        "{keys}"
    );
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "needs a test cluster in L8S_KUBECONFIG"]
async fn env_on_l8s_s_k3s_waits_for_the_load_balancer_s_address() {
    let (path, client) = test_cluster().await;
    let namespace = format!("l8s-cli-publishing-{}", std::process::id());
    let namespaces = make_namespace(&client, &namespace).await;
    let services = Api::<Service>::namespaced(client, &namespace);
    services
        .patch(
            "lemonade",
            &PatchParams::apply("l8s-cli-test").force(),
            &Patch::Apply(json!({
                "apiVersion": "v1", "kind": "Service", "metadata": {"name": "lemonade"},
                "spec": {"type": "LoadBalancer", "ports": [{"name": "https", "port": 13310}]}
            })),
        )
        .await
        .unwrap();
    let dir = std::env::temp_dir().join(&namespace);
    fs::create_dir_all(dir.join("l8s")).unwrap();
    fs::write(dir.join("l8s/config.json"), r#"{"k3s": "created"}"#).unwrap();
    let env = Command::new(env!("CARGO_BIN_EXE_l8s"))
        .args(["env", "--shell", "sh", "--ca", "ca.pem", "-n", &namespace])
        .env("L8S_KUBECONFIG", &path)
        .env("XDG_CONFIG_HOME", &dir)
        .env_remove("L8S_GATEWAY_URL")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // As ServiceLB does, a few seconds after the install.
    tokio::time::sleep(Duration::from_secs(3)).await;
    services
        .patch_status(
            "lemonade",
            &PatchParams::default(),
            &Patch::Merge(json!({"status": {"loadBalancer": {"ingress": [{"ip": "192.0.2.10"}]}}})),
        )
        .await
        .unwrap();
    let output = env.wait_with_output().unwrap();
    namespaces
        .delete(&namespace, &DeleteParams::default())
        .await
        .unwrap();
    fs::remove_dir_all(&dir).unwrap();

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stdout.contains("localhost"), "{stdout}");
    // The address arrived, so l8s env goes on to check it against the gateway's certificate.
    assert!(
        stderr.contains("reading Deployment lemonade-gateway"),
        "{stderr}"
    );
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "needs a test cluster in L8S_KUBECONFIG"]
async fn logs_previous_prints_the_log_of_the_container_before_a_restart() {
    let (path, client) = test_cluster().await;
    let namespace = format!("l8s-cli-previous-{}", std::process::id());
    let namespaces = make_namespace(&client, &namespace).await;
    let pins = fs::read_to_string(
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.github/pins/Dockerfile"),
    )
    .unwrap();
    let busybox = pins
        .split_whitespace()
        .find(|word| word.starts_with("docker.io/library/busybox:"))
        .unwrap();
    let pods = Api::<Pod>::namespaced(client, &namespace);
    pods.create(
        &PostParams::default(),
        &serde_json::from_value(json!({
            "metadata": {"name": "lemonade-0", "labels": {
                "app.kubernetes.io/name": "l8s",
                "app.kubernetes.io/instance": "lemonade",
                "app.kubernetes.io/component": "lemonade"
            }},
            "spec": {
                "containers": [{
                    "name": "lemonade",
                    "image": busybox,
                    "command": ["sh", "-c", "if [ -e /run/ran ]; then echo second run; exec sleep 600; fi; touch /run/ran; echo first run; exit 1"],
                    "volumeMounts": [{"name": "run", "mountPath": "/run"}]
                }],
                "volumes": [{"name": "run", "emptyDir": {}}],
                "terminationGracePeriodSeconds": 0
            }
        }))
        .unwrap(),
    )
    .await
    .unwrap();
    let restarted = await_condition(pods, "lemonade-0", |pod: Option<&Pod>| {
        pod.and_then(|p| {
            p.status
                .as_ref()?
                .container_statuses
                .as_ref()?
                .first()
                .cloned()
        })
        .is_some_and(|c| c.restart_count > 0 && c.ready)
    });
    tokio::time::timeout(Duration::from_secs(120), restarted)
        .await
        .unwrap()
        .unwrap();
    let logs = |previous: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_l8s"))
            .args(["logs", "lemonade", "-n", &namespace])
            .args(previous)
            .env("L8S_KUBECONFIG", &path)
            .output()
            .unwrap()
    };
    let (now, before) = (logs(&[]), logs(&["--previous"]));
    namespaces
        .delete(&namespace, &DeleteParams::default())
        .await
        .unwrap();

    assert_eq!(String::from_utf8_lossy(&now.stdout), "second run\n");
    assert_eq!(
        String::from_utf8_lossy(&before.stdout),
        "first run\n",
        "{}",
        String::from_utf8_lossy(&before.stderr)
    );
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "needs a test cluster in L8S_KUBECONFIG"]
async fn status_lists_a_release_of_replicas_with_no_lemonade_as_installed() {
    let path = std::env::var("L8S_KUBECONFIG")
        .expect("set L8S_KUBECONFIG to the test cluster's kubeconfig");
    let config = Config::from_custom_kubeconfig(
        Kubeconfig::read_from(&path).unwrap(),
        &KubeConfigOptions::default(),
    )
    .await
    .unwrap();
    let client = Client::try_from(config).unwrap();
    let apply = PatchParams::apply("l8s-cli-test").force();
    define_kinds(client.clone(), &apply).await;
    let namespace = format!("l8s-cli-replicas-{}", std::process::id());
    let namespaces = Api::<Namespace>::all(client.clone());
    namespaces
        .patch(
            &namespace,
            &apply,
            &Patch::Apply(
                json!({"apiVersion": "v1", "kind": "Namespace", "metadata": {"name": namespace}}),
            ),
        )
        .await
        .unwrap();
    let labels = json!({
        "app.kubernetes.io/name": "l8s", "app.kubernetes.io/instance": "lemonade",
        "app.kubernetes.io/component": "replica", "l8s.lemonade-server.ai/engine": "chat"
    });
    let objects = [
        json!({
            "apiVersion": "apps/v1", "kind": "Deployment",
            "metadata": {"name": "lemonade-replica-chat", "labels": labels},
            "spec": {
                "replicas": 0,
                "selector": {"matchLabels": labels},
                "template": {"metadata": {"labels": labels},
                             "spec": {"containers": [{"name": "server", "image": "example.com/server:test"}]}}
            }
        }),
        json!({
            "apiVersion": "l8s.lemonade-server.ai/v1alpha1", "kind": "Model",
            "metadata": {"name": "lemonade-qwen3-replica"},
            "spec": {"name": "Qwen3-0.6B-Replica", "recipe": "llama-server", "engine": "replica",
                     "routes": ["/v1/chat/completions"], "approvedFor": [],
                     "checkpoints": {"main": {"checkpoint": "unsloth/Qwen3-0.6B-GGUF:Q4_0",
                                              "files": {"Qwen3-0.6B-Q4_0.gguf": "ab".repeat(32)}}}}
        }),
        json!({
            "apiVersion": "l8s.lemonade-server.ai/v1alpha1", "kind": "ModelDeployment",
            "metadata": {"name": "lemonade-chat-0f20ec7b", "labels": {"l8s.lemonade-server.ai/engine": "chat"}},
            "spec": {"node": "host-1", "model": "lemonade-qwen3-replica", "trustedFor": [],
                     "engineService": {"name": "lemonade-replica-chat"}, "slots": 1}
        }),
    ];
    for object in objects {
        let object: DynamicObject = serde_json::from_value(object).unwrap();
        let types = object.types.clone().unwrap();
        let gvk = GroupVersionKind::try_from(&types).unwrap();
        let api: Api<DynamicObject> =
            Api::namespaced_with(client.clone(), &namespace, &ApiResource::from_gvk(&gvk));
        api.patch(&object.name_any(), &apply, &Patch::Apply(&object))
            .await
            .unwrap();
    }
    let output = Command::new(env!("CARGO_BIN_EXE_l8s"))
        .args(["status", "-n", &namespace])
        .env("L8S_KUBECONFIG", &path)
        .env("XDG_CONFIG_HOME", std::env::temp_dir().join(&namespace))
        .output()
        .unwrap();
    namespaces
        .delete(&namespace, &DeleteParams::default())
        .await
        .unwrap();

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!stdout.contains("not installed"), "{stdout}");
    assert!(
        stdout
            .lines()
            .any(|l| l.starts_with("Replica chat") && l.contains("0/0")),
        "{stdout}"
    );
    let engine = stdout
        .lines()
        .find(|l| l.starts_with("lemonade-chat-0f20ec7b"))
        .unwrap_or_else(|| panic!("{stdout}"));
    let columns: Vec<&str> = engine.split_whitespace().collect();
    assert_eq!(
        columns.get(1..7),
        Some(&["host-1", "Qwen3-0.6B-Replica", "public", "-", "no", "?/1"][..]),
        "{stdout}"
    );
}
