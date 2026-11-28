# Changelog

## 0.6.0

### Added

- Automatic reconnection: the client reconnects with an exponential backoff,
  re-authenticates with the cached token and restores event subscriptions on
  the same `Receiver`s. A ping heartbeat detects half-open connections.
- `ReconnectOptions`, `HassClient::new_with_options`, `ConnectionState`,
  `HassClient::connection_state` and `HassClient::watch_connection_state`.
- `ReconnectOptions::event_buffer`, the capacity of the subscription channels
  (1024 by default).
- TLS support for `wss://` urls through the crate features `rustls-tls`
  (default), `rustls-tls-native-roots` and `native-tls`. Before, every `wss://`
  url failed with `TlsFeatureNotEnabled`. Based on #30 by @tyculus.
- Live tests against a real Home Assistant in Docker (`tests/ha/`), run in CI on
  every pull request and weekly against the latest release.

### Changed

- All `HassClient` methods take `&self` instead of `&mut self`.
- A request in flight when the connection is lost fails with
  `HassError::ConnectionClosed` instead of waiting forever.
- A subscriber that falls more than `event_buffer` events behind loses events
  instead of blocking the whole connection.
- Events keep the same `WSEvent::id` across reconnections, so it can always be
  passed to `unsubscribe_event`.
- **Breaking:** `Response::Event` holds a `Box<WSEvent>`.
- **Breaking:** `HassRegistryDevice::name` is an `Option<String>`; Home
  Assistant sends `null` for devices without a name.
- **Breaking:** updated to `tokio-tungstenite` 0.30, whose error and message
  types appear in `HassError::TungsteniteError` and
  `HassError::UnexpectedMessage`. Also updated `parking_lot` to 0.13 and
  raised the minimum versions of the other dependencies to their latest
  releases (`tokio` 1.54, `serde` 1.0.229, `serde_json` 1.0.154, `futures-util`
  0.3.34, `thiserror` 2.0.21, `log` 0.4.35).

### Fixed

- `call_service` without service data (`None`) is rejected by Home Assistant
  with `expected dict at 'service_data'`; the field is now omitted.
- `get_entity_registry_list` failed on recent Home Assistant versions, which no
  longer send `has_entity_name`.
- Unsubscribing after a reconnection did not stick: the subscription was
  restored again on the next reconnection.
- A reconnection attempt to an unreachable host could hang for minutes; it is
  now bounded by `ReconnectOptions::handshake_timeout`.
- A request racing with a reconnection could wait until the next disconnect.
