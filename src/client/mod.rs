//! Home Assistant client implementation
//!
//! A [`HassClient`] owns a background supervisor task that keeps the websocket
//! connection alive: when the connection is lost it reconnects with an
//! exponential backoff, re-authenticates with the cached long lived access
//! token, restores the event subscriptions of the caller and resumes
//! delivering events on the very same channels.
//!
//! The implementation is split into:
//! - `options`: the public [`ReconnectOptions`] and [`ConnectionState`],
//! - `state`: the bookkeeping shared with the background tasks,
//! - `supervisor`: the reconnect loop,
//! - `handshake`: re-authentication and re-subscription after a reconnect,
//! - `tasks`: the reader, writer and heartbeat of one websocket session,
//! - `tls`: opening the socket, with TLS for `wss://` urls.

mod handshake;
mod options;
mod state;
mod supervisor;
mod tasks;
mod tls;

pub use options::{ConnectionState, ReconnectOptions};

use crate::types::{
    Ask, Auth, CallService, Command, HassConfig, HassEntity, HassPanels, HassRegistryArea,
    HassRegistryDevice, HassRegistryEntity, HassServices, Response, Subscribe, Unsubscribe,
    WSEvent,
};
use crate::{HassError, HassIssues, HassResult};

use serde::de::DeserializeOwned;
use serde_json::Value;
use state::{Outbound, Shared, Subscription};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc::{channel, Receiver};
use tokio::sync::oneshot::{self, Sender as OneShotSender};
use tokio::sync::watch;
use tokio::time::{sleep, timeout, Instant};

/// Capacity of the client -> supervisor command queue.
const OUTBOUND_QUEUE: usize = 20;

/// Signals the supervisor to stop when the [`HassClient`] handle is dropped.
struct ShutdownGuard(Option<OneShotSender<()>>);

impl Drop for ShutdownGuard {
    fn drop(&mut self) {
        if let Some(tx) = self.0.take() {
            let _ = tx.send(());
        }
    }
}

/// HassClient is a library that is meant to simplify the conversation with HomeAssistant Web Socket Server
/// it provides a number of convenient functions that creates the requests and read the messages from server
///
/// The client keeps the connection alive on its own. See [`ReconnectOptions`]
/// for the reconnection policy and [`HassClient::watch_connection_state`] to
/// observe it.
pub struct HassClient {
    shared: Arc<Shared>,
    state_rx: watch::Receiver<ConnectionState>,
    _shutdown: ShutdownGuard,
}

impl HassClient {
    /// Connect to the Home Assistant websocket API.
    ///
    /// `url` is a `ws://` or, with one of the TLS crate features (`rustls-tls`
    /// is on by default), a `wss://` url, e.g.
    /// `wss://homeassistant.example.com/api/websocket`.
    ///
    /// The connection is supervised: when it is lost the client reconnects and
    /// restores authentication and subscriptions on its own.
    pub async fn new(url: &str) -> HassResult<Self> {
        Self::new_with_options(url, ReconnectOptions::default()).await
    }

    /// Connect with an explicit reconnection policy.
    pub async fn new_with_options(url: &str, options: ReconnectOptions) -> HassResult<Self> {
        let ws = tls::connect(url).await?;

        let (message_tx, message_rx) = channel(OUTBOUND_QUEUE);
        let (state_tx, state_rx) = watch::channel(ConnectionState::Connecting);
        let (shutdown_tx, shutdown_rx) = oneshot::channel();

        let shared = Arc::new(Shared::new(url, options, message_tx, state_tx));
        tokio::spawn(supervisor::supervise(
            shared.clone(),
            message_rx,
            ws,
            shutdown_rx,
        ));

        Ok(Self {
            shared,
            state_rx,
            _shutdown: ShutdownGuard(Some(shutdown_tx)),
        })
    }

    /// The current state of the underlying connection.
    pub fn connection_state(&self) -> ConnectionState {
        *self.state_rx.borrow()
    }

