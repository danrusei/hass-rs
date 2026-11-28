//! The tasks serving one websocket session: a writer, a reader and a heartbeat.

use super::state::Shared;
use crate::types::{Ask, Command, Response, Unsubscribe, WSEvent};

use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::mpsc::{Receiver, Sender};
use tokio::sync::{oneshot, watch};
use tokio::time::{interval, timeout, MissedTickBehavior};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

/// The websocket stream produced by `connect_async`.
pub(super) type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;
type WsSink = SplitSink<WsStream, Message>;
type WsSource = SplitStream<WsStream>;

/// Completes as soon as the session is marked dead.
///
/// The signal is level triggered on purpose: a plain `Notify` permit could be
/// consumed by a waiter that is dropped together with a finished handshake, and
/// the supervisor would then never notice that the socket is gone.
pub(super) async fn wait_dead(dead: &mut watch::Receiver<bool>) {
    loop {
        if *dead.borrow_and_update() {
            return;
        }
        if dead.changed().await.is_err() {
            return;
        }
    }
}

/// Writes frames to the socket of one session.
///
/// A write that takes longer than `write_timeout` marks the connection dead:
/// otherwise a wedged socket would block the supervisor forever.
pub(super) async fn writer_task(
    mut sink: WsSink,
    mut queue: Receiver<Message>,
    dead: watch::Sender<bool>,
    write_timeout: Duration,
) {
    while let Some(message) = queue.recv().await {
        match timeout(write_timeout, sink.send(message)).await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                log::warn!("websocket write failed: {err:#}");
                break;
            }
            Err(_elapsed) => {
                log::warn!("websocket write timed out after {write_timeout:?}");
                break;
            }
        }
    }
    let _ = timeout(write_timeout, sink.close()).await;
    dead.send_replace(true);
}

/// Reads the messages of one session and dispatches them to the waiting
/// requests and to the event subscribers.
pub(super) async fn reader_task(
    mut source: WsSource,
    shared: Arc<Shared>,
    writer_tx: Sender<Message>,
    dead: watch::Sender<bool>,
    generation: u64,
) {
    while let Some(message) = source.next().await {
        log::trace!("incoming: {message:#?}");
        match message {
            Ok(Message::Text(data)) => match serde_json::from_str::<Response>(data.as_str()) {
                Ok(Response::Event(event)) => {
                    dispatch_event(&shared, &writer_tx, *event, generation).await;
                }
                Ok(response) => dispatch_response(&shared, response),
                Err(err) => log::error!("Error deserializing response: {err:#} {data}"),
            },
            Ok(Message::Ping(data)) => {
                if let Err(err) = writer_tx.send(Message::Pong(data)).await {
                    log::error!("Error responding to ping: {err:#}");
                    break;
                }
            }
            Ok(Message::Close(frame)) => {
                let reason = frame.map_or_else(String::new, |f| f.reason.to_string());
                log::info!("Close message received: {reason:?}");
                shared.rx_state.fail_pending(&reason);
                break;
            }
            Ok(Message::Pong(_)) => {}
            Ok(unexpected) => log::error!("Unexpected message: {unexpected:#?}"),
            Err(err) => {
                log::error!("Error reading from websocket: {err:#}");
                break;
            }
        }
    }

    shared.rx_state.close_session();
    dead.send_replace(true);
}

/// Hand an event to its subscriber.
async fn dispatch_event(
    shared: &Shared,
    writer_tx: &Sender<Message>,
    mut event: WSEvent,
    generation: u64,
) {
    let Some((handle, tx)) = shared.rx_state.subscription_for_session(event.id) else {
        log::debug!("no subscription for event id={}", event.id);
        return;
    };

    // Callers know the subscription by its handle, which, unlike the session
    // id, stays the same across reconnections.
    event.id = handle;

    match tx.try_send(event) {
        Ok(()) => {}
        Err(TrySendError::Full(_)) => {
            // Never let a slow consumer stall the socket: a blocked reader
            // would stop answering pongs, and the heartbeat would then tear
            // down a perfectly healthy connection.
            log::warn!("subscriber of subscription {handle} is not keeping up, dropping an event");
        }
        Err(TrySendError::Closed(_)) => {
            // The caller dropped the receiver, tell the server to stop.
            let Some(subscription) = shared.rx_state.remove_subscription(handle) else {
                return;
            };
            let id = shared.next_seq();
            // Nobody waits for the acknowledgement; registering a responder
            // keeps the reader from logging it as unexpected.
            let (ack_tx, _) = oneshot::channel();
            let _ = shared.rx_state.register(Some(id), ack_tx, generation);
            let cmd = Command::Unsubscribe(Unsubscribe {
                id,
                msg_type: "unsubscribe_events".to_owned(),
                subscription: subscription.session_id,
            });
            let _ = writer_tx.send(cmd.into_tungstenite_message()).await;
        }
    }
}

/// Hand a response to the request waiting for it.
fn dispatch_response(shared: &Shared, response: Response) {
    match response.id() {
        Some(id) => match shared.rx_state.take_responder(id) {
            Some(tx) => {
                let _ = tx.send(response);
            }
            None => log::error!("no responder for id={id} {response:#?}"),
        },
        // AuthRequired is always sent unilaterally at connect time. It is never
        // a response to one of our commands, so it is simply ignored.
        None if matches!(response, Response::AuthRequired(_)) => {
            log::trace!("Ignoring {response:?}");
        }
        None => match shared.rx_state.take_untagged() {
            Some(tx) => {
                let _ = tx.send(response);
            }
            None => log::error!("no untagged responder for {response:#?}"),
        },
    }
}

/// Pings the server and declares the connection dead when no pong comes back.
pub(super) async fn heartbeat_task(
    shared: Arc<Shared>,
    writer_tx: Sender<Message>,
    dead: watch::Sender<bool>,
    generation: u64,
    every: Duration,
    pong_timeout: Duration,
) {
    let mut ticker = interval(every);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    // The first tick of an interval completes immediately.
    ticker.tick().await;

    loop {
        ticker.tick().await;

        if !shared.is_authenticated() {
            // Home Assistant only answers pings of an authenticated session.
            continue;
        }

        let id = shared.next_seq();
        let (tx, rx) = oneshot::channel();
        if shared.rx_state.register(Some(id), tx, generation).is_err() {
            return;
        }

        let cmd = Command::Ping(Ask {
            id,
            msg_type: "ping".to_owned(),
        });
        if writer_tx
            .send(cmd.into_tungstenite_message())
            .await
            .is_err()
        {
            return;
        }

        match timeout(pong_timeout, rx).await {
            Ok(Ok(Response::Pong(_))) => {}
            Ok(Ok(other)) => log::warn!("unexpected response to heartbeat ping: {other:?}"),
            Ok(Err(_dropped)) => {
                log::warn!("heartbeat interrupted");
                return;
            }
            Err(_elapsed) => {
                log::warn!("no pong within {pong_timeout:?}, treating the connection as dead");
                dead.send_replace(true);
                return;
            }
        }
    }
}
