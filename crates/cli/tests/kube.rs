//! l8s on a real API server; ignored by default. Run with
//!
//!     L8S_KUBECONFIG=<a test cluster's kubeconfig> cargo test -p cli --test kube -- --ignored

use std::fs;
use std::process::Command;
use std::time::Duration;

use control::crd;
use k8s_openapi::api::core::v1::{Namespace, Service};
use k8s_openapi::api::rbac::v1::{ClusterRole, ClusterRoleBinding};
use k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition;
use kube::api::{DeleteParams, Patch, PatchParams};
use kube::config::{KubeConfigOptions, Kubeconfig};
use kube::runtime::wait::{await_condition, conditions};
use kube::{Api, Client, Config, ResourceExt};
use serde_json::{Value, json};

const READER: &str = "l8s-cli-test-reader";

#[tokio::test(flavor = "current_thread")]
#[ignore = "needs a test cluster in L8S_KUBECONFIG"]
async fn status_reports_a_refused_list_instead_of_no_engines() {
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
    let crds = Api::<CustomResourceDefinition>::all(client.clone());
    for definition in crd::definitions() {
        let name = definition.name_any();
        crds.patch(&name, &apply, &Patch::Apply(definition))
            .await
            .unwrap();
        let established = await_condition(crds.clone(), &name, conditions::is_crd_established());
        tokio::time::timeout(Duration::from_secs(30), established)
            .await
            .unwrap()
            .unwrap();
    }
    let namespace = format!("l8s-cli-test-{}", std::process::id());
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
    let namespace = format!("l8s-cli-port-{}", std::process::id());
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

#[test]
#[ignore = "needs a test cluster in L8S_KUBECONFIG"]
fn install_refuses_to_install_k3s_over_a_cluster_on_other_networks() {
    let path = std::env::var("L8S_KUBECONFIG")
        .expect("set L8S_KUBECONFIG to the test cluster's kubeconfig");
    let dir = std::env::temp_dir().join(format!("l8s-cli-networks-{}", std::process::id()));
    fs::create_dir_all(dir.join("config/l8s")).unwrap();
    fs::copy(&path, dir.join("config/l8s/kubeconfig")).unwrap();
    // A cache that's a file stops the plan at its first download, before any root step, should
    // the check let it through.
    fs::write(dir.join("cache"), "").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_l8s"))
        .args(["install", "--cpu", "--chart", "deploy/chart/lemonnetes"])
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("XDG_CACHE_HOME", dir.join("cache"))
        .env("USER", "alice")
        .env_remove("KUBECONFIG")
        .env_remove("L8S_KUBECONFIG")
        .env_remove("L8S_CONTEXT")
        .output()
        .unwrap();
    fs::remove_dir_all(&dir).unwrap();

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    let (steps, refusal) = stderr
        .split_once("\nl8s: the cluster at ")
        .unwrap_or_default();
    assert_eq!(
        steps,
        "l8s: [check] stop if a cluster already answers at the kubeconfig with pods outside 198.18.0.0/16 or Services outside 198.19.0.0/17",
        "{stderr}"
    );
    assert!(
        refusal.contains("outside 198.18.0.0/16 and 198.19.0.0/17"),
        "{stderr}"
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
        stdout.contains("helm upgrade --install lemonade deploy/chart/lemonnetes "),
        "{stdout}"
    );
}
