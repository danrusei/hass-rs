//! State shared between the [`HassClient`](super::HassClient) handle and the
//! background connection tasks.

use super::options::{ConnectionState, ReconnectOptions};
use crate::types::{Response, WSEvent};

use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use tokio::sync::mpsc::Sender;
use tokio::sync::oneshot::Sender as OneShotSender;
use tokio::sync::{watch, Mutex as AsyncMutex};
use tokio_tungstenite::tungstenite::Message;

/// A command on its way from the client handle to the supervisor, stamped with
/// the session generation it was created for.
pub(super) struct Outbound {
    pub(super) generation: u64,
    pub(super) message: Message,
}

/// A live event subscription.
///
/// Events are routed by the id the *current* session uses for the
/// subscription (`session_id`), while callers keep addressing it by its
/// *handle*: the id of the command that created it. Delivered events carry the
/// handle, so the id a caller sees never changes across reconnections.
pub(super) struct Subscription {
    pub(super) event_type: String,
    pub(super) session_id: u64,
    pub(super) sender: Sender<WSEvent>,
}

#[derive(Default)]
struct SubscriptionRegistry {
    by_handle: HashMap<u64, Subscription>,
    by_session_id: HashMap<u64, u64>,
}

impl SubscriptionRegistry {
    fn insert(&mut self, handle: u64, subscription: Subscription) {
        self.by_session_id.insert(subscription.session_id, handle);
        self.by_handle.insert(handle, subscription);
    }

    /// Point an existing subscription at the id it got in a new session.
    fn retarget(&mut self, handle: u64, session_id: u64) {
        if let Some(subscription) = self.by_handle.get_mut(&handle) {
            self.by_session_id.remove(&subscription.session_id);
            subscription.session_id = session_id;
            self.by_session_id.insert(session_id, handle);
        }
    }

    fn remove(&mut self, handle: u64) -> Option<Subscription> {
        let subscription = self.by_handle.remove(&handle)?;
        self.by_session_id.remove(&subscription.session_id);
        Some(subscription)
    }

    fn remove_closed(&mut self) {
        self.by_handle
            .retain(|_, subscription| !subscription.sender.is_closed());
        let alive = &self.by_handle;
        self.by_session_id
            .retain(|_, handle| alive.contains_key(handle));
    }

    fn clear(&mut self) {
        self.by_handle.clear();
        self.by_session_id.clear();
    }
}

/// Request bookkeeping and subscriptions, shared by the client and the reader.
#[derive(Default)]
pub(super) struct ReceiverState {
    /// Whether the socket of the current session is up. Turned off *before*
    /// pending requests are drained, so a request can never register into a
    /// map that nobody will drain.
    session_open: AtomicBool,
    /// Bumped for every session. A request is only registered for the
    /// generation it was created for, so a request racing with a reconnection
    /// is refused instead of waiting for a response that can never come.
    generation: AtomicU64,
    subscriptions: Mutex<SubscriptionRegistry>,
    pending_requests: Mutex<HashMap<u64, OneShotSender<Response>>>,
    untagged_request: Mutex<Option<OneShotSender<Response>>>,
}

impl ReceiverState {
    /// Start a new session and return its generation.
    pub(super) fn begin_session(&self) -> u64 {
        // Hold the request lock so `register` observes the generation and the
        // open flag change together.
        let _pending = self.pending_requests.lock();
        let _untagged = self.untagged_request.lock();
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.session_open.store(true, Ordering::SeqCst);
        generation
    }

    pub(super) fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    pub(super) fn close_session(&self) {
        self.session_open.store(false, Ordering::SeqCst);
    }

    fn accepts(&self, generation: u64) -> bool {
        self.session_open.load(Ordering::SeqCst)
            && self.generation.load(Ordering::SeqCst) == generation
    }

    /// Register a responder for a request of session `generation`. Refused
    /// when that session is already gone.
    pub(super) fn register(
        &self,
        id: Option<u64>,
        tx: OneShotSender<Response>,
        generation: u64,
    ) -> Result<(), ()> {
        match id {
            Some(id) => {
                let mut pending = self.pending_requests.lock();
                if !self.accepts(generation) {
                    return Err(());
                }
                pending.insert(id, tx);
            }
            None => {
                let mut slot = self.untagged_request.lock();
                if !self.accepts(generation) {
                    return Err(());
                }
                slot.replace(tx);
            }
        }
        Ok(())
    }

    pub(super) fn take_responder(&self, id: u64) -> Option<OneShotSender<Response>> {
        self.pending_requests.lock().remove(&id)
    }

