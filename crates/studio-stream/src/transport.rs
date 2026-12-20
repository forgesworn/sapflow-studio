//! An RTMPS address contains no publish key. Even a successful connection
//! check cannot publish anything. Starting a take always verifies a new socket.
use super::*;
use rustls::{ClientConfig, ClientConnection, RootCertStore, pki_types::ServerName};
use std::{
    net::{IpAddr, ToSocketAddrs},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
};

const ADDRESS: &str = "Enter rtmps://host/application with the key in its own field.";
pub(super) const LOOKUP: &str = "A server lookup is still running. Try again shortly.";
pub(super) const REACH: &str = "Cannot reach the server. Check the address and connection.";
const CERT: &str = "Could not verify the secure connection. Check the server name and certificate.";

#[derive(Clone)]
pub struct Endpoint {
    host: String,
    port: u16,
    pub(super) app: String,
    pub(super) url: String,
}

#[derive(Clone)]
pub struct RemoteServer {
    pub(super) endpoint: Endpoint,
    pub(super) key: String,
    pub audio_fallback: bool,
    pub secondary: Option<crate::Secondary>,
}

impl RemoteServer {
    pub fn host(&self) -> &str {
        self.endpoint.host()
    }
}

impl Endpoint {
    pub fn parse(url: &str) -> Result<Self> {
        if !url.is_ascii() || url.len() > 512 {
            return Err(ADDRESS);
        }
        let (authority, path) = url
            .strip_prefix("rtmps://")
            .and_then(|s| s.split_once('/'))
            .ok_or(ADDRESS)?;
        let app = path.strip_suffix('/').unwrap_or(path);
        if app.is_empty()
            || matches!(app, "." | "..")
            || app.len() > 128
            || !app
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))
        {
            return Err(ADDRESS);
        }
        let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
            let (ip, port) = rest.split_once(']').ok_or(ADDRESS)?;
            ip.parse::<std::net::Ipv6Addr>().map_err(|_| ADDRESS)?;
            (
                ip,
                if port.is_empty() {
                    None
                } else {
                    Some(port.strip_prefix(':').ok_or(ADDRESS)?)
                },
            )
        } else {
            let (name, port) = authority
                .split_once(':')
                .map_or((authority, None), |(h, p)| (h, Some(p)));
            if name.len() > 253
                || name.split('.').any(|s| {
                    s.is_empty()
                        || s.len() > 63
                        || s.starts_with('-')
                        || s.ends_with('-')
                        || !s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
                })
                || (name.bytes().all(|b| b.is_ascii_digit() || b == b'.')
                    && name.parse::<IpAddr>().is_err())
            {
                return Err(ADDRESS);
            }
            (name, port)
        };
        let port = match port {
            None => 443,
            Some(s) if s.len() <= 5 && s.bytes().all(|b| b.is_ascii_digit()) => {
                s.parse::<u16>().ok().filter(|p| *p > 0).ok_or(ADDRESS)?
            }
            _ => return Err(ADDRESS),
        };
        ServerName::try_from(host).map_err(|_| ADDRESS)?;
        Ok(Self {
            host: host.to_owned(),
            port,
            app: app.to_owned(),
            url: format!("rtmps://{authority}/{app}"),
        })
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn with_key(self, key: &str) -> Result<RemoteServer> {
        validate_key(key)?;
        Ok(RemoteServer {
            endpoint: self,
            key: key.to_owned(),
            audio_fallback: false,
            secondary: None,
        })
    }

    /// TLS handshake only, with no application bytes. Call on a worker thread.
    pub fn check(&self) -> Result<()> {
        let mut socket = self.connect(&Progress::default())?;
        socket.close();
        Ok(())
    }

    fn addresses(&self) -> Result<Vec<SocketAddr>> {
        if let Ok(ip) = self.host.parse::<IpAddr>() {
            return Ok(vec![SocketAddr::new(ip, self.port)]);
        }
        // The system resolver can outlive our deadline. Only one such job can
        // be outstanding. It has no socket, key or access to captured media.
        static RESOLVING: AtomicBool = AtomicBool::new(false);
        if RESOLVING.swap(true, Ordering::AcqRel) {
            return Err(LOOKUP);
        }
        let (tx, rx) = mpsc::sync_channel(1);
        let addr = (self.host.clone(), self.port);
        if thread::Builder::new()
            .name("Studio address".into())
            .spawn(move || {
                let result = addr.to_socket_addrs().map(|a| a.take(12).collect());
                RESOLVING.store(false, Ordering::Release);
                _ = tx.send(result);
            })
            .is_err()
        {
            RESOLVING.store(false, Ordering::Release);
            return Err(REACH);
        }
        rx.recv_timeout(TIMEOUT)
            .map_err(|_| REACH)?
            .map_err(|_| REACH)
    }

    pub(super) fn connect(&self, progress: &Progress) -> Result<Transport> {
        let deadline = Instant::now() + Duration::from_millis(2500);
        let mut roots = RootCertStore::empty();
        roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
        if roots.is_empty() {
            return Err(CERT);
        }
        // Select our compiled provider explicitly so a host embedding this
        // library need not install or change a process-wide provider.
        #[expect(
            deprecated,
            reason = "Ring supports our conventional TLS suite on all desktop targets"
        )]
        let provider = rustls::crypto::ring::default_provider();
        let config = ClientConfig::builder_with_provider(Arc::new(provider))
            .with_safe_default_protocol_versions()
            .map_err(|_| CERT)?
            .with_root_certificates(roots)
            .with_no_client_auth();
        let name = ServerName::try_from(self.host.clone()).map_err(|_| ADDRESS)?;
        let mut tls = ClientConnection::new(Arc::new(config), name).map_err(|_| CERT)?;
        tls.set_buffer_limit(Some(65536));
        let mut stream = None;
        for addr in self.addresses()? {
            progress.check()?;
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            if let Ok(s) =
                TcpStream::connect_timeout(&addr, remaining.min(Duration::from_millis(1000)))
            {
                stream = Some(s);
                break;
            }
        }
        let mut socket = Transport::plain(stream.ok_or(REACH)?)?;
        socket.tls = Some(Box::new(tls));
        while socket
            .tls
            .as_ref()
            .is_some_and(|t| t.is_handshaking() || t.wants_write())
        {
            progress.check()?;
            if Instant::now() >= deadline {
                return Err(REACH);
            }
            // A network drop during TLS setup is retryable. A failed
            // verification must end even an already authorised reconnect.
            socket.service()?;
            thread::sleep(Duration::from_millis(2));
        }
        Ok(socket)
    }
}

