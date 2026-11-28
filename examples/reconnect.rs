//! A long running client: watch the connection state while the client
//! reconnects on its own, and keep receiving events on the same receiver.
//!
//! ```sh
//! export HASS_TOKEN=<long lived access token>
//! cargo run --example reconnect
//! ```
//!
//! Restart Home Assistant (Settings -> System -> Restart) while it runs.

use hass_rs::{ConnectionState, HassClient, ReconnectOptions};
use std::env::var;
use std::error::Error;
use std::time::Duration;

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    env_logger::init(); // RUST_LOG=hass_rs=info shows the reconnection attempts

    let url = var("HASS_URL").unwrap_or_else(|_| "ws://localhost:8123/api/websocket".to_owned());
    let token = var("HASS_TOKEN").expect("set HASS_TOKEN to a long lived access token");

    // The defaults reconnect forever, backing off from 1s to 60s. Here: retry
    // every 1-5s, give up after 50 failed attempts in a row.
    let options = ReconnectOptions {
        max_delay: Duration::from_secs(5),
        max_attempts: Some(50),
        ..ReconnectOptions::default()
    };
    let client = HassClient::new_with_options(&url, options).await?;
    client.auth_with_longlivedtoken(&token).await?;

    let mut events = client.subscribe_event("state_changed").await?;
    tokio::spawn(async move {
        while let Some(event) = events.recv().await {
            if let (Some(entity_id), Some(state)) =
                (&event.event.data.entity_id, &event.event.data.new_state)
            {
                println!("  {entity_id} -> {}", state.state);
            }
        }
        println!("  the subscription ended");
    });

    let mut state = client.watch_connection_state();
    // Mark the current state as seen, so `changed` waits for the next one.
    let current = *state.borrow_and_update();
    println!("connection: {current:?}");
    while state.changed().await.is_ok() {
        // Copy the state out: holding the borrow would block the client.
        let current = *state.borrow_and_update();
        println!("connection: {current:?}");
        match current {
            ConnectionState::Connected => {
                // Requests made while disconnected fail with ConnectionClosed;
                // once connected again they work as before.
                let states = client.get_states().await?;
                println!("back online, {} entities", states.len());
            }
            ConnectionState::Closed => break,
            ConnectionState::Connecting | ConnectionState::Disconnected => {}
        }
    }

    println!("the client gave up reconnecting");
    Ok(())
}