    /// Watch the connection state, e.g.
    ///
    /// ```no_run
    /// # use hass_rs::client::{ConnectionState, HassClient};
    /// # async fn example(client: &HassClient) -> Result<(), Box<dyn std::error::Error>> {
    /// let mut state = client.watch_connection_state();
    /// while state.changed().await.is_ok() {
    ///     println!("connection state: {:?}", *state.borrow_and_update());
    /// }
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// Do not hold the value returned by `borrow()` or `wait_for()` across an
    /// `.await`: it locks the state, and the client cannot publish the next one
    /// until it is released.
    pub fn watch_connection_state(&self) -> watch::Receiver<ConnectionState> {
        self.state_rx.clone()
    }

    /// authenticate the session using a long-lived access token
    ///
    /// When a client connects to the server, the server sends out auth_required.
    /// The first message from the client should be an auth message. You can authorize with an access token.
    /// If the client supplies valid authentication, the authentication phase will complete by the server sending the auth_ok message.
    /// If the data is incorrect, the server will reply with auth_invalid message and disconnect the session.
    ///
    /// The token is cached, so the client can re-authenticate by itself after a
    /// reconnection. If the session is lost while this call runs, it waits for
    /// the supervisor to restore it and tries again, up to
    /// [`ReconnectOptions::handshake_timeout`].
    pub async fn auth_with_longlivedtoken(&self, token: &str) -> HassResult<()> {
        // Cache the token first: the supervisor restores the session with it
        // after a reconnection.
        *self.shared.token.lock() = Some(token.to_owned());

        let deadline = Instant::now() + self.shared.options.handshake_timeout;

        loop {
            if self.shared.is_authenticated() {
                // The supervisor restored the session for us.
                return Ok(());
            }

            match self.connection_state() {
                ConnectionState::Closed => return Err(HassError::ConnectionClosed),
                ConnectionState::Connected => {
                    let _guard = self.shared.auth_lock.lock().await;
                    if self.shared.is_authenticated() {
                        return Ok(());
                    }

                    let cmd = Command::AuthInit(Auth {
                        msg_type: "auth".to_owned(),
                        access_token: token.to_owned(),
                    });
                    // Bound the exchange: a half-open socket would otherwise
                    // keep this call (and the auth lock) forever.
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    match timeout(remaining, self.command(cmd, None)).await {
                        Ok(Ok(Response::AuthOk(_))) => {
                            self.shared.set_authenticated(true);
                            return Ok(());
                        }
                        Ok(Ok(Response::AuthInvalid(err))) => {
                            // Do not retry a rejected token on every reconnect.
                            *self.shared.token.lock() = None;
                            return Err(HassError::AuthenticationFailed(err.message));
                        }
                        // The session died before it could authenticate: a close
                        // frame, a failed send, or the deadline. The supervisor
                        // brings up a fresh session and we retry against it.
                        Ok(Ok(Response::Close(_)))
                        | Ok(Err(HassError::ConnectionClosed))
                        | Ok(Err(HassError::SendError(_)))
                        | Err(_) => {}
                        Ok(Ok(unknown)) => return Err(HassError::UnknownPayloadReceived(unknown)),
                        Ok(Err(err)) => return Err(err),
                    }
                }
                ConnectionState::Connecting | ConnectionState::Disconnected => {}
            }

            if Instant::now() >= deadline {
                return Err(HassError::ConnectionClosed);
            }
            sleep(Duration::from_millis(25)).await;
        }
    }

    /// The API supports receiving a ping from the client and returning a pong.
    /// This serves as a heartbeat to ensure the connection is still alive.
    ///
    /// [`ReconnectOptions::heartbeat_interval`] sends these automatically.
    pub async fn ping(&self) -> HassResult<()> {
        let id = self.next_seq();
        let cmd = Command::Ping(Ask {
            id,
            msg_type: "ping".to_owned(),
        });

        match self.command(cmd, Some(id)).await? {
            Response::Pong(_) => Ok(()),
            Response::Result(err) => Err(HassError::ResponseError(err)),
            unknown => Err(HassError::UnknownPayloadReceived(unknown)),
        }
    }

