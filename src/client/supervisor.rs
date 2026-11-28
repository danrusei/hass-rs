//! The connection supervisor: owns the socket, reconnects with a backoff and
//! restores the session every time the connection is lost.

use super::handshake::{ConnectionEnd, Handshake};
use super::options::{ConnectionState, ReconnectOptions};
use super::state::{Outbound, Shared};
use super::tasks::{heartbeat_task, reader_task, wait_dead, writer_task, WsStream};

use futures_util::StreamExt;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc::{channel, Receiver};
use tokio::sync::oneshot::Receiver as OneShotReceiver;
use tokio::sync::watch;
use tokio::time::{sleep, timeout};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;

/// Capacity of the supervisor -> socket writer queue.
const WRITE_QUEUE: usize = 20;
/// Reported to callers whose request was in flight when a session died
/// without a close frame.
const CLOSE_REASON_LOST: &str = "connection lost";

/// Keeps the connection alive until the client is dropped or gives up.
pub(super) async fn supervise(
    shared: Arc<Shared>,
    mut outbound: Receiver<Outbound>,
    initial: WsStream,
    mut shutdown: OneShotReceiver<()>,
) {
    let mut connection = Some(initial);
    let mut attempt: u32 = 0;

    loop {
        // The first session is set up by the caller through
        // `auth_with_longlivedtoken`; every later one is restored here.
        let (ws, restore) = match connection.take() {
            Some(ws) => (ws, false),
            None => {
                if !shared.options.enabled {
                    log::info!("connection lost, automatic reconnection is disabled");
                    return close(&shared);
                }

                attempt += 1;
                if shared.options.max_attempts.is_some_and(|max| attempt > max) {
                    log::error!(
                        "giving up after {} failed reconnection attempts",
                        attempt - 1
                    );
                    return close(&shared);
                }

                let delay = backoff_delay(&shared.options, attempt);
                log::warn!("reconnecting in {delay:?} (attempt {attempt})");
                shared.set_state(ConnectionState::Disconnected);
                tokio::select! {
                    _ = sleep(delay) => {}
                    _ = &mut shutdown => return close(&shared),
                }

                shared.set_state(ConnectionState::Connecting);
                match reconnect(&shared).await {
                    Some(ws) => (ws, true),
                    None => continue,
                }
            }
        };

        let end = run_connection(&shared, &mut outbound, ws, &mut shutdown, restore).await;

        // The session is gone: refuse new commands, resolve every waiter and
        // drop the frames that were queued for the dead socket.
        shared.set_authenticated(false);
        shared.rx_state.fail_pending(CLOSE_REASON_LOST);
        shared.rx_state.remove_closed_subscriptions();
        while outbound.try_recv().is_ok() {}
        shared.set_state(ConnectionState::Disconnected);

        match end {
            ConnectionEnd::Shutdown => return close(&shared),
            ConnectionEnd::Fatal(reason) => {
                log::error!("the session cannot be restored: {reason}");
                return close(&shared);
            }
            ConnectionEnd::Lost { was_connected } => {
                if was_connected {
                    attempt = 0;
                }
            }
        }
    }
}

/// Stop for good: end the subscriber channels and publish `Closed`.
fn close(shared: &Shared) {
    shared.rx_state.close_subscriptions();
    shared.set_state(ConnectionState::Closed);
}

/// Open a new socket, bounded by the handshake timeout so an unreachable host
/// cannot stall the supervisor for minutes.
async fn reconnect(shared: &Shared) -> Option<WsStream> {
    let limit = shared.options.handshake_timeout;
    match timeout(limit, connect_async(&shared.url)).await {
        Ok(Ok((ws, _))) => Some(ws),
        Ok(Err(err)) => {
            log::warn!("reconnect attempt failed: {err:#}");
            None
        }
        Err(_elapsed) => {
            log::warn!("reconnect attempt timed out after {limit:?}");
            None
        }
    }
}

