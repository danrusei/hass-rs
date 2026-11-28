//! Restarts a real Home Assistant and checks that the client recovers on its
//! own: it reconnects, re-authenticates and keeps delivering events on the
//! very same receiver.
//!
//! Ignored by default, it restarts the instance started by `tests/ha/setup.sh`:
//!
//! ```sh
//! eval "$(tests/ha/setup.sh)"
//! cargo test --test live_restart_test -- --ignored
//! ```

mod live;

use hass_rs::{ConnectionState, ReconnectOptions};
use live::{connect_with, toggle_and_wait};
use std::time::Duration;
use tokio::time::{timeout, Instant};

#[tokio::test]
#[ignore = "restarts a running Home Assistant, see tests/ha/setup.sh"]
async fn recovers_from_a_home_assistant_restart() {
    let _ = env_logger::builder().is_test(true).try_init();

    let options = ReconnectOptions {
        initial_delay: Duration::from_millis(500),
        max_delay: Duration::from_secs(5),
        ..ReconnectOptions::default()
    };
    let client = connect_with(options).await;
    let mut state = client.watch_connection_state();

    let mut events = client
        .subscribe_event("state_changed")
        .await
        .expect("subscribe_event");
    let before = toggle_and_wait(&client, &mut events).await;

    // Restarting closes the connection while the call is in flight, so either
    // outcome is fine here.
    let restart = client
        .call_service("homeassistant".to_owned(), "restart".to_owned(), None)
        .await;
    println!("homeassistant.restart returned {restart:?}");

    // The connection must drop...
    timeout(
        Duration::from_secs(60),
        state.wait_for(|s| *s != ConnectionState::Connected),
    )
    .await
    .expect("the connection did not drop during the restart")
    .expect("state channel closed");
    let dropped_at = Instant::now();
    println!("connection dropped, waiting for the client to recover");

    // ...and come back on its own.
    timeout(
        Duration::from_secs(180),
        state.wait_for(|s| matches!(s, ConnectionState::Connected | ConnectionState::Closed)),
    )
    .await
    .expect("the client did not reconnect within 3 minutes")
    .expect("state channel closed");
    assert_eq!(client.connection_state(), ConnectionState::Connected);
    println!("reconnected after {:?}", dropped_at.elapsed());

    // Home Assistant accepts connections before every integration is loaded:
    // wait until the input_boolean services are back.
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let services = client.get_services().await.expect("get_services");
        if services.0.contains_key("input_boolean") {
            break;
        }
        assert!(Instant::now() < deadline, "input_boolean did not come back");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let after = toggle_and_wait(&client, &mut events).await;

    assert_eq!(
        after.id, before.id,
        "the subscription id seen by the caller changed across the restart"
    );
    client.ping().await.expect("ping after the restart");
    client
        .unsubscribe_event(after.id)
        .await
        .expect("unsubscribe after the restart");
}

/// Freezes Home Assistant with `docker pause`: the socket stays open but
/// nothing answers. Only the heartbeat can detect this, and reconnection
/// attempts must time out instead of hanging while the server is frozen.
#[tokio::test]
#[ignore = "pauses the Docker container started by tests/ha/setup.sh"]
async fn recovers_from_a_frozen_home_assistant() {
    let _ = env_logger::builder().is_test(true).try_init();
    let container = std::env::var("HASS_CONTAINER").unwrap_or_else(|_| "hass-rs-test".to_owned());
    let docker = |action: &str| {
        let status = std::process::Command::new("docker")
            .args([action, &container])
            .stdout(std::process::Stdio::null())
            .status()
            .expect("failed to run docker");
        assert!(status.success(), "docker {action} {container} failed");
    };

    let options = ReconnectOptions {
        initial_delay: Duration::from_millis(500),
        max_delay: Duration::from_secs(2),
        heartbeat_interval: Some(Duration::from_secs(2)),
        heartbeat_timeout: Duration::from_secs(2),
        handshake_timeout: Duration::from_secs(3),
        ..ReconnectOptions::default()
    };
    let client = connect_with(options).await;
    let mut state = client.watch_connection_state();
    let mut events = client
        .subscribe_event("state_changed")
        .await
        .expect("subscribe_event");
    let before = toggle_and_wait(&client, &mut events).await;

    docker("pause");
    let detected = timeout(
        Duration::from_secs(20),
        state.wait_for(|s| *s != ConnectionState::Connected),
    )
    .await
    // Release the borrow of the state at once: holding it would block the
    // supervisor publishing the next state.
    .map(|changed| changed.map(|_| ()));
    // Let a few reconnection attempts time out against the frozen server.
    tokio::time::sleep(Duration::from_secs(5)).await;
    docker("unpause");
    detected
        .expect("the heartbeat did not detect the frozen server")
        .expect("state channel closed");

    timeout(
        Duration::from_secs(60),
        state.wait_for(|s| matches!(s, ConnectionState::Connected | ConnectionState::Closed)),
    )
    .await
    .expect("the client did not reconnect after the unpause")
    .expect("state channel closed");
    assert_eq!(client.connection_state(), ConnectionState::Connected);

    let after = toggle_and_wait(&client, &mut events).await;
    assert_eq!(after.id, before.id);
}
