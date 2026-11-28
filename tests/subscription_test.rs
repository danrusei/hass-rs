//! Tests for event subscriptions, including across reconnections.

mod mock;

use futures_util::{SinkExt, StreamExt};
use hass_rs::client::{HassClient, ReconnectOptions};
use mock::*;
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::time::{sleep, timeout};
use tokio_tungstenite::accept_async;
use tokio_tungstenite::tungstenite::Message;

/// Event subscriptions must survive a reconnection: the receiver the caller
/// already holds keeps receiving events from the restored subscription.
#[tokio::test]
async fn restores_event_subscriptions_after_reconnect() {
    let (listener, url) = bind().await;
    let (drop_tx, drop_rx) = oneshot::channel::<()>();

    let server = tokio::spawn(async move {
        // First session.
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = accept_async(stream).await.unwrap();
        handshake(&mut ws).await;

        let msg = ws.next().await.unwrap().unwrap();
        let text = msg.to_text().unwrap().to_owned();
        assert!(text.contains(r#""type":"subscribe_events""#), "{text}");
        let first_session_id = id_of(&text);
        ack(&mut ws, first_session_id).await;

        // Give the client time to register the subscription, then prove it is
        // live by sending an event.
        sleep(Duration::from_millis(100)).await;
        ws.send(Message::Text(event_json(first_session_id).into()))
            .await
            .unwrap();

        drop_rx.await.unwrap();
        drop(ws);

        // Second session: the subscription must be restored with a new id.
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = accept_async(stream).await.unwrap();
        handshake(&mut ws).await;

        let msg = ws.next().await.unwrap().unwrap();
        let text = msg.to_text().unwrap().to_owned();
        assert!(
            text.contains(r#""type":"subscribe_events""#),
            "the subscription was not restored: {text}"
        );
        let second_session_id = id_of(&text);
        assert_ne!(
            second_session_id, first_session_id,
            "the restored subscription must use an id of the new session"
        );
        ack(&mut ws, second_session_id).await;

        sleep(Duration::from_millis(100)).await;
        ws.send(Message::Text(event_json(second_session_id).into()))
            .await
            .unwrap();

        while let Some(Ok(_)) = ws.next().await {}
    });

    let client = HassClient::new_with_options(&url, fast_options())
        .await
        .unwrap();
    client.auth_with_longlivedtoken("test_token").await.unwrap();

    let mut events = client.subscribe_event("state_changed").await.unwrap();
    let first = timeout(Duration::from_secs(3), events.recv())
        .await
        .expect("no event on the first connection")
        .expect("subscription receiver closed");
    assert_eq!(first.event.event_type, "state_changed");

    // Now kill the socket and expect the same receiver to keep working.
    drop_tx.send(()).unwrap();

    let second = timeout(Duration::from_secs(5), events.recv())
        .await
        .expect("no event after the reconnection on the same receiver")
        .expect("subscription receiver closed");
    assert_eq!(second.event.event_type, "state_changed");
    // The server used a new id for the restored subscription, but the caller
    // keeps seeing the original one.
    assert_eq!(
        second.id, first.id,
        "the subscription id seen by the caller must not change on reconnect"
    );

    drop(client);
    let _ = timeout(Duration::from_secs(5), server).await;
}

/// An event that follows the subscribe acknowledgement with no delay must still
/// be delivered: the subscription is registered before the command is sent, so
/// the acknowledgement cannot arrive before the route exists.
#[tokio::test]
async fn events_arriving_with_the_acknowledgement_are_delivered() {
    let (listener, url) = bind().await;

    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = accept_async(stream).await.unwrap();
        handshake(&mut ws).await;

        let msg = ws.next().await.unwrap().unwrap();
        let id = id_of(msg.to_text().unwrap());
        ack(&mut ws, id).await;
        // No sleep: the event races the acknowledgement on purpose.
        ws.send(Message::Text(event_json(id).into())).await.unwrap();

        while let Some(Ok(_)) = ws.next().await {}
    });

    let client = HassClient::new_with_options(&url, fast_options())
        .await
        .unwrap();
    client.auth_with_longlivedtoken("test_token").await.unwrap();

    let mut events = client.subscribe_event("state_changed").await.unwrap();
    let event = timeout(Duration::from_secs(3), events.recv())
        .await
        .expect("the event sent with the acknowledgement was lost")
        .expect("subscription receiver closed");
    assert_eq!(event.event.event_type, "state_changed");

    drop(client);
    let _ = timeout(Duration::from_secs(5), server).await;
}

/// Unsubscribing after a reconnection must stick: the subscription must not be
/// restored again on the next reconnection.
#[tokio::test]
async fn unsubscribe_after_reconnect_is_not_restored_again() {
    let (listener, url) = bind().await;
    let (third_tx, third_rx) = oneshot::channel::<Option<String>>();

    let server = tokio::spawn(async move {
        // First session: acknowledge the subscription, then drop the socket.
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = accept_async(stream).await.unwrap();
        handshake(&mut ws).await;
        let text = ws
            .next()
            .await
            .unwrap()
            .unwrap()
            .to_text()
            .unwrap()
            .to_owned();
        ack(&mut ws, id_of(&text)).await;
        sleep(Duration::from_millis(100)).await;
        drop(ws);

        // Second session: the subscription is restored under a new id.
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = accept_async(stream).await.unwrap();
        handshake(&mut ws).await;
        let text = ws
            .next()
            .await
            .unwrap()
            .unwrap()
            .to_text()
            .unwrap()
            .to_owned();
        let restored_id = id_of(&text);
        ack(&mut ws, restored_id).await;
        sleep(Duration::from_millis(100)).await;
        ws.send(Message::Text(event_json(restored_id).into()))
            .await
            .unwrap();

        // The unsubscribe must address the id of *this* session.
        let text = ws
            .next()
            .await
            .unwrap()
            .unwrap()
            .to_text()
            .unwrap()
            .to_owned();
        assert!(text.contains(r#""type":"unsubscribe_events""#), "{text}");
        let unsubscribe: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(unsubscribe["subscription"].as_u64(), Some(restored_id));
        ack(&mut ws, id_of(&text)).await;
        sleep(Duration::from_millis(100)).await;
        drop(ws);

        // Third session: nothing may be re-subscribed.
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = accept_async(stream).await.unwrap();
        handshake(&mut ws).await;
        let next = timeout(Duration::from_millis(500), ws.next())
            .await
            .ok()
            .flatten()
            .and_then(Result::ok)
            .map(|message| message.to_text().unwrap().to_owned());
        third_tx.send(next).unwrap();
        while let Some(Ok(_)) = ws.next().await {}
    });

    let client = HassClient::new_with_options(&url, fast_options())
        .await
        .unwrap();
    client.auth_with_longlivedtoken("test_token").await.unwrap();
    let mut events = client.subscribe_event("state_changed").await.unwrap();

    let event = timeout(Duration::from_secs(5), events.recv())
        .await
        .expect("no event after the reconnection")
        .expect("subscription receiver closed");
    client.unsubscribe_event(event.id).await.unwrap();

    let restored = third_rx.await.unwrap();
    assert!(
        restored.is_none(),
        "an unsubscribed subscription was restored: {restored:?}"
    );

    drop(client);
    let _ = timeout(Duration::from_secs(5), server).await;
}

/// A burst of events larger than the old 20-slot buffer reaches a consumer that
/// is briefly busy.
#[tokio::test]
async fn event_bursts_are_buffered() {
    const BURST: usize = 500;
    let (listener, url) = bind().await;

    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = accept_async(stream).await.unwrap();
        handshake(&mut ws).await;
        let text = ws
            .next()
            .await
            .unwrap()
            .unwrap()
            .to_text()
            .unwrap()
            .to_owned();
        let id = id_of(&text);
        ack(&mut ws, id).await;
        for _ in 0..BURST {
            ws.send(Message::Text(event_json(id).into())).await.unwrap();
        }
        while let Some(Ok(_)) = ws.next().await {}
    });

    let client = HassClient::new_with_options(&url, fast_options())
        .await
        .unwrap();
    client.auth_with_longlivedtoken("test_token").await.unwrap();
    let mut events = client.subscribe_event("state_changed").await.unwrap();

    // The consumer is busy while the burst arrives.
    sleep(Duration::from_millis(300)).await;
    let mut received = 0;
    while let Ok(Some(_)) = timeout(Duration::from_millis(300), events.recv()).await {
        received += 1;
    }
    assert_eq!(received, BURST, "events of the burst were dropped");

    drop(client);
    let _ = timeout(Duration::from_secs(5), server).await;
}

/// Beyond `event_buffer` a lagging consumer loses events, but the connection
/// stays usable for commands.
#[tokio::test]
async fn overflowing_event_buffer_keeps_the_connection_usable() {
    let (listener, url) = bind().await;

    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = accept_async(stream).await.unwrap();
        handshake(&mut ws).await;
        let text = ws
            .next()
            .await
            .unwrap()
            .unwrap()
            .to_text()
            .unwrap()
            .to_owned();
        let id = id_of(&text);
        ack(&mut ws, id).await;
        for _ in 0..50 {
            ws.send(Message::Text(event_json(id).into())).await.unwrap();
        }
        let text = ws
            .next()
            .await
            .unwrap()
            .unwrap()
            .to_text()
            .unwrap()
            .to_owned();
        assert!(text.contains(r#""type":"ping""#), "{text}");
        ws.send(Message::Text(
            format!(r#"{{"id":{},"type":"pong"}}"#, id_of(&text)).into(),
        ))
        .await
        .unwrap();
        while let Some(Ok(_)) = ws.next().await {}
    });

    let options = ReconnectOptions {
        event_buffer: 5,
        ..fast_options()
    };
    let client = HassClient::new_with_options(&url, options).await.unwrap();
    client.auth_with_longlivedtoken("test_token").await.unwrap();
    let mut events = client.subscribe_event("state_changed").await.unwrap();

    sleep(Duration::from_millis(300)).await;
    timeout(Duration::from_secs(2), client.ping())
        .await
        .expect("ping hung behind a lagging subscriber")
        .unwrap();

    let mut received = 0;
    while let Ok(Some(_)) = timeout(Duration::from_millis(200), events.recv()).await {
        received += 1;
    }
    assert_eq!(received, 5, "the buffer holds exactly event_buffer events");

    drop(client);
    let _ = timeout(Duration::from_secs(5), server).await;
}
