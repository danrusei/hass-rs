//! Print the events of Home Assistant as they happen, then unsubscribe.
//!
//! ```sh
//! export HASS_TOKEN=<long lived access token>
//! cargo run --example subscribe_event                 # state_changed, until Ctrl+C
//! cargo run --example subscribe_event -- call_service 30   # another event type, for 30s
//! ```
//!
//! Toggle a light, or fire an event from Developer Tools -> Events, to see it.

use hass_rs::HassClient;
use std::env::{args, var};
use std::error::Error;
use std::time::Duration;

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let event_type = args().nth(1).unwrap_or_else(|| "state_changed".to_owned());
    let seconds: Option<u64> = args().nth(2).map(|s| s.parse()).transpose()?;
    let url = var("HASS_URL").unwrap_or_else(|_| "ws://localhost:8123/api/websocket".to_owned());
    let token = var("HASS_TOKEN").expect("set HASS_TOKEN to a long lived access token");

    let client = HassClient::new(&url).await?;
    client.auth_with_longlivedtoken(&token).await?;

    // The receiver keeps working across reconnections.
    let mut events = client.subscribe_event(&event_type).await?;
    println!("subscribed to {event_type}, waiting for events...");

    let stop = async {
        match seconds {
            Some(seconds) => tokio::time::sleep(Duration::from_secs(seconds)).await,
            None => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    };
    tokio::pin!(stop);

    let mut subscription_id = None;
    loop {
        tokio::select! {
            _ = &mut stop => break,
            event = events.recv() => {
                let Some(event) = event else { break };
                subscription_id = Some(event.id);
                let data = &event.event.data;
                match (&data.entity_id, &data.new_state) {
                    (Some(entity_id), Some(state)) => {
                        println!("{} {entity_id} -> {}", event.event.time_fired, state.state)
                    }
                    _ => println!("{} {:?}", event.event.time_fired, event.event),
                }
            }
        }
    }

    // Every event of a subscription carries its id. Dropping the receiver
    // unsubscribes as well; this does it explicitly.
    if let Some(id) = subscription_id {
        client.unsubscribe_event(id).await?;
        println!("unsubscribed");
    }
    Ok(())
}
