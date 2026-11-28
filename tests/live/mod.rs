//! Helpers shared by the tests that run against a real Home Assistant.
#![allow(dead_code)]

use hass_rs::{HassClient, ReconnectOptions, WSEvent};
use std::time::Duration;
use tokio::sync::mpsc::Receiver;
use tokio::time::{timeout, Instant};

/// The `input_boolean` defined in `tests/ha/configuration.yaml`.
pub const TEST_ENTITY: &str = "input_boolean.hass_rs_test";

pub fn url() -> String {
    std::env::var("HASS_URL").unwrap_or_else(|_| "ws://localhost:8123/api/websocket".to_owned())
}

pub fn token() -> String {
    std::env::var("HASS_TOKEN").expect("HASS_TOKEN is not set, run tests/ha/setup.sh")
}

/// A connected and authenticated client.
pub async fn connect() -> HassClient {
    connect_with(ReconnectOptions::default()).await
}

pub async fn connect_with(options: ReconnectOptions) -> HassClient {
    let client = HassClient::new_with_options(&url(), options)
        .await
        .expect("failed to connect to Home Assistant");
    client
        .auth_with_longlivedtoken(&token())
        .await
        .expect("failed to authenticate");
    client
}

/// Toggle the test entity and wait for its `state_changed` event.
pub async fn toggle_and_wait(client: &HassClient, events: &mut Receiver<WSEvent>) -> WSEvent {
    client
        .call_service(
            "input_boolean".to_owned(),
            "toggle".to_owned(),
            Some(serde_json::json!({ "entity_id": TEST_ENTITY })),
        )
        .await
        .expect("call_service input_boolean.toggle");
    next_event_for(events, TEST_ENTITY, Duration::from_secs(10)).await
}

/// The next event about `entity_id`, skipping events of other entities.
pub async fn next_event_for(
    events: &mut Receiver<WSEvent>,
    entity_id: &str,
    within: Duration,
) -> WSEvent {
    let deadline = Instant::now() + within;
    loop {
        let event = timeout(deadline - Instant::now(), events.recv())
            .await
            .unwrap_or_else(|_| panic!("no state_changed event for {entity_id} within {within:?}"))
            .expect("the event receiver ended");
        if event.event.data.entity_id.as_deref() == Some(entity_id) {
            let new_state = event.event.data.new_state.as_ref().expect("no new_state");
            assert!(matches!(new_state.state.as_str(), "on" | "off"));
            return event;
        }
    }
}
