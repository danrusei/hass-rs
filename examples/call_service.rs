//! Toggle an entity with a service call and wait for its new state.
//!
//! ```sh
//! export HASS_TOKEN=<long lived access token>
//! cargo run --example call_service -- light.kitchen
//! ```
//!
//! `homeassistant.toggle` works for any entity that can be switched on and off
//! (lights, switches, input_booleans, fans, ...).

use hass_rs::HassClient;
use serde_json::json;
use std::env::{args, var};
use std::error::Error;
use std::time::Duration;
use tokio::time::timeout;

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let entity_id = args()
        .nth(1)
        .expect("usage: cargo run --example call_service -- <entity_id>");
    let url = var("HASS_URL").unwrap_or_else(|_| "ws://localhost:8123/api/websocket".to_owned());
    let token = var("HASS_TOKEN").expect("set HASS_TOKEN to a long lived access token");

    let client = HassClient::new(&url).await?;
    client.auth_with_longlivedtoken(&token).await?;

    let states = client.get_states().await?;
    let Some(entity) = states.iter().find(|e| e.entity_id == entity_id) else {
        return Err(format!("entity {entity_id} not found").into());
    };
    println!("{entity_id} is {}", entity.state);

    // Subscribe before calling the service, so the state change cannot be missed.
    let mut events = client.subscribe_event("state_changed").await?;

    println!("calling homeassistant.toggle");
    client
        .call_service(
            "homeassistant".to_owned(),
            "toggle".to_owned(),
            Some(json!({ "entity_id": entity_id })),
        )
        .await?;

    let new_state = timeout(Duration::from_secs(10), async {
        while let Some(event) = events.recv().await {
            if event.event.data.entity_id.as_deref() == Some(entity_id.as_str()) {
                return event.event.data.new_state;
            }
        }
        None
    })
    .await
    .map_err(|_| format!("{entity_id} did not change state within 10s"))?;

    match new_state {
        Some(state) => println!("{entity_id} is now {}", state.state),
        None => println!("{entity_id} was removed"),
    }
    Ok(())
}
