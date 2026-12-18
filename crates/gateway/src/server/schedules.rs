//! Requests taking the last places in their engines' admission, under many schedules of the
//! gateway's locks.

use std::sync::Arc;
use std::time::Duration;

use control::{Candidate, Control, DEFAULT_MAX_SESSION_LIFETIME, Stores};
use kube::runtime::reflector;
use shuttle::scheduler::RandomScheduler;
use shuttle::{Config, Runner, thread};
use tokio::sync::Semaphore;

use super::{Gateway, Placed};

const SCHEDULES: usize = 10_000;
const ENGINES: [&str; 2] = ["engine-a", "engine-b"];

#[test]
fn requests_racing_for_the_last_places_take_one_on_each_engine_and_no_more() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let entered = runtime.enter();
    let client =
        kube::Client::try_from(kube::Config::new("http://127.0.0.1:1".parse().unwrap())).unwrap();
    drop(entered);
    let control = Control::new(
        Stores {
            users: reflector::store().0,
            sessions: reflector::store().0,
            models: reflector::store().0,
            deployments: reflector::store().0,
            nodes: reflector::store().0,
            endpoint_slices: reflector::store().0,
            tools: reflector::store().0,
        },
        kube::Api::namespaced(client, "lemonade"),
        "lemonade",
        DEFAULT_MAX_SESSION_LIFETIME,
    );
    let candidates: Arc<[Candidate]> = ENGINES
        .iter()
        .enumerate()
        .map(|(i, engine)| Candidate {
            deployment: (*engine).to_owned(),
            model: "model".to_owned(),
            model_created: None,
            node: format!("node-{i}"),
            endpoint: format!("192.0.2.{}:8000", i + 1),
            thinking: None,
            replica: false,
            slots: None,
        })
        .collect();
    let mut config = Config::new();
    config.stack_size = 1 << 20;
    Runner::new(RandomScheduler::new(SCHEDULES), config).run(move || {
        let _entered = runtime.enter();
        let gateway = Arc::new(Gateway::new(
            control.clone(),
            Some("lemonade-key".to_owned()),
            1 << 20,
            Duration::from_secs(60),
            1,
        ));
        for engine in ENGINES {
            gateway.engines.lock().insert(
                engine.to_owned(),
                (Arc::new(Semaphore::new(1)), Arc::new(Semaphore::new(1)), 1),
            );
        }
        let requests: Vec<_> = (0..3)
            .map(|i| {
                let (gateway, candidates) = (gateway.clone(), candidates.clone());
                thread::spawn(
                    move || match gateway.admit(&format!("session-{i}"), &candidates) {
                        Placed::Admitted {
                            candidate, place, ..
                        } => Some((candidate.deployment, place)),
                        Placed::Busy => None,
                        Placed::Nowhere => panic!("the request has candidates"),
                    },
                )
            })
            .collect();
        let placed: Vec<_> = requests.into_iter().map(|r| r.join().unwrap()).collect();
        let mut on: Vec<&str> = placed
            .iter()
            .flatten()
            .map(|(deployment, _)| deployment.as_str())
            .collect();
        on.sort_unstable();
        assert_eq!(on, ENGINES, "each engine admits its last place, once");
    });
}