/// Runs one websocket session and reports how it ended.
///
/// `restore` asks for re-authentication and re-subscription on this socket.
/// It is false for the first connection, whose session the caller sets up
/// itself: restoring it here as well would race into a double authentication.
async fn run_connection(
    shared: &Arc<Shared>,
    outbound: &mut Receiver<Outbound>,
    ws: WsStream,
    shutdown: &mut OneShotReceiver<()>,
    restore: bool,
) -> ConnectionEnd {
    let (sink, source) = ws.split();
    let (writer_tx, writer_rx) = channel::<Message>(WRITE_QUEUE);
    let (dead_tx, mut dead_rx) = watch::channel(false);

    shared.set_authenticated(false);
    let generation = shared.rx_state.begin_session();

    let writer = tokio::spawn(writer_task(
        sink,
        writer_rx,
        dead_tx.clone(),
        shared.options.write_timeout,
    ));
    let reader = tokio::spawn(reader_task(
        source,
        shared.clone(),
        writer_tx.clone(),
        dead_tx.clone(),
        generation,
    ));

    // Restore the session before exposing it to callers: commands only flow
    // into an authenticated socket.
    let handshake = if restore {
        Handshake {
            shared,
            writer_tx: &writer_tx,
            dead: dead_rx.clone(),
            generation,
        }
        .run()
        .await
    } else {
        Ok(())
    };

    let mut heartbeat = None;
    let end = match handshake {
        Err(end) => end,
        Ok(()) => {
            shared.set_state(ConnectionState::Connected);
            heartbeat = shared.options.heartbeat_interval.map(|every| {
                tokio::spawn(heartbeat_task(
                    shared.clone(),
                    writer_tx.clone(),
                    dead_tx.clone(),
                    generation,
                    every,
                    shared.options.heartbeat_timeout,
                ))
            });
            forward_commands(outbound, &writer_tx, &mut dead_rx, shutdown, generation).await
        }
    };

    writer.abort();
    reader.abort();
    if let Some(task) = heartbeat {
        task.abort();
    }
    let _ = writer.await;
    let _ = reader.await;

    end
}

/// Forward the caller's commands to the socket until the session ends.
async fn forward_commands(
    outbound: &mut Receiver<Outbound>,
    writer_tx: &tokio::sync::mpsc::Sender<Message>,
    dead: &mut watch::Receiver<bool>,
    shutdown: &mut OneShotReceiver<()>,
    generation: u64,
) -> ConnectionEnd {
    const LOST: ConnectionEnd = ConnectionEnd::Lost {
        was_connected: true,
    };

    loop {
        tokio::select! {
            _ = wait_dead(dead) => return LOST,
            _ = &mut *shutdown => return ConnectionEnd::Shutdown,
            command = outbound.recv() => match command {
                None => return ConnectionEnd::Shutdown,
                Some(command) if command.generation != generation => {
                    // Queued for a session that died before it was sent; its
                    // caller has already been told it failed.
                    log::debug!("dropping a command queued for a previous session");
                }
                Some(command) => {
                    if writer_tx.send(command.message).await.is_err() {
                        return LOST;
                    }
                }
            },
        }
    }
}

/// Delay before reconnection attempt number `attempt` (1-based).
fn backoff_delay(options: &ReconnectOptions, attempt: u32) -> Duration {
    let exponent = attempt.saturating_sub(1).min(16);
    let delay = options
        .initial_delay
        .saturating_mul(1u32 << exponent)
        .min(options.max_delay);

    // Spread reconnections of many clients so they do not hit the server in
    // lockstep after a restart. No RNG dependency, subsecond nanos are enough.
    let jitter_ceiling = (delay.as_millis() / 4) as u64;
    if jitter_ceiling == 0 {
        return delay;
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.subsec_nanos() as u64)
        .unwrap_or_default();
    delay + Duration::from_millis(nanos % jitter_ceiling)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_and_is_capped() {
        let options = ReconnectOptions {
            initial_delay: Duration::from_millis(100),
            max_delay: Duration::from_millis(1000),
            ..ReconnectOptions::default()
        };
        let within = |attempt, base: u64| {
            let delay = backoff_delay(&options, attempt).as_millis() as u64;
            assert!(
                (base..=base + base / 4).contains(&delay),
                "attempt {attempt}: {delay}ms not in {base}ms + 25%"
            );
        };
        within(1, 100);
        within(2, 200);
        within(3, 400);
        within(4, 800);
        within(5, 1000);
        within(u32::MAX, 1000);
    }
}
