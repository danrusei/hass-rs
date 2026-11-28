//! Fetch information from Home Assistant: config, states, services, panels,
//! registries and repair issues.
//!
//! ```sh
//! export HASS_TOKEN=<long lived access token>
//! export HASS_URL=ws://localhost:8123/api/websocket   # optional, wss:// works too
//! cargo run --example get_cmds
//! ```

use hass_rs::HassClient;
use std::env::var;
use std::error::Error;

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let url = var("HASS_URL").unwrap_or_else(|_| "ws://localhost:8123/api/websocket".to_owned());
    let token = var("HASS_TOKEN").expect("set HASS_TOKEN to a long lived access token");

    println!("Connecting to {url}");
    let client = HassClient::new(&url).await?;
    client.auth_with_longlivedtoken(&token).await?;
    println!("Connected and authenticated\n");

    let config = client.get_config().await?;
    println!(
        "Home Assistant {} at {:?}",
        config.version, config.location_name
    );
    println!("{} components loaded\n", config.components.len());

    let states = client.get_states().await?;
    println!("{} entities, the first few:", states.len());
    for entity in states.iter().take(5) {
        println!("  {} = {}", entity.entity_id, entity.state);
    }

    let services = client.get_services().await?;
    let mut domains: Vec<_> = services.0.keys().collect();
    domains.sort();
    println!("\n{} service domains: {domains:?}", domains.len());
    if let Some(light) = services.list_services("light") {
        let names: Vec<_> = light.iter().map(|(name, _)| name).collect();
        println!("light services: {names:?}");
    }

    let panels = client.get_panels().await?;
    let mut panels: Vec<_> = panels.keys().collect();
    panels.sort();
    println!("\npanels: {panels:?}");

    let areas = client.get_area_registry_list().await?;
    let devices = client.get_device_registry_list().await?;
    let entities = client.get_entity_registry_list().await?;
    println!(
        "\nregistries: {} areas, {} devices, {} entities",
        areas.len(),
        devices.len(),
        entities.len()
    );
    for area in &areas {
        println!("  area {} ({})", area.name, area.area_id);
    }

    let issues = client.list_issues().await?;
    println!("\n{} repair issues", issues.issues.len());

    Ok(())
}
