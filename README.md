# Hass-Rs

A simple async Rust client library for interacting with Home Assistant **websocket** API.

## Test environment

Connect to your Home Assistant server, or follow the instructions from the [Installation Guide](https://www.home-assistant.io/installation/).  
For development, [docker](https://www.home-assistant.io/installation/linux#install-home-assistant-container) can be used to easily bootstrap a test environment.

Steps to run the provided Examples:

* Clone the hass_rs github repository
* Run the homeassistant server in a docker container

```bash
docker run -d --name="home-assistant" -v /PATH_TO_YOUR_CONFIG:/config -v /etc/localtime:/etc/localtime:ro --net=host homeassistant/home-assistant:stable
```

* Login to the Home Assistant web interface: <http://localhost:8123/>
* Go to `Profile` --> `Long-Lived Access Tokens` and create a token to be used by hass_rs client
* Set the environment variable ***export HASS_TOKEN=<YOUR_TOKEN_HERE>***
* Run the examples (set `HASS_URL` for another server, `wss://` works too):
  * `cargo run --example get_cmds` - config, states, services, panels, registries and issues
  * `cargo run --example call_service -- light.kitchen` - toggle an entity and wait for its new state
  * `cargo run --example subscribe_event` - print `state_changed` events until Ctrl+C, then unsubscribe
  * `cargo run --example reconnect` - watch the client reconnect while you restart Home Assistant

## Running the tests

`cargo test` runs the unit tests and the tests against a scripted mock server.

The live tests run against a real Home Assistant in Docker. `tests/ha/setup.sh`
starts a fresh instance from `tests/ha/docker-compose.yml`, with an nginx TLS
proxy on port 8443 and a test certificate authority, creates a test user and
prints `HASS_URL`, `HASS_TLS_URL`, `HASS_CA` and `HASS_TOKEN` (a short lived
access token, valid for 30 minutes):

```bash
eval "$(tests/ha/setup.sh)"
cargo test --test live_test -- --ignored --test-threads=1
# wss:// through the TLS proxy on port 8443, trusting the test CA
SSL_CERT_FILE=$HASS_CA cargo test --test live_tls_test \
    --features rustls-tls-native-roots -- --ignored --test-threads=1
# restarts and freezes (docker pause) the instance to exercise reconnection
cargo test --test live_restart_test -- --ignored --test-threads=1
docker compose -f tests/ha/docker-compose.yml down
```

Set `HA_VERSION` (e.g. `HA_VERSION=2026.11`) to test another Home Assistant
release. CI runs the live tests on every pull request and weekly against the
latest release.

## TLS (`wss://`)

Home Assistant behind https (Nabu Casa, a reverse proxy, or its own
certificate) is reached with a `wss://` url, e.g.
`wss://homeassistant.example.com/api/websocket`. Pick the TLS implementation
with a crate feature:

| Feature | TLS library | Trusted certificates |
|---|---|---|
| `rustls-tls` (default) | rustls, pure Rust | Mozilla's public root certificates, built in |
| `rustls-tls-native-roots` | rustls, pure Rust | the certificates installed on the machine, or `SSL_CERT_FILE` / `SSL_CERT_DIR` |
| `native-tls` | the platform's (OpenSSL on Linux, needs `libssl-dev`) | the platform's |

Use `rustls-tls-native-roots` or `native-tls` when Home Assistant uses a
certificate from your own certificate authority, and install that authority on
the machine (or point `SSL_CERT_FILE` at it):

```toml
hass-rs = { version = "0.6", default-features = false, features = ["rustls-tls-native-roots"] }
```

With `default-features = false` and no TLS feature only `ws://` urls work, and a
`wss://` url fails with `TlsFeatureNotEnabled`.

## Example usage

Check the [Example folder](https://github.com/danrusei/hass-rs/tree/master/examples) for additional details on how to use various hass-rs functions.

```rust
use hass_rs::HassClient;
use std::env::var;
use std::error::Error;

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let token = var("HASS_TOKEN").expect("set HASS_TOKEN to a long lived access token");

    let client = HassClient::new("ws://localhost:8123/api/websocket").await?;
    client.auth_with_longlivedtoken(&token).await?;

    let config = client.get_config().await?;
    println!("Home Assistant {}", config.version);

    let mut events = client.subscribe_event("state_changed").await?;
    while let Some(event) = events.recv().await {
        println!("{:?} changed", event.event.data.entity_id);
    }
    Ok(())
}
```

## Reconnection

The client supervises its websocket connection. When the connection is lost it
reconnects on its own, re-authenticates with the cached long lived access token
and restores the event subscriptions, so the `Receiver` you got from
`subscribe_event` keeps delivering events across reconnections.

* A request that is in flight when the connection dies fails with
  `HassError::ConnectionClosed` (or `UnknownPayloadReceived(Response::Close(_))`);
  it never blocks forever. If you need an answer, retry it — a retry is accepted
  again as soon as the session is back up.
* Reconnection uses an exponential backoff between 1s and 60s, with jitter.
* Subscriptions are restored after every reconnection, so the `Receiver` you
  already hold keeps working, and its events keep the same `WSEvent::id`: pass
  that id to `unsubscribe_event`. The channel buffers
  `ReconnectOptions::event_buffer` events (1024 by default): a consumer that
  falls further behind loses events (a warning is logged) instead of stalling the
  connection for every other command and subscription.
* Commands are only accepted while the session is `Connected`; before
  authentication (and while a session is being restored) they fail at once with
  `HassError::ConnectionClosed` instead of being written to a socket that cannot
  answer.
* A client that never authenticated has no session to restore, so it ends up
  `Closed` when its connection drops — create a new client in that case.
* A ping heartbeat every 30s detects connections that look alive but stopped
  answering (sleeping machine, NAT timeout, dead peer). Each reconnection attempt
  is bounded by `handshake_timeout`, so an unreachable server cannot stall it.
* The state of the connection is observable through
  `client.connection_state()` and `client.watch_connection_state()`.

```rust
use hass_rs::client::{ConnectionState, HassClient, ReconnectOptions};
use std::time::Duration;

let options = ReconnectOptions {
    initial_delay: Duration::from_secs(2),
    max_attempts: Some(20),
    heartbeat_interval: Some(Duration::from_secs(15)),
    ..ReconnectOptions::default()
};
let client = HassClient::new_with_options(url, options).await?;
client.auth_with_longlivedtoken(token).await?;

let mut state = client.watch_connection_state();
loop {
    state.changed().await?;
    match *state.borrow_and_update() {
        ConnectionState::Connected => println!("connected"),
        ConnectionState::Disconnected => println!("reconnecting"),
        ConnectionState::Closed => break,
        ConnectionState::Connecting => println!("connecting"),
    }
}
```

Use `ReconnectOptions::disabled()` for a plain one-shot connection: the client
then ends the session (state `Closed`, subscription channels closed) instead of
reconnecting.

## Development status

* [x] Create the client
  * [x] Automatic reconnection
    * [x] Exponential backoff with jitter
    * [x] Re-authenticate with the cached access token
    * [x] Restore event subscriptions
    * [x] Ping heartbeat to detect half-open connections
  * [x] Authenticate using long-lived access tokens
  * [x] TLS (`wss://`) with rustls or native-tls
  * [ ] Authenticate using OAuth2 (TBD)
* [x] Call a service
* [x] Subscribe
  * [x] Events
  * [ ] Config (you need this?, raise an Issue)
  * [ ] Services (you need this?, raise an Issue)
* [x] UnSubscribe
* [x] Fetch Commands
  * [x] Fetching states
  * [x] Fetching config
  * [x] Fetching services
  * [x] Fetching panels
  * [ ] Fetching media player thumbnails (you need this?, raise an Issue)
* [x] Ping - Pong