    pub(super) fn take_untagged(&self) -> Option<OneShotSender<Response>> {
        self.untagged_request.lock().take()
    }

    /// Close the session for new requests and resolve every waiter with a
    /// [`Response::Close`] carrying `reason`.
    pub(super) fn fail_pending(&self, reason: &str) {
        self.close_session();

        let drained: Vec<_> = self.pending_requests.lock().drain().collect();
        for (_, tx) in drained {
            let _ = tx.send(Response::Close(reason.to_owned()));
        }
        if let Some(tx) = self.untagged_request.lock().take() {
            let _ = tx.send(Response::Close(reason.to_owned()));
        }
    }

    pub(super) fn insert_subscription(&self, handle: u64, subscription: Subscription) {
        self.subscriptions.lock().insert(handle, subscription);
    }

    /// The handle and the sender of the subscription a session id belongs to.
    pub(super) fn subscription_for_session(
        &self,
        session_id: u64,
    ) -> Option<(u64, Sender<WSEvent>)> {
        let registry = self.subscriptions.lock();
        let handle = *registry.by_session_id.get(&session_id)?;
        let subscription = registry.by_handle.get(&handle)?;
        Some((handle, subscription.sender.clone()))
    }

    /// Resolve an id given by a caller to `(handle, session id)`.
    ///
    /// Callers normally pass the handle (the id carried by delivered events),
    /// but a session id is accepted as well.
    pub(super) fn resolve(&self, id: u64) -> Option<(u64, u64)> {
        let registry = self.subscriptions.lock();
        if let Some(subscription) = registry.by_handle.get(&id) {
            return Some((id, subscription.session_id));
        }
        registry.by_session_id.get(&id).map(|handle| (*handle, id))
    }

    pub(super) fn remove_subscription(&self, handle: u64) -> Option<Subscription> {
        self.subscriptions.lock().remove(handle)
    }

    /// Subscriptions that still have a live receiver, as (handle, event type).
    pub(super) fn live_subscriptions(&self) -> Vec<(u64, String)> {
        let mut registry = self.subscriptions.lock();
        registry.remove_closed();
        registry
            .by_handle
            .iter()
            .map(|(handle, subscription)| (*handle, subscription.event_type.clone()))
            .collect()
    }

    pub(super) fn retarget_subscription(&self, handle: u64, session_id: u64) {
        self.subscriptions.lock().retarget(handle, session_id);
    }

    pub(super) fn remove_closed_subscriptions(&self) {
        self.subscriptions.lock().remove_closed();
    }

    /// Drop every subscription sender, which ends the receivers handed to callers.
    pub(super) fn close_subscriptions(&self) {
        self.subscriptions.lock().clear();
    }
}

/// Everything the connection supervisor and the public handle share.
pub(super) struct Shared {
    pub(super) url: String,
    pub(super) options: ReconnectOptions,
    /// Long lived access token, cached so the supervisor can re-authenticate.
    pub(super) token: Mutex<Option<String>>,
    /// Serialises authentication so a session is never authenticated twice.
    pub(super) auth_lock: AsyncMutex<()>,
    /// Whether the current session completed authentication.
    pub(super) authenticated: AtomicBool,
    last_sequence: AtomicU64,
    pub(super) rx_state: ReceiverState,
    /// Command queue from the client handle to the supervisor.
    pub(super) message_tx: Sender<Outbound>,
    pub(super) state_tx: watch::Sender<ConnectionState>,
}

impl Shared {
    pub(super) fn new(
        url: &str,
        options: ReconnectOptions,
        message_tx: Sender<Outbound>,
        state_tx: watch::Sender<ConnectionState>,
    ) -> Self {
        Self {
            url: url.to_owned(),
            options,
            token: Mutex::new(None),
            auth_lock: AsyncMutex::new(()),
            authenticated: AtomicBool::new(false),
            last_sequence: AtomicU64::new(1),
            rx_state: ReceiverState::default(),
            message_tx,
            state_tx,
        }
    }

    /// The next message id, as required by the websocket API.
    pub(super) fn next_seq(&self) -> u64 {
        self.last_sequence.fetch_add(1, Ordering::Relaxed)
    }

    pub(super) fn is_authenticated(&self) -> bool {
        self.authenticated.load(Ordering::SeqCst)
    }

    pub(super) fn set_authenticated(&self, authenticated: bool) {
        self.authenticated.store(authenticated, Ordering::SeqCst);
    }

    pub(super) fn set_state(&self, state: ConnectionState) {
        self.state_tx.send_replace(state);
    }
}
