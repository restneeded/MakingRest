//! TCP + TLS connection helpers. Both sides finish the TLS handshake on connect/accept
//! and expose the peer certificate for fingerprint pinning.

use crate::crypto::{TlsIdentity, cert_fingerprint};
use makingrest_wbcore::TypedFailure;
use rustls::pki_types::ServerName;
use rustls::{ClientConnection, ServerConnection, StreamOwned};
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

/// The peer's certificate, DER and fingerprint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerCert {
    pub der: Vec<u8>,
    pub fingerprint: String,
}

/// A TLS connection over TCP.
pub enum TlsStream {
    Client(StreamOwned<ClientConnection, TcpStream>),
    Server(StreamOwned<ServerConnection, TcpStream>),
}

impl TlsStream {
    pub fn set_read_timeout(&self, timeout: Option<Duration>) {
        let sock = match self {
            TlsStream::Client(s) => &s.sock,
            TlsStream::Server(s) => &s.sock,
        };
        let _ = sock.set_read_timeout(timeout);
    }

    pub fn set_write_timeout(&self, timeout: Option<Duration>) {
        let sock = match self {
            TlsStream::Client(s) => &s.sock,
            TlsStream::Server(s) => &s.sock,
        };
        let _ = sock.set_write_timeout(timeout);
    }

    /// Waits up to `timeout` for the peer to send something or hang up, without reading any
    /// of it. False when nothing came. The caller sets the read timeout again afterwards.
    pub fn wait_readable(&self, timeout: Duration) -> std::io::Result<bool> {
        let sock = match self {
            TlsStream::Client(s) => &s.sock,
            TlsStream::Server(s) => &s.sock,
        };
        sock.set_read_timeout(Some(timeout))?;
        match sock.peek(&mut [0]) {
            Ok(_) => Ok(true),
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::Interrupted
                ) =>
            {
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }

    pub fn peer_addr(&self) -> Option<std::net::SocketAddr> {
        let sock = match self {
            TlsStream::Client(s) => &s.sock,
            TlsStream::Server(s) => &s.sock,
        };
        sock.peer_addr().ok()
    }

    pub fn local_addr(&self) -> Option<std::net::SocketAddr> {
        let sock = match self {
            TlsStream::Client(s) => &s.sock,
            TlsStream::Server(s) => &s.sock,
        };
        sock.local_addr().ok()
    }
}

impl Read for TlsStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            TlsStream::Client(s) => s.read(buf),
            TlsStream::Server(s) => s.read(buf),
        }
    }
}

impl Write for TlsStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            TlsStream::Client(s) => s.write(buf),
            TlsStream::Server(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            TlsStream::Client(s) => s.flush(),
            TlsStream::Server(s) => s.flush(),
        }
    }
}

/// Connects to `endpoint` (host:port) and completes a TLS 1.3 handshake presenting
/// `identity`.
pub fn connect(
    endpoint: &str,
    identity: &TlsIdentity,
    timeout: Duration,
) -> Result<(TlsStream, PeerCert), TypedFailure> {
    let addr = endpoint
        .to_socket_addrs()
        .map_err(|e| {
            TypedFailure::new(
                "AgentUnreachable",
                format!("endpoint `{endpoint}` is not a host and port: {e}"),
                "pass the agent's endpoint as host:port, e.g. 192.168.1.20:43655",
            )
        })?
        .next()
        .ok_or_else(|| {
            TypedFailure::new(
                "AgentUnreachable",
                format!("endpoint `{endpoint}` resolved to no address"),
                "check the game PC's IP address and that both are on the same LAN",
            )
        })?;
    let mut sock = TcpStream::connect_timeout(&addr, timeout).map_err(|e| {
        TypedFailure::new(
            "AgentUnreachable",
            format!("could not connect to agent at {endpoint}: {e}"),
            "check the agent is running on the game PC, the endpoint is right, and the firewall allows TCP 43655 on private networks",
        )
    })?;
    let _ = sock.set_nodelay(true);
    let _ = sock.set_read_timeout(Some(timeout));
    let _ = sock.set_write_timeout(Some(timeout));
    let config = crate::tls::client_config(identity)?;
    let name = ServerName::try_from("makingrest.local").map_err(|e| {
        TypedFailure::new(
            "TlsConfigFailed",
            format!("bad server name: {e}"),
            "report this as a bug",
        )
    })?;
    let mut conn = ClientConnection::new(config, name).map_err(|e| {
        TypedFailure::new(
            "TlsHandshakeFailed",
            format!("could not start TLS: {e}"),
            "check both sides are MakingRest 1.3.5 or newer",
        )
    })?;
    conn.complete_io(&mut sock).map_err(|e| {
        TypedFailure::new(
            "TlsHandshakeFailed",
            format!("TLS handshake with {endpoint} failed: {e}"),
            "check the agent is running the same protocol and reachable on the LAN",
        )
    })?;
    let peer = peer_cert(conn.peer_certificates())?;
    Ok((TlsStream::Client(StreamOwned::new(conn, sock)), peer))
}

/// Performs the server side of a TLS handshake on an accepted TCP stream.
pub fn accept(
    mut sock: TcpStream,
    identity: &TlsIdentity,
    timeout: Duration,
) -> Result<(TlsStream, PeerCert), TypedFailure> {
    let _ = sock.set_nodelay(true);
    let _ = sock.set_read_timeout(Some(timeout));
    let _ = sock.set_write_timeout(Some(timeout));
    let config = crate::tls::server_config(identity)?;
    let mut conn = ServerConnection::new(config).map_err(|e| {
        TypedFailure::new(
            "TlsHandshakeFailed",
            format!("could not start TLS server: {e}"),
            "report this as a bug",
        )
    })?;
    conn.complete_io(&mut sock).map_err(|e| {
        TypedFailure::new(
            "TlsHandshakeFailed",
            format!("TLS handshake with harness failed: {e}"),
            "check the harness is paired to this agent and runs the same version",
        )
    })?;
    let peer = peer_cert(conn.peer_certificates())?;
    Ok((TlsStream::Server(StreamOwned::new(conn, sock)), peer))
}

fn peer_cert(
    certs: Option<&[rustls::pki_types::CertificateDer<'static>]>,
) -> Result<PeerCert, TypedFailure> {
    let der = certs
        .and_then(|list| list.first())
        .map(|c| c.to_vec())
        .ok_or_else(|| {
            TypedFailure::new(
                "TlsPinMismatch",
                "the peer presented no client certificate",
                "pair the agent again; both sides must present their pinned certificate",
            )
        })?;
    let fingerprint = cert_fingerprint(&der);
    Ok(PeerCert { der, fingerprint })
}
