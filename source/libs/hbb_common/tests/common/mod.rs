use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite};
use tokio_rustls::TlsAcceptor;

pub async fn assert_no_tls_request<S: AsyncRead + AsyncWrite + Unpin>(
    acceptor: &TlsAcceptor,
    socket: S,
) {
    // Schannel can send its final handshake bytes before validating the certificate.
    // A rejected session must never carry an HTTP CONNECT or WebSocket upgrade.
    if let Ok(mut tls) = acceptor.accept(socket).await {
        assert!(
            matches!(tls.read(&mut [0]).await, Ok(0) | Err(_)),
            "received application data after certificate rejection"
        );
    }
}