    /// This will get the current config of the Home Assistant.
    ///
    /// The server will respond with a result message containing the config.
    pub async fn get_config(&self) -> HassResult<HassConfig> {
        self.fetch(Command::GetConfig, "get_config").await
    }

    /// This will get all the current states from Home Assistant.
    ///
    /// The server will respond with a result message containing the states.
    pub async fn get_states(&self) -> HassResult<Vec<HassEntity>> {
        self.fetch(Command::GetStates, "get_states").await
    }

    /// This will get all the services from Home Assistant.
    ///
    /// The server will respond with a result message containing the services.
    pub async fn get_services(&self) -> HassResult<HassServices> {
        self.fetch(Command::GetServices, "get_services").await
    }

    /// This will get all the registered panels from Home Assistant.
    ///
    /// The server will respond with a result message containing the current registered panels.
    pub async fn get_panels(&self) -> HassResult<HassPanels> {
        self.fetch(Command::GetPanels, "get_panels").await
    }

    /// This will get the current area registry list from Home Assistant.
    ///
    /// The server will respond with a result message containing the area registry list.
    pub async fn get_area_registry_list(&self) -> HassResult<Vec<HassRegistryArea>> {
        self.fetch(Command::GetAreaRegistryList, "config/area_registry/list")
            .await
    }

    /// This will get the current device registry list from Home Assistant.
    ///
    /// The server will respond with a result message containing the device registry list.
    pub async fn get_device_registry_list(&self) -> HassResult<Vec<HassRegistryDevice>> {
        self.fetch(
            Command::GetDeviceRegistryList,
            "config/device_registry/list",
        )
        .await
    }

    /// This will get the current entity registry list from Home Assistant.
    ///
    /// The server will respond with a result message containing the entity registry list.
    pub async fn get_entity_registry_list(&self) -> HassResult<Vec<HassRegistryEntity>> {
        self.fetch(
            Command::GetEntityRegistryList,
            "config/entity_registry/list",
        )
        .await
    }

    /// Lists pending issues of the Home Assistant instance.
    pub async fn list_issues(&self) -> HassResult<HassIssues> {
        self.fetch(Command::ListRepairs, "repairs/list_issues")
            .await
    }

    ///This will call a service in Home Assistant. Right now there is no return value.
    ///The client can listen to state_changed events if it is interested in changed entities as a result of a service call.
    ///
    /// The server will indicate with a message indicating that the service is done executing.
    /// <https://developers.home-assistant.io/docs/api/websocket#calling-a-service>
    /// additional info : <https://developers.home-assistant.io/docs/api/rest> ==> Post `/api/services/<domain>/<service>`
    pub async fn call_service(
        &self,
        domain: String,
        service: String,
        service_data: Option<Value>,
    ) -> HassResult<()> {
        let id = self.next_seq();
        let cmd = Command::CallService(CallService {
            id,
            msg_type: "call_service".to_owned(),
            domain,
            service,
            service_data,
        });

        match self.command(cmd, Some(id)).await? {
            Response::Result(data) => {
                data.result()?;
                Ok(())
            }
            // Usually happens when service triggers Home Assistant reboot, e.g. hassio.host_reboot or update.home_assistant_core_update.
            Response::Close(_reason) => Err(HassError::ConnectionClosed),
            unknown => Err(HassError::UnknownPayloadReceived(unknown)),
        }
    }

