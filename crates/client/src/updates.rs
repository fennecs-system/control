//! Cancellable, coalesced live-update hints over loopback TCP, private LAN TCP,
//! or verified TLS (`rustls` + `webpki-roots`), independent of terminal code.
use super::{Hive, ServerAddress};
use control_effect::{
    spawn::{Kind, Spawner, Task},
    sync::{CancelToken, Changes, Newer},
};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{Shutdown, SocketAddr, TcpStream, ToSocketAddrs},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

pub struct Updates {
    changed: Arc<Changes>,
    connected: Arc<AtomicBool>,
    cancel: CancelToken,
    socket: Arc<Mutex<Option<TcpStream>>>,
    thread: Option<Task<()>>,
    seen: u64,
}
impl Hive {
    /// `spawner` starts the stream's reader, a service until the updates drop.
    /// Works identically over loopback, private LAN HTTP, and verified HTTPS.
    pub fn updates(&self, spawner: &Spawner) -> io::Result<Updates> {
        let host_header = self.address.host_header();
        let request = format!(
            "GET /events HTTP/1.1\r\nHost: {host_header}\r\nCookie: {}\r\nAccept: text/event-stream\r\nConnection: close\r\n\r\n",
            self.operator_cookie.to_str().map_err(io::Error::other)?
        );
        let address = self.address.clone();
        let changed = Changes::new();
        let connected = Arc::new(AtomicBool::new(false));
        let cancel = CancelToken::new();
        let socket = Arc::new(Mutex::new(None));
        let (signal, online, stop, connection) = (changed.clone(), connected.clone(), cancel.clone(), socket.clone());
        let thread = spawner.spawn(Kind::Service, Some("control-updates".into()), move || {
            while !stop.is_cancelled() {
                let _ = receive_address(&address, &request, &connection, &stop, &online, &signal);
                online.store(false, Ordering::Release);
                connection.lock().unwrap_or_else(|e| e.into_inner()).take();
                stop.wait(Some(Instant::now() + Duration::from_secs(1)));
            }
        })?;
        Ok(Updates {
            changed,
            connected,
            cancel,
            socket,
            thread: Some(thread),
            seen: 0,
        })
    }
}
impl Updates {
    /// A single hint covers every update since the previous read.
    pub fn changed(&mut self) -> bool {
        let generation = self.changed.generation();
        let changed = generation != self.seen;
        self.seen = generation;
        changed
    }
    pub fn connected(&self) -> bool {
        self.connected.load(Ordering::Acquire)
    }
    pub fn wait(&mut self, maximum: Duration) -> bool {
        match self
            .changed
            .wait_newer(self.seen, Some(Instant::now() + maximum), &self.cancel)
        {
            Newer::Changed(generation) => {
                self.seen = generation;
                true
            }
            _ => false,
        }
    }
}
impl Drop for Updates {
    fn drop(&mut self) {
        self.cancel.cancel();
        if let Some(socket) = self.socket.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            let _ = socket.shutdown(Shutdown::Both);
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn tls_config() -> Arc<rustls::ClientConfig> {
    static CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let roots = rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            let config =
                rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                    .with_safe_default_protocol_versions()
                    .expect("safe TLS versions")
                    .with_root_certificates(roots)
                    .with_no_client_auth();
            Arc::new(config)
        })
        .clone()
}

fn dial(host: &str, port: u16, timeout: Duration) -> io::Result<TcpStream> {
    let mut last_error = None;
    for addr in (host, port).to_socket_addrs()? {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(stream) => return Ok(stream),
            Err(err) => last_error = Some(err),
        }
    }
    Err(last_error.unwrap_or_else(|| io::Error::new(io::ErrorKind::AddrNotAvailable, "No address resolved")))
}

fn connect_tcp(address: &ServerAddress) -> io::Result<TcpStream> {
    match address {
        ServerAddress::Loopback(socket) => TcpStream::connect_timeout(socket, Duration::from_secs(1)),
        ServerAddress::Lan { host, port } | ServerAddress::Tls { host, port } => match host {
            super::address::Host::Ip(ip) => {
                TcpStream::connect_timeout(&SocketAddr::new(*ip, *port), Duration::from_secs(3))
            }
            super::address::Host::Name(name) => dial(name, *port, Duration::from_secs(3)),
        },
    }
}

fn receive_address(
    address: &ServerAddress,
    request: &str,
    connection: &Mutex<Option<TcpStream>>,
    stop: &CancelToken,
    online: &AtomicBool,
    changed: &Changes,
) -> io::Result<()> {
    let stream = connect_tcp(address)?;
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    stream.set_write_timeout(Some(Duration::from_secs(3)))?;
    // Install under the same lock Drop uses, then recheck cancellation: Drop
    // cannot miss a newly opened socket and leave the reader blocked.
    *connection.lock().unwrap_or_else(|e| e.into_inner()) = Some(stream.try_clone()?);
    if stop.is_cancelled() {
        return Ok(());
    }
    match address {
        ServerAddress::Loopback(_) | ServerAddress::Lan { .. } => {
            read_sse(stream, request, stop, online, changed, |s, timeout| {
                s.set_read_timeout(Some(timeout))
            })
        }
        ServerAddress::Tls { host, .. } => {
            let server_name = rustls::pki_types::ServerName::try_from(host.server_name())
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "Invalid TLS server name"))?;
            let tls = rustls::ClientConnection::new(tls_config(), server_name)
                .map_err(|e| io::Error::other(e.to_string()))?;
            let tls_stream = rustls::StreamOwned::new(tls, stream);
            read_sse(tls_stream, request, stop, online, changed, |s, timeout| {
                s.get_ref().set_read_timeout(Some(timeout))
            })
        }
    }
}

fn read_sse<S: Read + Write>(
    mut stream: S,
    request: &str,
    stop: &CancelToken,
    online: &AtomicBool,
    changed: &Changes,
    set_timeout: impl Fn(&S, Duration) -> io::Result<()>,
) -> io::Result<()> {
    stream.write_all(request.as_bytes())?;
    stream.flush()?;
    let mut reader = BufReader::new(stream);
    let mut header = String::new();
    loop {
        let mut line = String::new();
        if reader.by_ref().take(8193 - header.len() as u64).read_line(&mut line)? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        header.push_str(&line);
        if header.len() > 8192 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        if line == "\r\n" {
            break;
        }
    }
    if !header.starts_with("HTTP/1.1 200 ")
        || !header
            .lines()
            .any(|line| line.eq_ignore_ascii_case("Content-Type: text/event-stream"))
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    set_timeout(reader.get_ref(), Duration::from_secs(20))?;
    online.store(true, Ordering::Release);
    while !stop.is_cancelled() {
        let mut line = String::new();
        if reader.by_ref().take(1025).read_line(&mut line)? == 0 {
            break;
        }
        if line.len() > 1024 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        if line == "data: changed\n" {
            changed.bump();
        }
    }
    Ok(())
}

#[cfg(test)]
fn receive(
    address: SocketAddr,
    request: &str,
    connection: &Mutex<Option<TcpStream>>,
    stop: &CancelToken,
    online: &AtomicBool,
    changed: &Changes,
) -> io::Result<()> {
    receive_address(
        &ServerAddress::Loopback(address),
        request,
        connection,
        stop,
        online,
        changed,
    )
}

#[cfg(test)]
mod tests;