pub(super) struct Transport {
    socket: TcpStream,
    tls: Option<Box<ClientConnection>>,
}

impl Transport {
    pub(super) fn plain(socket: TcpStream) -> Result<Self> {
        socket.set_nonblocking(true).map_err(|_| CONNECTION)?;
        socket.set_nodelay(true).map_err(|_| CONNECTION)?;
        // Expose congestion to the encoder before seconds of video build up.
        socket2::SockRef::from(&socket)
            .set_send_buffer_size(96 * 1024)
            .map_err(|_| CONNECTION)?;
        Ok(Self { socket, tls: None })
    }

    // One non-blocking step. The caller owns deadlines and cancellation.
    pub(super) fn service(&mut self) -> Result<()> {
        let Some(tls) = &mut self.tls else {
            return Ok(());
        };
        if tls.wants_write() {
            match tls.write_tls(&mut self.socket) {
                Ok(0) => return Err(CONNECTION),
                Ok(_) => (),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => (),
                Err(_) => return Err(CONNECTION),
            }
        }
        if tls.wants_read() {
            match tls.read_tls(&mut self.socket) {
                Ok(0) => return Err(CONNECTION),
                Ok(_) => {
                    let handshaking = tls.is_handshaking();
                    tls.process_new_packets()
                        .map_err(|_| if handshaking { CERT } else { CONNECTION })?;
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => (),
                Err(_) => return Err(CONNECTION),
            }
        }
        Ok(())
    }

    pub(super) fn flushed(&self) -> bool {
        self.tls.as_ref().is_none_or(|t| !t.wants_write())
    }
    pub(super) fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        match &mut self.tls {
            Some(t) => t.reader().read(b),
            None => self.socket.read(b),
        }
    }
    pub(super) fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        match &mut self.tls {
            Some(t) if t.wants_write() => Err(io::ErrorKind::WouldBlock.into()),
            Some(t) => t.writer().write(b),
            None => self.socket.write(b),
        }
    }
    pub(super) fn close(&mut self) {
        if let Some(t) = &mut self.tls {
            t.send_close_notify();
            _ = t.write_tls(&mut self.socket);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn restricted_server_field_and_separate_key() {
        for url in [
            "rtmp://example.invalid/live",
            "https://example.invalid/live",
            "rtmps://bad@example.invalid/live",
            "rtmps://example.invalid:0/app",
            "rtmps://example.invalid:65536/live",
            "rtmps://example.invalid:/live",
            "rtmps://example.invalid/live/key",
            "rtmps://example.invalid/live?key",
            "rtmps://example.invalid/.",
            "rtmps://example.invalid/..",
            "rtmps://example.invalid/live//",
            "rtmps://example.invalid/live#hide",
            "rtmps://example.invalid\\host/live",
            "rtmps://example.invalid/live\n",
            "rtmps://example.invalid/%2f",
            "rtmps://[::1]foo/app",
            "rtmps://127.1/app",
            "rtmps://host/",
            "rtmps://bad host/live",
        ] {
            assert!(Endpoint::parse(url).is_err(), "{url}");
        }
        let ep = Endpoint::parse("rtmps://example.invalid/live/").unwrap();
        assert_eq!(ep.port, 443);
        assert_eq!(ep.url, "rtmps://example.invalid/live");
        assert!(ep.clone().with_key("show?user=player&pass=fixture").is_ok());
        assert!(ep.with_key("show/secret").is_err());
        let v6 = Endpoint::parse("rtmps://[::1]:8443/app-2").unwrap();
        assert_eq!(v6.port, 8443);
        assert_eq!(v6.host(), "::1");
        assert_eq!(v6.app, "app-2");
    }
}