    /// The command subscribe_event will subscribe your client to the event bus.
    ///
    /// Returns a channel that will receive the subscription messages. The
    /// receiver keeps working across reconnections: the subscription is
    /// restored automatically and its events keep arriving on this channel.
    ///
    /// Every event carries the same [`WSEvent::id`], also after a reconnection;
    /// pass it to [`HassClient::unsubscribe_event`] to cancel the subscription.
    /// Dropping the receiver cancels it as well.
    ///
    /// The channel buffers [`ReconnectOptions::event_buffer`] events. A
    /// consumer that falls further behind loses events (a warning is logged)
    /// instead of stalling the connection for every other command and
    /// subscription.
    pub async fn subscribe_event(&self, event_name: &str) -> HassResult<Receiver<WSEvent>> {
        let id = self.next_seq();

        // Home Assistant reuses the id of the subscribe command as the id of the
        // subscription, so the subscription can be registered *before* the
        // command is sent. Events that arrive right after the acknowledgement
        // then already have a route, and a reconnection that happens while this
        // call is in flight finds the subscription to restore it.
        let (tx, rx) = channel(self.shared.options.event_buffer.max(1));
        self.shared.rx_state.insert_subscription(
            id,
            Subscription {
                event_type: event_name.to_owned(),
                session_id: id,
                sender: tx,
            },
        );

        let cmd = Command::SubscribeEvent(Subscribe {
            id,
            msg_type: "subscribe_events".to_owned(),
            event_type: event_name.to_owned(),
        });

        let result = match self.command(cmd, Some(id)).await {
            Ok(Response::Result(v)) if v.is_ok() => return Ok(rx),
            Ok(Response::Result(v)) => Err(HassError::ResponseError(v)),
            Ok(unknown) => Err(HassError::UnknownPayloadReceived(unknown)),
            Err(err) => Err(err),
        };
        self.shared.rx_state.remove_subscription(id);
        result
    }

    /// This will unsubscribe from an event subscription.
    ///
    /// `subscription_id` is the [`WSEvent::id`] of the subscription's events.
    pub async fn unsubscribe_event(&self, subscription_id: u64) -> HassResult<()> {
        let id = self.next_seq();

        // The subscription may live under a new session id after a
        // reconnection; the caller keeps addressing it by its handle.
        let (handle, session_id) = self
            .shared
            .rx_state
            .resolve(subscription_id)
            .unwrap_or((subscription_id, subscription_id));

        let cmd = Command::Unsubscribe(Unsubscribe {
            id,
            msg_type: "unsubscribe_events".to_owned(),
            subscription: session_id,
        });

        match self.command(cmd, Some(id)).await? {
            Response::Result(v) if v.is_ok() => {
                self.shared.rx_state.remove_subscription(handle);
                Ok(())
            }
            Response::Result(v) => Err(HassError::ResponseError(v)),
            unknown => Err(HassError::UnknownPayloadReceived(unknown)),
        }
    }

    /// Send a parameterless command and deserialize the `result` of its reply.
    async fn fetch<T: DeserializeOwned>(
        &self,
        command: fn(Ask) -> Command,
        msg_type: &str,
    ) -> HassResult<T> {
        let id = self.next_seq();
        let cmd = command(Ask {
            id,
            msg_type: msg_type.to_owned(),
        });

        match self.command(cmd, Some(id)).await? {
            Response::Result(data) => Ok(serde_json::from_value(data.result()?)?),
            unknown => Err(HassError::UnknownPayloadReceived(unknown)),
        }
    }

    /// send commands and receive responses from the gateway
    pub(crate) async fn command(&self, cmd: Command, id: Option<u64>) -> HassResult<Response> {
        // Refuse fast while the session is down or still being restored:
        // a request registered now would wait for a response that cannot come.
        if !matches!(*self.state_rx.borrow(), ConnectionState::Connected) {
            return Err(HassError::ConnectionClosed);
        }

        // Bind the request to the current session: if that session dies first,
        // the registration is refused (or drained), and the supervisor drops the
        // frame instead of replaying it on the next session.
        let generation = self.shared.rx_state.generation();
        let (tx, rx) = oneshot::channel();
        if self.shared.rx_state.register(id, tx, generation).is_err() {
            return Err(HassError::ConnectionClosed);
        }

        let outbound = Outbound {
            generation,
            message: cmd.into_tungstenite_message(),
        };
        if self.shared.message_tx.send(outbound).await.is_err() {
            return Err(HassError::SendError(
                "the connection supervisor stopped".to_owned(),
            ));
        }

        rx.await.map_err(|_| HassError::ConnectionClosed)
    }

    /// get message sequence required by the Websocket server
    fn next_seq(&self) -> u64 {
        self.shared.next_seq()
    }
}
