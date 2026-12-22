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
    pub video_codec: StreamCodec,
    pub audio_bitrate: AacBitrate,
    pub secondary: Option<crate::Secondary>,
}

impl RemoteServer {
    pub fn host(&self) -> &str {
        self.endpoint.host()
    }
}

fn crypto_provider() -> Arc<rustls::crypto::CryptoProvider> {
    // Select our compiled provider explicitly so a host embedding this
    // library need not install or change a process-wide provider.
    #[expect(
        deprecated,
        reason = "Ring supports our conventional TLS suite on all desktop targets"
    )]
    let provider = rustls::crypto::ring::default_provider();
    Arc::new(provider)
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
            video_codec: StreamCodec::H264,
            audio_bitrate: AacBitrate::Kbps320,
            secondary: None,
        })
    }

    /// TLS handshake only, with no application bytes. Call on a worker thread.
    pub fn check(&self) -> Result<()> {
        let mut socket = self.connect(&Progress::default(), None)?;
        socket.close();
        Ok(())
    }

    fn addresses(&self, deadline: Instant) -> Result<Vec<SocketAddr>> {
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
        rx.recv_timeout(TIMEOUT.min(deadline.saturating_duration_since(Instant::now())))
            .map_err(|_| REACH)?
            .map_err(|_| REACH)
    }

    pub(super) fn connect(
        &self,
        progress: &Progress,
        closing: Option<Instant>,
    ) -> Result<Transport> {
        let deadline = Instant::now() + Duration::from_millis(2500);
        let deadline = deadline.min(closing.unwrap_or(deadline));
        let mut roots = RootCertStore::empty();
        roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
        if roots.is_empty() {
            return Err(CERT);
        }
        let config = ClientConfig::builder_with_provider(crypto_provider())
            .with_safe_default_protocol_versions()
            .map_err(|_| CERT)?
            .with_root_certificates(roots)
            .with_no_client_auth();
        let name = ServerName::try_from(self.host.clone()).map_err(|_| ADDRESS)?;
        let mut tls = ClientConnection::new(Arc::new(config), name).map_err(|_| CERT)?;
        tls.set_buffer_limit(Some(65536));
        let mut stream = None;
        if Instant::now() >= deadline {
            return Err(REACH);
        }
        for addr in self.addresses(deadline)? {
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
        let mut socket = Transport::with_tls(stream.ok_or(REACH)?, tls)?;
        socket.handshake(deadline, progress)?;
        Ok(socket)
    }
}

enum ReadStep {
    Idle,
    More,
    Plaintext,
}

pub(super) struct Transport {
    socket: TcpStream,
    tls: Option<Box<ClientConnection>>,
    read_closed: bool,
    read_error: Option<io::ErrorKind>,
    write_failed: bool,
    app_buffered: bool,
    read_more: bool,
    pub(super) writes: u64,
    #[cfg(test)]
    pub(super) blocked_writes: u8,
    #[cfg(test)]
    pub(super) fail_seal: bool,
    #[cfg(test)]
    pub(super) block_seal: bool,
}

impl Transport {
    pub(super) fn plain(socket: TcpStream) -> Result<Self> {
        socket.set_nonblocking(true).map_err(|_| CONNECTION)?;
        socket.set_nodelay(true).map_err(|_| CONNECTION)?;
        // Expose congestion to the encoder before seconds of video build up.
        socket2::SockRef::from(&socket)
            .set_send_buffer_size(96 * 1024)
            .map_err(|_| CONNECTION)?;
        Ok(Self {
            socket,
            tls: None,
            read_closed: false,
            read_error: None,
            write_failed: false,
            app_buffered: false,
            read_more: false,
            writes: 0,
            #[cfg(test)]
            blocked_writes: 0,
            #[cfg(test)]
            fail_seal: false,
            #[cfg(test)]
            block_seal: false,
        })
    }

    pub(super) fn with_tls(socket: TcpStream, tls: ClientConnection) -> Result<Self> {
        let mut transport = Self::plain(socket)?;
        transport.tls = Some(Box::new(tls));
        Ok(transport)
    }

