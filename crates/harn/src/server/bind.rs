use std::net::{IpAddr, SocketAddr};

/// Failure while parsing a bind address.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum BindError {
    /// `host` is not an IP address.
    #[error("invalid bind address")]
    InvalidAddress,
    /// The address is not a loopback address.
    #[error("bind address is not loopback")]
    NotLoopback,
}

/// Parse `host` and `port` into a loopback socket address.
pub fn parse_bind(host: &str, port: u16) -> Result<SocketAddr, BindError> {
    let Ok(ip) = host.parse::<IpAddr>() else {
        return Err(BindError::InvalidAddress);
    };
    let addr = SocketAddr::new(ip, port);
    if !addr.ip().is_loopback() {
        return Err(BindError::NotLoopback);
    }
    Ok(addr)
}

#[cfg(test)]
mod tests {
    use super::{BindError, parse_bind};

    #[test]
    fn accepts_ipv4_and_ipv6_loopback() {
        let v4 = match parse_bind("127.0.0.1", 4097) {
            Ok(addr) => addr,
            Err(err) => panic!("ipv4 loopback: {err}"),
        };
        assert!(v4.ip().is_loopback());
        assert_eq!(v4.port(), 4097);

        let v6 = match parse_bind("::1", 4097) {
            Ok(addr) => addr,
            Err(err) => panic!("ipv6 loopback: {err}"),
        };
        assert!(v6.ip().is_loopback());
    }

    #[test]
    fn rejects_public_and_non_ip_hosts() {
        assert_eq!(parse_bind("10.1.2.3", 4097), Err(BindError::NotLoopback));
        assert_eq!(parse_bind("0.0.0.0", 9), Err(BindError::NotLoopback));
        assert_eq!(
            parse_bind("localhost", 4097),
            Err(BindError::InvalidAddress)
        );
    }
}
