//! Tests against a real Home Assistant instance.
//!
//! They are ignored by default. Start the instance and run them with:
//!
//! ```sh
//! eval "$(tests/ha/setup.sh)"
//! cargo test --test live_test -- --ignored --test-threads=1
//! ```
//!
//! `HASS_URL` defaults to `ws://localhost:8123/api/websocket`; `HASS_TOKEN` is
//! required. The restart test lives in `live_restart_test.rs`, because it
//! restarts the shared instance.

mod live;

use hass_rs::{HassError, ReconnectOptions};
use live::{connect, toggle_and_wait, url, TEST_ENTITY};
use std::time::Duration;
use tokio::time::timeout;

#[tokio::test]
#[ignore = "needs a running Home Assistant, see tests/ha/setup.sh"]
async fn auth_and_ping() {
    let client = connect().await;
    client.ping().await.expect("ping failed");
}

#[tokio::test]
#[ignore = "needs a running Home Assistant, see tests/ha/setup.sh"]
async fn invalid_token_is_rejected() {
    let client = hass_rs::HassClient::new_with_options(&url(), ReconnectOptions::disabled())
        .await
        .expect("failed to connect");
    let err = client
        .auth_with_longlivedtoken("not-a-valid-token")
        .await
        .expect_err("an invalid token was accepted");
    assert!(
        matches!(err, HassError::AuthenticationFailed(_)),
        "unexpected error: {err:?}"
    );
}

#[tokio::test]
#[ignore = "needs a running Home Assistant, see tests/ha/setup.sh"]
async fn get_config() {
    let config = connect().await.get_config().await.expect("get_config");
    assert_eq!(config.location_name, "hass-rs test");
    assert_eq!(config.time_zone, "UTC");
    assert!(config.components.iter().any(|c| c == "input_boolean"));
}

#[tokio::test]
#[ignore = "needs a running Home Assistant, see tests/ha/setup.sh"]
async fn get_states() {
    let states = connect().await.get_states().await.expect("get_states");
    assert!(
        states.iter().any(|s| s.entity_id == TEST_ENTITY),
        "{TEST_ENTITY} not found in the states"
    );
}

#[tokio::test]
#[ignore = "needs a running Home Assistant, see tests/ha/setup.sh"]
async fn get_services() {
    let services = connect().await.get_services().await.expect("get_services");
    let input_boolean = services
        .0
        .get("input_boolean")
        .expect("no input_boolean services");
    assert!(input_boolean.contains_key("toggle"));
}

#[tokio::test]
#[ignore = "needs a running Home Assistant, see tests/ha/setup.sh"]
async fn get_panels() {
    connect().await.get_panels().await.expect("get_panels");
}

#[tokio::test]
#[ignore = "needs a running Home Assistant, see tests/ha/setup.sh"]
async fn get_registries() {
    let client = connect().await;
    client
        .get_area_registry_list()
        .await
        .expect("get_area_registry_list");
    client
        .get_device_registry_list()
        .await
        .expect("get_device_registry_list");
    let entities = client
        .get_entity_registry_list()
        .await
        .expect("get_entity_registry_list");
    assert!(
        entities.iter().any(|e| e.entity_id == TEST_ENTITY),
        "{TEST_ENTITY} not found in the entity registry"
    );
}

#[tokio::test]
#[ignore = "needs a running Home Assistant, see tests/ha/setup.sh"]
async fn list_issues() {
    connect().await.list_issues().await.expect("list_issues");
}

#[tokio::test]
#[ignore = "needs a running Home Assistant, see tests/ha/setup.sh"]
async fn call_service_fails_for_unknown_service() {
    let err = connect()
        .await
        .call_service(
            "input_boolean".to_owned(),
            "no_such_service".to_owned(),
            None,
        )
        .await
        .expect_err("an unknown service succeeded");
    assert!(
        matches!(err, HassError::ResponseError(_)),
        "unexpected error: {err:?}"
    );
}

#[tokio::test]
#[ignore = "needs a running Home Assistant, see tests/ha/setup.sh"]
async fn call_service_emits_state_changed() {
    let client = connect().await;
    let mut events = client
        .subscribe_event("state_changed")
        .await
        .expect("subscribe_event");
    toggle_and_wait(&client, &mut events).await;
}

#[tokio::test]
#[ignore = "needs a running Home Assistant, see tests/ha/setup.sh"]
async fn unsubscribe_stops_events() {
    let client = connect().await;
    let mut events = client
        .subscribe_event("state_changed")
        .await
        .expect("subscribe_event");
    let event = toggle_and_wait(&client, &mut events).await;

    client
        .unsubscribe_event(event.id)
        .await
        .expect("unsubscribe_event");

    // The receiver ends once the subscription is gone.
    let next = timeout(Duration::from_secs(5), events.recv())
        .await
        .expect("the receiver did not end after unsubscribing");
    assert!(next.is_none(), "an event arrived after unsubscribing");

    // Unsubscribing twice is an error reported by Home Assistant.
    assert!(client.unsubscribe_event(event.id).await.is_err());
}
