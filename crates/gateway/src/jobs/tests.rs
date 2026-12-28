use k8s_openapi::api::apps::v1::DeploymentSpec;
use kube::core::Status;

use super::*;

fn deployment(generation: i64, observed: i64, replicas: Option<i32>) -> Deployment {
    serde_json::from_value(json!({
        "metadata": {"generation": generation},
        "spec": {
            "selector": {"matchLabels": {"app.kubernetes.io/name": "l8s", "l8s.lemonade-server.ai/host": "a"}},
            "template": {},
        },
        "status": {"observedGeneration": observed, "replicas": replicas},
    }))
    .unwrap()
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

#[test]
fn a_volume_made_or_there_already_succeeds_and_any_other_answer_fails_with_it() {
    let refused = |code, message: &str| -> Result<(), kube::Error> {
        Err(kube::Error::Api(Box::new(Status {
            code,
            message: message.to_owned(),
            ..Status::default()
        })))
    };
    for (answer, said) in [
        (Ok(()), Ok("made the volume lemonade-models")),
        (
            refused(409, "already exists"),
            Ok("the volume lemonade-models is there already"),
        ),
        (
            refused(403, "the volume Job makes only lemonade-models, at 100Gi"),
            Err(
                "the API server answered 403 for lemonade-models: the volume Job makes only lemonade-models, at 100Gi",
            ),
        ),
    ] {
        let said = said.map(str::to_owned).map_err(str::to_owned);
        assert_eq!(made_or_there("lemonade-models", answer), said);
    }
}
