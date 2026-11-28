//! Public configuration and state types of the client.

use std::time::Duration;

/// Options controlling reconnection and connection liveness detection.
///
/// The defaults target a long running client: reconnect forever with an
/// exponential backoff between 1s and 60s, and a ping heartbeat every 30s.
///
/// ```
/// use hass_rs::ReconnectOptions;
/// use std::time::Duration;
///
/// let options = ReconnectOptions {
///     max_attempts: Some(10),
///     event_buffer: 4096,
///     ..ReconnectOptions::default()
/// };
/// assert_eq!(options.initial_delay, Duration::from_secs(1));
/// ```
#[derive(Debug, Clone)]
pub struct ReconnectOptions {
    /// Reconnect automatically when the connection is lost.
    ///
    /// When false the client behaves like a plain one-shot connection: the
    /// request in flight fails with [`HassError::ConnectionClosed`](crate::HassError::ConnectionClosed)
    /// and the state becomes [`ConnectionState::Closed`].
    pub enabled: bool,
    /// Delay before the first reconnection attempt. Doubles on every
    /// consecutive failure and is capped by [`Self::max_delay`].
    pub initial_delay: Duration,
    /// Upper bound of the reconnect delay.
    pub max_delay: Duration,
    /// Maximum number of consecutive *failed* attempts, `None` retries forever.
    ///
    /// The counter is reset as soon as a connection is established.
    pub max_attempts: Option<u32>,
    /// How long a reconnection may take to open the socket, and how long to
    /// wait for `auth_ok` and for the confirmation of re-subscriptions. A
    /// timeout is treated as a dead connection.
    pub handshake_timeout: Duration,
    /// Interval of the ping heartbeat, `None` disables it.
    ///
    /// The heartbeat is what detects a connection that looks alive but stopped
    /// answering (sleeping machine, NAT timeout, dead peer). Without it a peer
    /// that vanishes without closing the socket is only noticed when a write
    /// fails, so in-flight requests can then wait indefinitely.
    pub heartbeat_interval: Option<Duration>,
    /// How long to wait for a `pong` before declaring the connection dead.
    pub heartbeat_timeout: Duration,
    /// Maximum time a single frame write may take before the connection is
    /// considered dead.
    pub write_timeout: Duration,
    /// Capacity of each channel returned by
    /// [`HassClient::subscribe_event`](super::HassClient::subscribe_event).
    ///
    /// A consumer that falls further behind than this loses events (a warning
    /// is logged) instead of stalling the connection. Home Assistant can emit
    /// large bursts of `state_changed` events, e.g. at startup, so keep this
    /// generous.
    pub event_buffer: usize,
}

impl Default for ReconnectOptions {
    fn default() -> Self {
        Self {
            enabled: true,
            initial_delay: Duration::from_secs(1),
            max_delay: Duration::from_secs(60),
            max_attempts: None,
            handshake_timeout: Duration::from_secs(10),
            heartbeat_interval: Some(Duration::from_secs(30)),
            heartbeat_timeout: Duration::from_secs(10),
            write_timeout: Duration::from_secs(10),
            event_buffer: 1024,
        }
    }
}

impl ReconnectOptions {
    /// Options for a client that never reconnects.
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            heartbeat_interval: None,
            ..Self::default()
        }
    }
}

/// State of the underlying websocket connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionState {
    /// Dialing the server, or restoring the session (auth / subscriptions).
    Connecting,
    /// The connection is up and commands are accepted.
    Connected,
    /// The connection was lost and a reconnection attempt is pending.
    Disconnected,
    /// The client stopped trying: reconnection is disabled, the attempts ran
    /// out, the access token was rejected, or the client was dropped.
    Closed,
}
