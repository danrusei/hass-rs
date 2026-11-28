//! Restores authentication and event subscriptions on a fresh socket.

use super::state::Shared;
use super::tasks::wait_dead;
use crate::types::{Auth, Command, Response, Subscribe};

use std::sync::Arc;
use tokio::sync::mpsc::Sender;
use tokio::sync::{oneshot, watch};
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;

/// How a websocket session ended.
pub(super) enum ConnectionEnd {
    /// The session died, reconnecting is worthwhile.
    Lost {
        /// Whether this session ever reached `ConnectionState::Connected`.
        was_connected: bool,
    },
    /// No point in reconnecting, e.g. the access token was rejected.
    Fatal(String),
    /// The client handle was dropped.
    Shutdown,
}

/// A session that died before it was handed to the callers.
const LOST: ConnectionEnd = ConnectionEnd::Lost {
    was_connected: false,
};

/// The handshake of one session.
pub(super) struct Handshake<'a> {
    pub(super) shared: &'a Arc<Shared>,
    pub(super) writer_tx: &'a Sender<Message>,
    pub(super) dead: watch::Receiver<bool>,
    pub(super) generation: u64,
}

impl Handshake<'_> {
    /// Re-authenticate with the cached token, then restore the subscriptions.
    pub(super) async fn run(mut self) -> Result<(), ConnectionEnd> {
        let shared = self.shared;
        let _guard = shared.auth_lock.lock().await;

        if !shared.is_authenticated() {
            let Some(token) = shared.token.lock().clone() else {
                return Err(ConnectionEnd::Fatal(
                    "no cached access token to restore the session".to_owned(),
                ));
            };
            self.authenticate(token).await?;
        }

        self.resubscribe().await
    }

    async fn authenticate(&mut self, token: String) -> Result<(), ConnectionEnd> {
        let cmd = Command::AuthInit(Auth {
            msg_type: "auth".to_owned(),
            access_token: token,
        });

        match self.request(None, cmd).await? {
            Response::AuthOk(_) => {
                self.shared.set_authenticated(true);
                log::debug!("re-authenticated with the cached access token");
                Ok(())
            }
            Response::AuthInvalid(err) => {
                log::error!("the cached access token was rejected: {}", err.message);
                *self.shared.token.lock() = None;
                Err(ConnectionEnd::Fatal("access token rejected".to_owned()))
            }
            unknown => {
                log::error!("unexpected response to auth: {unknown:?}");
                Err(LOST)
            }
        }
    }

    /// Re-create every live subscription in the new session.
    async fn resubscribe(&mut self) -> Result<(), ConnectionEnd> {
        let rx_state = &self.shared.rx_state;

        for (handle, event_type) in rx_state.live_subscriptions() {
            let id = self.shared.next_seq();
            // Point the subscription at its new session id before asking for
            // it, so events that follow the acknowledgement are routed.
            rx_state.retarget_subscription(handle, id);

            let cmd = Command::SubscribeEvent(Subscribe {
                id,
                msg_type: "subscribe_events".to_owned(),
                event_type: event_type.clone(),
            });

            match self.request(Some(id), cmd).await? {
                Response::Result(result) if result.is_ok() => {
                    log::debug!("restored subscription to '{event_type}' as session id {id}");
                }
                other => {
                    log::error!("re-subscribing to '{event_type}' failed: {other:?}");
                    // Dropping the sender ends the caller's receiver.
                    rx_state.remove_subscription(handle);
                }
            }
        }

        Ok(())
    }

    /// Send `cmd` and wait for its response, bounded by the handshake timeout
    /// and by the death of the socket.
    async fn request(&mut self, id: Option<u64>, cmd: Command) -> Result<Response, ConnectionEnd> {
        let shared = self.shared;
        let (tx, rx) = oneshot::channel();
        shared
            .rx_state
            .register(id, tx, self.generation)
            .map_err(|()| LOST)?;
        self.writer_tx
            .send(cmd.into_tungstenite_message())
            .await
            .map_err(|_| LOST)?;

        let limit = shared.options.handshake_timeout;
        tokio::select! {
            response = timeout(limit, rx) => match response {
                Ok(Ok(Response::Close(_))) | Ok(Err(_)) => Err(LOST),
                Ok(Ok(response)) => Ok(response),
                Err(_elapsed) => {
                    log::warn!("session handshake timed out after {limit:?}");
                    Err(LOST)
                }
            },
            _ = wait_dead(&mut self.dead) => Err(LOST),
        }
    }
}
