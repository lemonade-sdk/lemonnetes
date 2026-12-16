//! The chart's hook Jobs that hold Kubernetes rights, run from the gateway's image with no shell:
//! `stop` and `start` scale Lemonade's Deployments, and `volume` makes the models' volume before an
//! install's download.

use std::process::ExitCode;
use std::time::Duration;

use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::core::v1::{PersistentVolumeClaim, Pod};
use kube::api::{ListParams, Patch, PatchParams, PostParams};
use kube::{Api, Client};
use serde_json::json;

const POLL: Duration = Duration::from_secs(1);

/// Runs `command` with `args` where the pod's service account reaches, printing its `l8s:` lines,
/// and fails on any error.
pub fn run(command: &str, args: &[String]) -> ExitCode {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            println!("l8s: {command} couldn't start: {error}");
            return ExitCode::FAILURE;
        }
    };
    let ran = runtime.block_on(async {
        let client = Client::try_default().await.map_err(|e| e.to_string())?;
        let namespace = client.default_namespace().to_owned();
        match command {
            "stop" => stop(client, &namespace, args).await,
            "start" => start(client, &namespace, args).await,
            "volume" => {
                let claim = std::env::var("CLAIM").map_err(|_| "CLAIM is unset".to_owned())?;
                volume(client, &namespace, &claim).await
            }
            _ => Err(format!("no command {command}")),
        }
    });
    match ran {
        Ok(lines) => {
            for line in lines {
                println!("l8s: {line}");
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            println!("l8s: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Scales each of the Deployments `names` to none, then waits until none of its pods is left,
/// terminating ones included, which the status counts only with the
/// `DeploymentReplicaSetTerminatingReplicas` feature gate. A Deployment that isn't there yet, as for
/// a host an upgrade adds or a tool that runs Helm's hooks before its resources, has nothing to stop.
pub async fn stop(
    client: Client,
    namespace: &str,
    names: &[String],
) -> Result<Vec<String>, String> {
    let deployments: Api<Deployment> = Api::namespaced(client.clone(), namespace);
    let pods: Api<Pod> = Api::namespaced(client, namespace);
    let mut lines = Vec::new();
    let mut stopped = false;
    for name in names {
        let Some(deployment) = deployments
            .get_opt(name)
            .await
            .map_err(|e| format!("the API server answered {e} for {name}"))?
        else {
            lines.push(format!("{name} isn't there yet, so nothing stops"));
            continue;
        };
        deployments
            .patch_scale(
                name,
                &PatchParams::default(),
                &Patch::Merge(json!({"spec": {"replicas": 0}})),
            )
            .await
            .map_err(|e| format!("scaling {name} to none: {e}"))?;
        let selector = selector(&deployment)?;
        loop {
            let deployment = deployments
                .get(name)
                .await
                .map_err(|e| format!("reading {name}: {e}"))?;
            let left = pods
                .list(&ListParams::default().labels(&selector))
                .await
                .map_err(|e| format!("listing {name}'s pods: {e}"))?
                .items
                .len();
            if scaled_down(&deployment) && left == 0 {
                break;
            }
            tokio::time::sleep(POLL).await;
        }
        stopped = true;
    }
    if stopped {
        lines.push("Lemonade stopped for the download".to_owned());
    }
    Ok(lines)
}

/// Scales each of the Deployments `names` to one.
pub async fn start(
    client: Client,
    namespace: &str,
    names: &[String],
) -> Result<Vec<String>, String> {
    let deployments: Api<Deployment> = Api::namespaced(client, namespace);
    for name in names {
        deployments
            .patch_scale(
                name,
                &PatchParams::default(),
                &Patch::Merge(json!({"spec": {"replicas": 1}})),
            )
            .await
            .map_err(|e| format!("scaling {name} to one: {e}"))?;
    }
    Ok(vec!["Lemonade started again".to_owned()])
}

/// Makes the volume `claim`, a `PersistentVolumeClaim` as JSON, unless it's there already.
pub async fn volume(client: Client, namespace: &str, claim: &str) -> Result<Vec<String>, String> {
    let claim: PersistentVolumeClaim =
        serde_json::from_str(claim).map_err(|e| format!("CLAIM: {e}"))?;
    let name = claim.metadata.name.clone().unwrap_or_default();
    let made = Api::<PersistentVolumeClaim>::namespaced(client, namespace)
        .create(&PostParams::default(), &claim)
        .await;
    Ok(vec![made_or_there(&name, made.map(drop))?])
}

/// The labels the pods of `deployment` carry, as a label selector.
fn selector(deployment: &Deployment) -> Result<String, String> {
    let labels = deployment
        .spec
        .selector
        .match_labels
        .as_ref()
        .filter(|labels| !labels.is_empty())
        .ok_or("the Deployment selects its pods by no labels")?;
    Ok(labels
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join(","))
}

/// Whether `deployment`'s controller has seen its latest spec and runs no replica of it.
fn scaled_down(deployment: &Deployment) -> bool {
    let Some(status) = &deployment.status else {
        return false;
    };
    status.observed_generation.unwrap_or(0) >= deployment.metadata.generation.unwrap_or(0)
        && status.replicas.unwrap_or(0) == 0
}

/// What creating the volume `name` came to: made, there already, or the API server's refusal.
fn made_or_there(name: &str, made: Result<(), kube::Error>) -> Result<String, String> {
    match made {
        Ok(()) => Ok(format!("made the volume {name}")),
        Err(kube::Error::Api(status)) if status.code == 409 => {
            Ok(format!("the volume {name} is there already"))
        }
        Err(kube::Error::Api(status)) => Err(format!(
            "the API server answered {} for {name}: {}",
            status.code, status.message
        )),
        Err(error) => Err(format!("making the volume {name}: {error}")),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use k8s_openapi::api::apps::v1::{DeploymentSpec, DeploymentStatus};
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::{LabelSelector, ObjectMeta};
    use kube::core::Status;

    use super::*;

    fn deployment(generation: i64, observed: i64, replicas: Option<i32>) -> Deployment {
        Deployment {
            metadata: ObjectMeta {
                generation: Some(generation),
                ..ObjectMeta::default()
            },
            spec: DeploymentSpec {
                selector: LabelSelector {
                    match_labels: Some(BTreeMap::from([
                        ("app.kubernetes.io/name".to_owned(), "l8s".to_owned()),
                        ("l8s.lemonade-server.ai/host".to_owned(), "a".to_owned()),
                    ])),
                    ..LabelSelector::default()
                },
                ..DeploymentSpec::default()
            },
            status: Some(DeploymentStatus {
                observed_generation: Some(observed),
                replicas,
                ..DeploymentStatus::default()
            }),
        }
    }

    #[test]
    fn a_deployment_is_scaled_down_once_its_controller_saw_the_scale_and_runs_no_replica() {
        assert!(scaled_down(&deployment(3, 3, None)));
        assert!(scaled_down(&deployment(3, 3, Some(0))));
        assert!(scaled_down(&deployment(3, 4, Some(0))));
        // The controller hasn't seen the scale yet, so its count is the old spec's.
        assert!(!scaled_down(&deployment(4, 3, Some(0))));
        assert!(!scaled_down(&deployment(3, 3, Some(1))));
        assert!(!scaled_down(&Deployment {
            status: None,
            ..deployment(3, 3, None)
        }));
    }

    #[test]
    fn pods_are_found_by_the_deployment_s_own_selector() {
        assert_eq!(
            selector(&deployment(1, 1, None)).unwrap(),
            "app.kubernetes.io/name=l8s,l8s.lemonade-server.ai/host=a"
        );
        let unselected = Deployment {
            spec: DeploymentSpec::default(),
            ..deployment(1, 1, None)
        };
        assert!(selector(&unselected).is_err());
    }

    fn refused(code: u16, message: &str) -> Result<(), kube::Error> {
        Err(kube::Error::Api(Box::new(Status {
            code,
            message: message.to_owned(),
            ..Status::default()
        })))
    }

    #[test]
    fn a_volume_made_or_there_already_succeeds_and_any_other_answer_fails_with_it() {
        assert_eq!(
            made_or_there("lemonade-models", Ok(())).unwrap(),
            "made the volume lemonade-models"
        );
        assert_eq!(
            made_or_there("lemonade-models", refused(409, "already exists")).unwrap(),
            "the volume lemonade-models is there already"
        );
        assert_eq!(
            made_or_there(
                "lemonade-models",
                refused(403, "the volume Job makes only lemonade-models, at 100Gi")
            )
            .unwrap_err(),
            "the API server answered 403 for lemonade-models: the volume Job makes only lemonade-models, at 100Gi"
        );
    }
}