    pub(super) fn handshake(&mut self, deadline: Instant, progress: &Progress) -> Result<()> {
        while self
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
            self.service_step(true)?;
            if self.write_failed
                || (self.read_closed && self.tls.as_ref().is_some_and(|t| t.is_handshaking()))
            {
                return Err(CONNECTION);
            }
            thread::sleep(Duration::from_millis(2));
        }
        Ok(())
    }

    pub(super) fn audio_buffer(&self) -> Result<()> {
        socket2::SockRef::from(&self.socket)
            .set_send_buffer_size(24 * 1024)
            .map_err(|_| CONNECTION)
    }

    fn service_read(&mut self) -> Result<ReadStep> {
        let Some(tls) = &mut self.tls else {
            return Ok(ReadStep::Idle);
        };
        for _ in 0..32 {
            let handshaking = tls.is_handshaking();
            let io = tls
                .process_new_packets()
                .map_err(|_| if handshaking { CERT } else { CONNECTION })?;
            if io.plaintext_bytes_to_read() > 0 {
                return Ok(ReadStep::Plaintext);
            }
            if self.read_closed || !tls.wants_read() {
                return Ok(ReadStep::Idle);
            }
            match tls.read_tls(&mut self.socket) {
                Ok(0) => {
                    self.read_closed = true;
                    return Ok(ReadStep::Idle);
                }
                Ok(_) => (),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) =>
                {
                    return Ok(ReadStep::Idle);
                }
                Err(error) => {
                    // Preserve a reset through the last plaintext read.
                    // A broken connection is not an orderly release.
                    self.read_error = Some(error.kind());
                    self.read_closed = true;
                    return Ok(ReadStep::Idle);
                }
            }
        }
        let handshaking = tls.is_handshaking();
        let io = tls
            .process_new_packets()
            .map_err(|_| if handshaking { CERT } else { CONNECTION })?;
        Ok(if io.plaintext_bytes_to_read() > 0 {
            ReadStep::Plaintext
        } else {
            ReadStep::More
        })
    }

    pub(super) fn receive_only(&mut self) -> Result<()> {
        self.read_more = matches!(self.service_read()?, ReadStep::More);
        Ok(())
    }

    fn service_step(&mut self, write_with_plaintext: bool) -> Result<()> {
        if self.tls.is_none() {
            return Ok(());
        }
        let mut step = self.service_read()?;
        if (write_with_plaintext || matches!(step, ReadStep::Idle))
            && !self.write_failed
            && self.tls.as_ref().is_some_and(|t| t.wants_write())
        {
            #[cfg(test)]
            if self.blocked_writes > 0 {
                self.blocked_writes -= 1;
                return Ok(());
            }
            let tls = self.tls.as_mut().expect("checked above");
            match tls.write_tls(&mut self.socket) {
                Ok(0) => self.write_failed = true,
                Ok(_) => {
                    if self.app_buffered {
                        self.writes = self.writes.wrapping_add(1);
                    }
                    if !tls.wants_write() {
                        self.app_buffered = false;
                    }
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                Err(_) => self.write_failed = true,
            }
            if self.write_failed && matches!(step, ReadStep::Idle) {
                step = self.service_read()?;
            }
        }
        self.read_more = matches!(step, ReadStep::More);
        let handshaking = self.tls.as_ref().is_some_and(|t| t.is_handshaking());
        if handshaking && (self.read_closed || self.write_failed) {
            return Err(CONNECTION);
        }
        if matches!(step, ReadStep::Idle) && self.write_failed {
            return Err(CONNECTION);
        }
        Ok(())
    }

    // One non-blocking step. The caller owns deadlines and cancellation.
    pub(super) fn service(&mut self) -> Result<()> {
        // Deliver the queued peer records only after the final
        // application write has entered TLS, not in an earlier pump.
        #[cfg(test)]
        if self.fail_seal || self.block_seal {
            return Ok(());
        }
        self.service_step(false)
    }

    // While sealing the final application write, leave any terminal
    // plaintext in rustls for the receipt reader. It must not prevent
    // the remaining TLS records from reaching the socket.
    pub(super) fn service_close(&mut self) -> Result<()> {
        #[cfg(test)]
        if std::mem::take(&mut self.fail_seal) {
            assert!(self.app_buffered);
            self.socket.shutdown(std::net::Shutdown::Write).unwrap();
        }
        #[cfg(test)]
        if std::mem::take(&mut self.block_seal) {
            assert!(self.app_buffered);
            self.blocked_writes = u8::MAX;
        }
        self.service_step(true)?;
        if self.write_failed {
            Err(CONNECTION)
        } else {
            Ok(())
        }
    }

    pub(super) fn read_pending(&self) -> bool {
        self.read_more
    }

    pub(super) fn failed_write(&self) -> bool {
        self.write_failed
    }

    pub(super) fn flushed(&self) -> bool {
        self.tls
            .as_ref()
            .is_none_or(|t| !self.write_failed && !t.wants_write())
    }
    pub(super) fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        match &mut self.tls {
            Some(t) => match t.reader().read(b) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock && self.read_closed => {
                    self.read_error.map_or(Ok(0), |kind| Err(kind.into()))
                }
                other => other,
            },
            None => self.socket.read(b),
        }
    }
    pub(super) fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        match &mut self.tls {
            Some(t) if self.write_failed || t.wants_write() => {
                Err(io::ErrorKind::WouldBlock.into())
            }
            Some(t) => {
                let n = t.writer().write(b)?;
                if n > 0 {
                    self.app_buffered = true;
                }
                Ok(n)
            }
            None => {
                let n = self.socket.write(b)?;
                if n > 0 {
                    self.writes = self.writes.wrapping_add(1);
                }
                Ok(n)
            }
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
pub(super) mod test_tls {
    use super::*;
    use rustls::{
        DigitallySignedStruct, ServerConfig, ServerConnection, SignatureAlgorithm, SignatureScheme,
        client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
        pki_types::{CertificateDer, UnixTime},
        server::{ClientHello, ResolvesServerCert},
        sign::{CertifiedKey, Signer, SigningKey},
    };
    use std::net::TcpListener;

    // The peer finishing write_tls does not imply that the receiving
    // socket has any bytes yet. Wait for wire data without consuming a
    // receipt or exercising the service method under test.
    pub(crate) fn wait_readable(transport: &Transport) {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            match transport.socket.peek(&mut [0]) {
                Ok(1) => return,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "no shutdown record arrived");
                    thread::sleep(Duration::from_millis(1));
                }
                other => panic!("expected pending TLS data: {other:?}"),
            }
        }
    }

    pub(crate) fn fail_writes(transport: &mut Transport) {
        // Let an actual write fail with controls buffered. The ordinary
        // media pump must recognise this even before TLS runs out of
        // readable records. No payload can reach the peer.
        transport
            .socket
            .shutdown(std::net::Shutdown::Write)
            .unwrap();
        assert_eq!(transport.write(&[0]).unwrap(), 1);
        transport.service_step(true).unwrap();
        assert!(transport.failed_write());
    }

    #[derive(Debug)]
    struct TestSigner;
    impl Signer for TestSigner {
        fn sign(&self, _: &[u8]) -> std::result::Result<Vec<u8>, rustls::Error> {
            Ok(vec![0; 64])
        }
        fn scheme(&self) -> SignatureScheme {
            SignatureScheme::ED25519
        }
    }

    #[derive(Debug)]
    struct TestKey;
    impl SigningKey for TestKey {
        fn choose_scheme(&self, offered: &[SignatureScheme]) -> Option<Box<dyn Signer>> {
            offered
                .contains(&SignatureScheme::ED25519)
                .then(|| Box::new(TestSigner) as Box<dyn Signer>)
        }
        fn algorithm(&self) -> SignatureAlgorithm {
            SignatureAlgorithm::ED25519
        }
    }

    #[derive(Debug)]
    struct TestResolver(Arc<CertifiedKey>);
    impl ResolvesServerCert for TestResolver {
        fn resolve(&self, _: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
            Some(self.0.clone())
        }
    }

    #[derive(Debug)]
    struct TestVerifier(bool);
    impl ServerCertVerifier for TestVerifier {
        fn verify_server_cert(
            &self,
            _: &CertificateDer<'_>,
            _: &[CertificateDer<'_>],
            _: &ServerName<'_>,
            _: &[u8],
            _: UnixTime,
        ) -> std::result::Result<ServerCertVerified, rustls::Error> {
            if self.0 {
                Ok(ServerCertVerified::assertion())
            } else {
                Err(rustls::Error::General("rejected".into()))
            }
        }
        fn verify_tls12_signature(
            &self,
            _: &[u8],
            _: &CertificateDer<'_>,
            _: &DigitallySignedStruct,
        ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
            Ok(HandshakeSignatureValid::assertion())
        }
        fn verify_tls13_signature(
            &self,
            _: &[u8],
            _: &CertificateDer<'_>,
            _: &DigitallySignedStruct,
        ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
            Ok(HandshakeSignatureValid::assertion())
        }
        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            vec![SignatureScheme::ED25519]
        }
    }

    pub(crate) fn server_config() -> Arc<ServerConfig> {
        let key = Arc::new(CertifiedKey::new(
            vec![CertificateDer::from(vec![0x30, 0x00])],
            Arc::new(TestKey),
        ));
        let mut config = ServerConfig::builder_with_provider(crypto_provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(TestResolver(key)));
        // Readability in this fixture must mean the scripted application
        // data is present, not just a post-handshake session ticket.
        config.send_tls13_tickets = 0;
        Arc::new(config)
    }

    pub(crate) fn connect(
        addr: SocketAddr,
        accept_cert: bool,
        progress: &Progress,
    ) -> Result<Transport> {
        let deadline = Instant::now() + Duration::from_millis(2500);
        let config = ClientConfig::builder_with_provider(crypto_provider())
            .with_safe_default_protocol_versions()
            .map_err(|_| CERT)?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(TestVerifier(accept_cert)))
            .with_no_client_auth();
        let name = ServerName::try_from("localhost").map_err(|_| ADDRESS)?;
        let mut tls = ClientConnection::new(Arc::new(config), name).map_err(|_| CERT)?;
        tls.set_buffer_limit(Some(65536));
        let stream =
            TcpStream::connect_timeout(&addr, Duration::from_millis(1000)).map_err(|_| REACH)?;
        let mut socket = Transport::with_tls(stream, tls)?;
        socket.handshake(deadline, progress)?;
        Ok(socket)
    }

    pub(crate) fn accept(listener: &TcpListener) -> (ServerConnection, TcpStream) {
        let (mut tcp, _) = listener.accept().unwrap();
        tcp.set_read_timeout(Some(TIMEOUT)).unwrap();
        tcp.set_write_timeout(Some(TIMEOUT)).unwrap();
        let mut server = ServerConnection::new(server_config()).unwrap();
        while server.is_handshaking() {
            while server.wants_write() {
                server.write_tls(&mut tcp).unwrap();
            }
            if server.wants_read() {
                assert!(server.read_tls(&mut tcp).unwrap() > 0);
                server.process_new_packets().unwrap();
            }
        }
        while server.wants_write() {
            server.write_tls(&mut tcp).unwrap();
        }
        (server, tcp)
    }

    pub(crate) fn write_all(server: &mut ServerConnection, tcp: &mut TcpStream, data: &[u8]) {
        server.writer().write_all(data).unwrap();
        while server.wants_write() {
            server.write_tls(tcp).unwrap();
        }
    }

    pub(crate) fn read(
        server: &mut ServerConnection,
        tcp: &mut TcpStream,
        buf: &mut [u8],
    ) -> usize {
        loop {
            match server.reader().read(buf) {
                Ok(n) => return n,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    assert!(server.read_tls(tcp).unwrap() > 0);
                    server.process_new_packets().unwrap();
                }
                Err(e) => panic!("unexpected tls read error: {e}"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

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

    #[test]
    fn certificate_rejection_during_handshake_is_not_retryable() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut tcp, _) = listener.accept().unwrap();
            tcp.set_read_timeout(Some(TIMEOUT)).unwrap();
            let mut conn = rustls::ServerConnection::new(test_tls::server_config()).unwrap();
            while conn.is_handshaking() {
                while conn.wants_write() {
                    if conn.write_tls(&mut tcp).is_err() {
                        return;
                    }
                }
                if conn.wants_read() {
                    match conn.read_tls(&mut tcp) {
                        Ok(0) | Err(_) => return,
                        Ok(_) => {
                            if conn.process_new_packets().is_err() {
                                return;
                            }
                        }
                    }
                }
            }
        });
        let err = test_tls::connect(addr, false, &Progress::default())
            .err()
            .unwrap();
        assert_eq!(err, CERT);
        assert!(!retryable(err));
        server.join().unwrap();
    }

    #[test]
    fn reset_after_tls_plaintext_does_not_count_as_orderly_eof() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let (done_tx, done_rx) = mpsc::sync_channel(1);
        let peer = thread::spawn(move || {
            let (mut conn, mut tcp) = test_tls::accept(&listener);
            test_tls::write_all(&mut conn, &mut tcp, b"control");
            let _ = done_rx.recv_timeout(TIMEOUT);
        });
        let mut socket = test_tls::connect(addr, true, &Progress::default()).unwrap();
        test_tls::wait_readable(&socket);
        let mut b = [0; 32];
        let until = Instant::now() + TIMEOUT;
        // Account for TLS tickets preceding the application record.
        while !matches!(socket.service_read().unwrap(), ReadStep::Plaintext) {
            assert!(Instant::now() < until);
            thread::sleep(Duration::from_millis(1));
        }
        socket.read_error = Some(io::ErrorKind::ConnectionReset);
        socket.read_closed = true;
        assert_eq!(socket.read(&mut b).unwrap(), 7);
        assert_eq!(&b[..7], b"control");
        assert_eq!(
            socket.read(&mut b).unwrap_err().kind(),
            io::ErrorKind::ConnectionReset
        );
        done_tx.send(()).unwrap();
        peer.join().unwrap();
    }

    #[test]
    fn service_reads_before_writing_and_drains_unread_plaintext_on_eof() {
        // Case 1: pending outbound TLS write does not run before reading peer shutdown data.
        {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let addr = listener.local_addr().unwrap();
            let (done_tx, done_rx) = mpsc::sync_channel(1);
            let server = thread::spawn(move || {
                let (mut conn, mut tcp) = test_tls::accept(&listener);
                conn.writer().write_all(b"final-receipt").unwrap();
                conn.send_close_notify();
                while conn.wants_write() {
                    conn.write_tls(&mut tcp).unwrap();
                }
                drop(tcp);
                done_tx.send(()).unwrap();
            });
            let mut transport = test_tls::connect(addr, true, &Progress::default()).unwrap();
            done_rx.recv_timeout(TIMEOUT).unwrap();
            test_tls::wait_readable(&transport);
            assert_eq!(transport.write(b"pending").unwrap(), 7);
            assert_eq!(transport.writes, 0);
            transport.service().unwrap();
            assert_eq!(transport.writes, 0);
            let mut buf = [0; 64];
            let n = transport.read(&mut buf).unwrap();
            assert_eq!(&buf[..n], b"final-receipt");
            match transport.read(&mut buf) {
                Ok(0) => (),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    let _ = transport.service();
                    assert!(matches!(transport.read(&mut buf), Ok(0)));
                }
                other => panic!("expected EOF after receipt, got {other:?}"),
            }
            server.join().unwrap();
        }
        // Case 2: raw TCP EOF without close_notify must not drop unread buffered plaintext.
        {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let addr = listener.local_addr().unwrap();
            let expected: Vec<u8> = (0..20_000usize).map(|i| (i % 251) as u8).collect();
            let send = expected.clone();
            let (done_tx, done_rx) = mpsc::sync_channel(1);
            let server = thread::spawn(move || {
                let (mut conn, mut tcp) = test_tls::accept(&listener);
                test_tls::write_all(&mut conn, &mut tcp, &send);
                drop(tcp);
                done_tx.send(()).unwrap();
            });
            let mut transport = test_tls::connect(addr, true, &Progress::default()).unwrap();
            done_rx.recv_timeout(TIMEOUT).unwrap();
            test_tls::wait_readable(&transport);
            let mut got = Vec::with_capacity(expected.len());
            let mut chunk = [0; 1024];
            while got.len() < expected.len() {
                transport.service().unwrap();
                match transport.read(&mut chunk) {
                    Ok(n) if n > 0 => got.extend_from_slice(&chunk[..n]),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2));
                    }
                    other => panic!("unexpected read before draining plaintext: {other:?}"),
                }
            }
            assert_eq!(got, expected);
            transport.service().unwrap();
            let eof = transport.read(&mut chunk);
            assert!(match eof {
                Ok(0) => true,
                Err(e) => e.kind() == io::ErrorKind::UnexpectedEof,
                _ => false,
            });
            server.join().unwrap();
        }
    }
}
