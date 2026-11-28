//! A scripted mock Home Assistant websocket server for the client tests.
#![allow(dead_code)]

use futures_util::{SinkExt, StreamExt};
use hass_rs::ReconnectOptions;
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

pub const AUTH_REQUIRED: &str = r#"{"type":"auth_required","ha_version":"2021.3.0"}"#;
pub const AUTH_OK: &str = r#"{"type":"auth_ok","ha_version":"2021.3.0"}"#;

pub const STATES: &str = r#"[{
    "entity_id": "light.kitchen",
    "state": "on",
    "attributes": {},
    "last_changed": "2024-02-15T11:13:02.291378+00:00",
    "last_updated": "2024-02-15T11:13:02.291378+00:00",
    "context": null
}]"#;

/// Reconnection tuned for a test: fast retries, no heartbeat unless asked for.
pub fn fast_options() -> ReconnectOptions {
    ReconnectOptions {
        initial_delay: Duration::from_millis(50),
        max_delay: Duration::from_millis(200),
        heartbeat_interval: None,
        handshake_timeout: Duration::from_secs(2),
        write_timeout: Duration::from_secs(2),
        ..ReconnectOptions::default()
    }
}

pub async fn bind() -> (TcpListener, String) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    (listener, url)
}

/// Server side of the auth handshake, returns the raw auth message.
pub async fn handshake(ws: &mut WebSocketStream<TcpStream>) -> String {
    ws.send(Message::Text(AUTH_REQUIRED.into())).await.unwrap();
    let auth = ws
        .next()
        .await
        .unwrap()
        .unwrap()
        .to_text()
        .unwrap()
        .to_owned();
    ws.send(Message::Text(AUTH_OK.into())).await.unwrap();
    auth
}

pub fn id_of(text: &str) -> u64 {
    serde_json::from_str::<serde_json::Value>(text).unwrap()["id"]
        .as_u64()
        .unwrap_or_else(|| panic!("no id in {text}"))
}

pub fn event_json(id: u64) -> String {
    format!(
        r#"{{"id":{id},"type":"event","event":{{
            "event_type":"state_changed",
            "data":{{"entity_id":"light.kitchen","new_state":null,"old_state":null}},
            "origin":"LOCAL",
            "time_fired":"2024-02-15T11:13:02.291378+00:00",
            "context":{{"id":"01HPRMZAWNXKVVPSP11QFJ53HB","parent_id":null,"user_id":null}}
        }}}}"#
    )
}

pub async fn ack(ws: &mut WebSocketStream<TcpStream>, id: u64) {
    ws.send(Message::Text(
        format!(r#"{{"id":{id},"type":"result","success":true,"result":null}}"#).into(),
    ))
    .await
    .unwrap();
}
