use std::net::SocketAddr;

use tokio::net::TcpListener;

use crate::state::boot_state;

/// Failure while starting or running the server.
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    /// The caller asked for a non-loopback address.
    #[error("bind address is not loopback")]
    NotLoopback,
    /// The socket could not be bound.
    #[error("failed to bind {addr}: {source}")]
    Bind {
        /// Address that failed.
        addr: SocketAddr,
        /// OS error from the bind.
        #[source]
        source: std::io::Error,
    },
    /// The initial ready event could not be encoded.
    #[error("failed to record ready event")]
    Ready,
    /// The accept loop stopped.
    #[error("server stopped: {source}")]
    Serve {
        /// OS error from the accept loop.
        #[source]
        source: std::io::Error,
    },
}

/// Bind `addr` and serve until Ctrl-C.
///
/// `addr` must be a loopback address. A non-loopback address returns
/// [`ServeError::NotLoopback`] and does not open a socket.
pub async fn serve(addr: SocketAddr) -> Result<(), ServeError> {
    if !addr.ip().is_loopback() {
        tracing::warn!("refused non-loopback bind");
        return Err(ServeError::NotLoopback);
    }
    let app = crate::routes::router(boot_state()?);
    let listener = match TcpListener::bind(addr).await {
        Ok(listener) => listener,
        Err(source) => {
            tracing::warn!("failed to bind");
            return Err(ServeError::Bind { addr, source });
        }
    };
    let bound = match listener.local_addr() {
        Ok(bound) => bound,
        Err(source) => {
            tracing::warn!("failed to bind");
            return Err(ServeError::Bind { addr, source });
        }
    };
    println!("listening {bound}");
    tracing::info!(%bound, "listening");
    let result = axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
            tracing::info!("shutdown requested");
        })
        .await
        .map_err(|source| ServeError::Serve { source });
    match &result {
        Ok(()) => tracing::info!("server stopped"),
        Err(err) => tracing::warn!(error = %err, "server stopped"),
    }
    result
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    use super::serve;

    #[tokio::test]
    async fn serve_refuses_non_loopback_without_binding() {
        let addr: SocketAddr = match "0.0.0.0:9".parse() {
            Ok(addr) => addr,
            Err(err) => panic!("static address: {err}"),
        };
        match serve(addr).await {
            Ok(()) => panic!("non-loopback bind was accepted"),
            Err(err) => assert_eq!(err.to_string(), "bind address is not loopback"),
        }
    }
}
