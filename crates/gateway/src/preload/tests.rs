use std::time::Duration;

use control::{ErrorCode, KeyHash, Name};

use crate::harness::*;

#[tokio::test]
async fn each_ready_engine_is_loaded_once_ahead_of_its_first_request() {
    let (control, _sessions, engine) = control();
    let (gateway, engine) = gateway_and_engine(control, engine);
    let asked_again = lemonade(engine);
    gateway.preload_once().await;
    for _ in 0..50 {
        if !asked_again.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    gateway.preload_once().await;
    gateway.preload_once().await;
    assert_eq!(
        *asked_again.lock().unwrap(),
        ["user.engine-finance"],
        "once"
    );
}

#[tokio::test]
async fn an_engine_is_ready_once_its_lemonade_lists_it_as_registered() {
    let (control, _sessions, engine) = control();
    control.registrations([]);
    let (gateway, engine) = gateway_and_engine(control.clone(), engine);
    lemonade(engine);
    let model = Name::new("Qwen3-0.6B").unwrap();
    assert_eq!(
        control
            .open_request(&KeyHash::of(KEY), Some(&model))
            .unwrap_err()
            .code,
        ErrorCode::NotReady
    );
    gateway.preload_once().await;
    assert_eq!(
        control
            .open_request(&KeyHash::of(KEY), Some(&model))
            .unwrap()
            .unready,
        Vec::<String>::new()
    );
}
