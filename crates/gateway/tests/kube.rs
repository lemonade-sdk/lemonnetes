//! The hook Jobs' commands on a real API server; ignored by default. Run with
//!
//!     L8S_KUBECONFIG=<a test cluster's kubeconfig> cargo test -p gateway --test kube -- --ignored
//!
//! Each test works in its own new namespace `l8s-test-*`, deleted at the end.

use std::time::Duration;

use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use gateway::jobs;
use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::core::v1::{Namespace, PersistentVolumeClaim, Pod};
use kube::api::{DeleteParams, ListParams, PostParams};
use kube::config::{KubeConfigOptions, Kubeconfig};
use kube::runtime::wait::await_condition;
use kube::{Api, Client, Config};
use serde_json::json;

const WAIT: Duration = Duration::from_secs(120);

/// A client of the test cluster, and a new namespace of its own.
async fn namespace() -> (Client, String) {
    let path = std::env::var("L8S_KUBECONFIG").expect("set L8S_KUBECONFIG to the test cluster's kubeconfig");
    let config = Config::from_custom_kubeconfig(Kubeconfig::read_from(&path).unwrap(), &KubeConfigOptions::default())
        .await
        .unwrap();
    let client = Client::try_from(config).unwrap();
    let mut bytes = [0u8; 4];
    SystemRandom::new().fill(&mut bytes).unwrap();
    let name = format!("l8s-test-jobs-{:08x}", u32::from_be_bytes(bytes));
    Api::<Namespace>::all(client.clone())
        .create(
            &PostParams::default(),
            &serde_json::from_value(json!({"metadata": {"name": name}})).unwrap(),
        )
        .await
        .unwrap();
    (client, name)
}

async fn delete(client: Client, namespace: &str) {
    Api::<Namespace>::all(client)
        .delete(namespace, &DeleteParams::default())
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "needs a Kubernetes API server (L8S_KUBECONFIG)"]
async fn stop_scales_lemonade_to_none_and_returns_once_its_last_pod_is_gone_and_start_scales_it_back() {
    let (client, namespace) = namespace().await;
    let deployments: Api<Deployment> = Api::namespaced(client.clone(), &namespace);
    let labels = json!({"app.kubernetes.io/name": "l8s", "app.kubernetes.io/component": "lemonade"});
    deployments
        .create(
            &PostParams::default(),
            &serde_json::from_value(json!({
                "metadata": {"name": "lemonade"},
                "spec": {
                    "replicas": 1,
                    "selector": {"matchLabels": labels},
                    "template": {
                        "metadata": {"labels": labels},
                        "spec": {
                            // A pod that takes a while to go, as Lemonade's engines do.
                            "terminationGracePeriodSeconds": 5,
                            "containers": [{
                                "name": "lemonade",
                                // Every kind node holds its sandbox image, so nothing is pulled.
                                "image": "registry.k8s.io/pause:3.10",
                                "imagePullPolicy": "IfNotPresent",
                            }],
                        },
                    },
                },
            }))
            .unwrap(),
        )
        .await
        .unwrap();
    tokio::time::timeout(
        WAIT,
        await_condition(deployments.clone(), "lemonade", |d: Option<&Deployment>| {
            d.and_then(|d| d.status.as_ref()).and_then(|s| s.ready_replicas) == Some(1)
        }),
    )
    .await
    .unwrap()
    .unwrap();
    let names = ["lemonade".to_owned(), "lemonade-new-host".to_owned()];
    let stopped = tokio::time::timeout(WAIT, jobs::stop(client.clone(), &namespace, &names))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        stopped,
        [
            "lemonade-new-host isn't there yet, so nothing stops",
            "Lemonade stopped for the download"
        ]
    );
    let left = Api::<Pod>::namespaced(client.clone(), &namespace)
        .list(&ListParams::default())
        .await
        .unwrap()
        .items;
    assert!(left.is_empty(), "{left:?}");
    assert_eq!(deployments.get("lemonade").await.unwrap().spec.replicas, Some(0));
    let started = jobs::start(client.clone(), &namespace, &names[..1]).await.unwrap();
    assert_eq!(started, ["Lemonade started again"]);
    assert_eq!(deployments.get("lemonade").await.unwrap().spec.replicas, Some(1));
    delete(client, &namespace).await;
}

#[tokio::test]
#[ignore = "needs a Kubernetes API server (L8S_KUBECONFIG)"]
async fn stop_with_no_lemonade_there_yet_stops_nothing_and_succeeds() {
    let (client, namespace) = namespace().await;
    let stopped = jobs::stop(client.clone(), &namespace, &["lemonade".to_owned()])
        .await
        .unwrap();
    assert_eq!(stopped, ["lemonade isn't there yet, so nothing stops"]);
    delete(client, &namespace).await;
}

#[tokio::test]
#[ignore = "needs a Kubernetes API server (L8S_KUBECONFIG)"]
async fn volume_makes_the_claim_once_then_finds_it_there_and_fails_on_a_refusal() {
    let (client, namespace) = namespace().await;
    let claim = json!({
        "apiVersion": "v1",
        "kind": "PersistentVolumeClaim",
        "metadata": {
            "name": "lemonade-models",
            "annotations": {"meta.helm.sh/release-name": "lemonade", "meta.helm.sh/release-namespace": namespace},
        },
        "spec": {"accessModes": ["ReadWriteOnce"], "resources": {"requests": {"storage": "1Gi"}}},
    })
    .to_string();
    assert_eq!(
        jobs::volume(client.clone(), &namespace, &claim).await.unwrap(),
        ["made the volume lemonade-models"]
    );
    assert_eq!(
        jobs::volume(client.clone(), &namespace, &claim).await.unwrap(),
        ["the volume lemonade-models is there already"]
    );
    let made = Api::<PersistentVolumeClaim>::namespaced(client.clone(), &namespace)
        .get("lemonade-models")
        .await
        .unwrap();
    assert_eq!(
        made.metadata
            .annotations
            .unwrap_or_default()
            .get("meta.helm.sh/release-name")
            .map(String::as_str),
        Some("lemonade")
    );
    let managers: Vec<_> = made
        .metadata
        .managed_fields
        .unwrap_or_default()
        .into_iter()
        .filter_map(|entry| entry.manager)
        .collect();
    assert!(
        managers.iter().any(|m| m == "l8s-volume") && !managers.iter().any(|m| m == "unknown"),
        "{managers:?}"
    );
    // A size the API server refuses, as the chart's admission policy refuses any but its own.
    let refused = json!({
        "apiVersion": "v1",
        "kind": "PersistentVolumeClaim",
        "metadata": {"name": "lemonade-other"},
        "spec": {"accessModes": ["ReadWriteOnce"], "resources": {"requests": {"storage": "-1Gi"}}},
    })
    .to_string();
    let error = jobs::volume(client.clone(), &namespace, &refused).await.unwrap_err();
    let said = r#"the API server answered 422 for lemonade-other: PersistentVolumeClaim "lemonade-other" is invalid"#;
    assert!(error.starts_with(said), "{error}");
    delete(client, &namespace).await;
}
