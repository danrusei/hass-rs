//! `wss://` connections through the TLS proxy started by `tests/ha/setup.sh`,
//! for each TLS crate feature.
//!
//! ```sh
//! eval "$(tests/ha/setup.sh)"
//! # default features: the test CA is not trusted and must be rejected
//! cargo test --test live_tls_test -- --ignored --test-threads=1
//! # trust the test CA through SSL_CERT_FILE
//! SSL_CERT_FILE=$HASS_CA cargo test --test live_tls_test \
//!     --features rustls-tls-native-roots -- --ignored --test-threads=1
//! SSL_CERT_FILE=$HASS_CA cargo test --test live_tls_test \
//!     --no-default-features --features native-tls -- --ignored --test-threads=1
//! ```

mod live;

use hass_rs::HassClient;
use tokio::net::TcpListener;

#[cfg(any(
    feature = "rustls-tls",
    feature = "rustls-tls-native-roots",
    feature = "native-tls"
))]
fn tls_url() -> String {
    std::env::var("HASS_TLS_URL")
        .unwrap_or_else(|_| "wss://localhost:8443/api/websocket".to_owned())
}

/// Without a TLS feature a `wss://` url is reported as such, not as an obscure
/// connection failure. Needs no Home Assistant.
#[cfg(not(any(
    feature = "rustls-tls",
    feature = "rustls-tls-native-roots",
    feature = "native-tls"
)))]
#[tokio::test]
async fn wss_without_a_tls_feature_is_reported() {
    use hass_rs::HassError;
    use tokio_tungstenite::tungstenite::error::{Error, UrlError};

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { while listener.accept().await.is_ok() {} });

    let err = HassClient::new(&format!("wss://127.0.0.1:{port}/api/websocket"))
        .await
        .err()
        .expect("a wss:// url connected without TLS support");
    assert!(
        matches!(
            err,
            HassError::TungsteniteError(Error::Url(UrlError::TlsFeatureNotEnabled))
        ),
        "unexpected error: {err:?}"
    );
}

/// With TLS enabled the client really speaks TLS: a plain TCP peer that hangs
/// up fails the handshake. Needs no Home Assistant.
#[cfg(any(
    feature = "rustls-tls",
    feature = "rustls-tls-native-roots",
    feature = "native-tls"
))]
#[tokio::test]
async fn wss_performs_a_tls_handshake() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            drop(stream);
        }
    });

    let err = HassClient::new(&format!("wss://127.0.0.1:{port}/api/websocket"))
        .await
        .err()
        .expect("connected to a peer that does not speak TLS");
    let message = format!("{err:?}");
    assert!(
        !message.contains("TlsFeatureNotEnabled"),
        "TLS is not enabled: {message}"
    );
}

/// The default `rustls-tls` feature trusts the public root certificates only,
/// so the self-signed test CA must be rejected.
#[cfg(all(
    feature = "rustls-tls",
    not(feature = "rustls-tls-native-roots"),
    not(feature = "native-tls")
))]
#[tokio::test]
#[ignore = "needs the TLS proxy of tests/ha/setup.sh"]
async fn untrusted_certificate_is_rejected() {
    let err = HassClient::new(&tls_url())
        .await
        .err()
        .expect("a certificate of an unknown CA was accepted");
    let message = format!("{err:?}");
    assert!(
        message.contains("UnknownIssuer") || message.contains("certificate"),
        "unexpected error: {message}"
    );
}

/// With the test CA trusted through `SSL_CERT_FILE`, the client works over
/// wss:// and recovers when the TLS proxy restarts.
#[cfg(any(feature = "rustls-tls-native-roots", feature = "native-tls"))]
#[tokio::test]
#[ignore = "needs the TLS proxy of tests/ha/setup.sh and SSL_CERT_FILE=$HASS_CA"]
async fn works_over_wss_and_reconnects() {
    use hass_rs::{ConnectionState, ReconnectOptions};
    use std::time::Duration;
    use tokio::time::timeout;

    let options = ReconnectOptions {
        initial_delay: Duration::from_millis(500),
        max_delay: Duration::from_secs(2),
        ..ReconnectOptions::default()
    };
    let client = HassClient::new_with_options(&tls_url(), options)
        .await
        .expect("failed to connect over wss://, is SSL_CERT_FILE set to $HASS_CA?");
    client
        .auth_with_longlivedtoken(&live::token())
        .await
        .expect("failed to authenticate");
    client.ping().await.expect("ping");

    let mut events = client
        .subscribe_event("state_changed")
        .await
        .expect("subscribe_event");
    let before = live::toggle_and_wait(&client, &mut events).await;

    // Restarting the proxy drops the TLS connection; the client must
    // reconnect over TLS and restore the subscription.
    let mut state = client.watch_connection_state();
    let status = std::process::Command::new("docker")
        .args(["restart", "hass-rs-test-proxy"])
        .stdout(std::process::Stdio::null())
        .status()
        .expect("failed to run docker");
    assert!(status.success(), "docker restart failed");

    timeout(
        Duration::from_secs(30),
        state.wait_for(|s| *s != ConnectionState::Connected),
    )
    .await
    .expect("the connection did not drop when the proxy restarted")
    .expect("state channel closed");
    timeout(
        Duration::from_secs(60),
        state.wait_for(|s| matches!(s, ConnectionState::Connected | ConnectionState::Closed)),
    )
    .await
    .expect("the client did not reconnect over wss://")
    .expect("state channel closed");
    assert_eq!(client.connection_state(), ConnectionState::Connected);

    let after = live::toggle_and_wait(&client, &mut events).await;
    assert_eq!(after.id, before.id);
}
