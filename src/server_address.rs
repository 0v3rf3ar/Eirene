use std::{
    io,
    net::{Ipv4Addr, TcpListener, UdpSocket},
};

/// Bind atomically. Never reuse another service's listener or silently move a
/// configured port (a reverse proxy may already point at that port).
pub fn bind_service(bind: Ipv4Addr, port: u16, service: &str) -> io::Result<TcpListener> {
    TcpListener::bind((bind, port)).map_err(|error| {
        if error.kind() == io::ErrorKind::AddrInUse {
            io::Error::new(
                error.kind(),
                format!("{service} port {port} is in use. Choose a different or random port."),
            )
        } else {
            error
        }
    })
}

#[test]
fn browser_services_keep_distinct_listeners() -> io::Result<()> {
    let host = Ipv4Addr::LOCALHOST;
    let oauth = TcpListener::bind((host, 0))?;
    let artifacts = bind_service(host, 0, "Artifact")?;
    let remote = bind_service(host, 0, "Remote control")?;
    assert_ne!(oauth.local_addr()?, artifacts.local_addr()?);
    assert_ne!(oauth.local_addr()?, remote.local_addr()?);
    assert_ne!(artifacts.local_addr()?, remote.local_addr()?);
    let port = artifacts.local_addr()?.port();
    let error = bind_service(host, port, "Remote control").unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::AddrInUse);
    assert!(error.to_string().contains(&port.to_string()));
    Ok(())
}

pub fn lan_address() -> io::Result<Ipv4Addr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    socket.connect(("192.0.2.1", 9))?;
    match socket.local_addr()?.ip() {
        std::net::IpAddr::V4(address) if !address.is_loopback() => Ok(address),
        _ => Err(io::Error::other(
            "Could not find this machine's LAN address",
        )),
    }
}

pub fn pairing_path(path: &str) -> io::Result<String> {
    let path = path.trim().trim_matches('/');
    if path.len() > 128
        || path.split('/').any(|segment| {
            segment.is_empty()
                || !segment
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        })
    {
        return Err(io::Error::other(
            "Use a path like /remote or /eirene/remote with letters, digits, hyphens, or underscores.",
        ));
    }
    Ok(format!("/{path}/"))
}

pub fn domain_name(input: &str) -> io::Result<String> {
    let domain = input.trim().trim_end_matches('.').to_ascii_lowercase();
    if domain.len() > 253
        || !domain.contains('.')
        || domain.split('.').any(|label| {
            label.is_empty()
                || label.len() > 63
                || label.starts_with('-')
                || label.ends_with('-')
                || !label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
    {
        return Err(io::Error::other(
            "Enter a hostname such as eirene.example.com.",
        ));
    }
    Ok(domain)
}
