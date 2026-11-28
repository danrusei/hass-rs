//! Opening the websocket, with TLS for `wss://` urls.
//!
//! TLS support comes from the crate features `rustls-tls` (the default),
//! `rustls-tls-native-roots` and `native-tls`. Without any of them a `wss://`
//! url fails with `TlsFeatureNotEnabled`.

use super::tasks::WsStream;
use tokio_tungstenite::tungstenite::Error;

/// Connect to `url`, a `ws://` or a `wss://` websocket url.
pub(super) async fn connect(url: &str) -> Result<WsStream, Error> {
    install_crypto_provider();
    let (ws, _response) = tokio_tungstenite::connect_async(url).await?;
    Ok(ws)
}

/// rustls needs a process-wide crypto provider, and tokio-tungstenite does not
/// pick one. Install ring unless the application already installed one; doing
/// it here, rather than through rustls' crate features, keeps working when
/// another dependency enables a second provider.
#[cfg(any(feature = "rustls-tls", feature = "rustls-tls-native-roots"))]
fn install_crypto_provider() {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        // Fails only when another thread installed one first, which is fine.
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
}

#[cfg(not(any(feature = "rustls-tls", feature = "rustls-tls-native-roots")))]
fn install_crypto_provider() {}
