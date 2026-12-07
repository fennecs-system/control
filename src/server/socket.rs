//! Bounded blocking HTTP transport: the only module that reads or writes the
//! server's sockets or starts their handlers. It decides nothing about a request;
//! `routes` does, from the bytes read here.
use super::routes::{self, Admission, Policy, Request, Response};
use crate::{access::Access, live_updates, shutdown, store::Store};
use control_effect::spawn::{Kind, Spawner, Task};
use std::{
    io::{self, Read as _, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream},
    sync::{Arc, Mutex},
};

/// Bounded short-lived HTTP request handlers; long-lived SSE `/events` streams
/// are tracked separately under `live_updates`'s own cap so open tabs / TUIs
/// never starve MCP or HTTP requests.
pub(crate) const MAX_HANDLERS: usize = 32;

pub(crate) struct Requests {
    spawner: Spawner,
    tasks: Vec<Task<()>>,
    events: Arc<Mutex<Vec<Task<()>>>>,
    failed: bool,
    overload: Vec<u8>,
}
impl Requests {
    pub fn new(spawner: Spawner) -> Self {
        let mut overload = Vec::new();
        control_http::respond(
            &mut overload,
            "503 Service Unavailable",
            "text/plain",
            b"Control HTTP capacity reached. Retry shortly.\n",
            "Retry-After: 1\r\n",
            control_http::Policy::Page,
        )
        .expect("static overload response");
        Self {
            spawner,
            tasks: Vec::with_capacity(MAX_HANDLERS),
            events: Arc::new(Mutex::new(Vec::new())),
            failed: false,
            overload,
        }
    }

    fn event_tasks(&self) -> Arc<Mutex<Vec<Task<()>>>> {
        self.events.clone()
    }

    /// True means admitted. Rejection never reads, waits or creates a thread.
    pub fn dispatch(
        &mut self,
        mut stream: TcpStream,
        handle: impl FnOnce(TcpStream) + Send + 'static,
    ) -> io::Result<bool> {
        let mut index = 0;
        while index < self.tasks.len() {
            if self.tasks[index].is_finished() {
                self.failed |= self.tasks.swap_remove(index).join().is_err();
            } else {
                index += 1;
            }
        }
        if let Ok(mut events) = self.events.try_lock() {
            let mut i = 0;
            while i < events.len() {
                if events[i].is_finished() {
                    let _ = events.swap_remove(i).join();
                } else {
                    i += 1;
                }
            }
        }
        if self.tasks.len() == MAX_HANDLERS {
            if stream.set_nonblocking(true).is_ok() {
                // One best-effort write, even if the peer is not reading. A
                // partial write or unavailable send buffer closes the socket.
                let _ = stream.write(&self.overload);
            }
            return Ok(false);
        }
        // Accepted sockets can inherit nonblocking mode on BSD hosts.
        stream.set_nonblocking(false)?;
        let _ = stream.set_nodelay(true);
        self.tasks.push(
            self.spawner
                .spawn(Kind::Job, Some("control-http".into()), move || handle(stream))?,
        );
        Ok(true)
    }

    pub fn join(mut self) -> io::Result<()> {
        for task in self.tasks {
            self.failed |= task.join().is_err();
        }
        let events = std::mem::take(&mut *self.events.lock().unwrap_or_else(|e| e.into_inner()));
        for task in events {
            let _ = task.join();
        }
        if self.failed {
            Err(io::Error::other(
                "An HTTP handler stopped unexpectedly; inspect node state before restarting.",
            ))
        } else {
            Ok(())
        }
    }
}

pub(crate) fn bind(addr: &str) -> io::Result<TcpListener> {
    TcpListener::bind(addr).map_err(|error| {
        if error.kind() == io::ErrorKind::AddrInUse {
            io::Error::other(format!(
                "{addr} is already in use. Stop the other server or set CONTROL_ADDR, e.g. CONTROL_ADDR=127.0.0.1:8081."
            ))
        } else {
            error
        }
    })
}

/// Blocking accept removes the 50 ms admission poll. Cancellation wakes it
/// through the listener (mapping `0.0.0.0` / `::` to loopback), without doing
/// socket I/O in a signal handler.
pub(crate) fn wake_on_shutdown(spawner: &Spawner, listener: &TcpListener) -> io::Result<Task<()>> {
    let local = listener.local_addr()?;
    let wake_address = match local.ip() {
        IpAddr::V4(v4) if v4.is_unspecified() => SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), local.port()),
        IpAddr::V6(v6) if v6.is_unspecified() => SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), local.port()),
        _ => local,
    };
    let accept_cancel = shutdown::token();
    Ok(spawner
        .spawn(Kind::Service, None, move || {
            accept_cancel.wait(None);
            let _ = TcpStream::connect_timeout(&wake_address, std::time::Duration::from_secs(1));
        })
        .expect("failed to spawn thread"))
}

/// Accepts connections until shutdown is requested, each handled on a thread
/// `requests` admits, under an explicit network/surface [`Policy`].
pub(crate) fn accept_with(
    listener: TcpListener,
    state: &Store,
    access: &Arc<Access>,
    policy: &Arc<Policy>,
    requests: &mut Requests,
) -> Option<io::Error> {
    let mut listener_error = None;
    while !shutdown::requested() {
        match listener.accept() {
            Ok((stream, _)) => {
                if shutdown::requested() {
                    break;
                }
                let state = state.clone();
                let access = access.clone();
                let policy = policy.clone();
                let spawner = requests.spawner.clone();
                let events = requests.event_tasks();
                if let Err(error) = requests.dispatch(stream, move |stream| {
                    handle_with(stream, state, access, &policy, &spawner, Some(&events))
                }) {
                    listener_error = Some(error);
                    shutdown::request();
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => {
                listener_error = Some(error);
                shutdown::request();
            }
        }
    }
    listener_error
}

const MAX_HEADER: usize = 65536;

/// Read header bytes up to `\r\n\r\n` in linear time (scanning only newly
/// arrived bytes plus 3 overlap bytes), bounded by `MAX_HEADER` and `deadline`.
fn read_head(stream: &mut TcpStream, data: &mut Vec<u8>, deadline: std::time::Instant) -> Option<usize> {
    let mut buf = [0; 4096];
    let mut scanned = 0usize;
    loop {
        let start = scanned.saturating_sub(3);
        if let Some(pos) = data[start..].windows(4).position(|w| w == b"\r\n\r\n") {
            return Some(start + pos + 4);
        }
        scanned = data.len();
        if shutdown::requested() {
            return None;
        }
        let left = deadline
            .checked_duration_since(std::time::Instant::now())
            .filter(|d| !d.is_zero())?;
        let _ = stream.set_read_timeout(Some(left.min(std::time::Duration::from_secs(3))));
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => return None,
            Ok(n) => data.extend_from_slice(&buf[..n]),
        }
        if data.len() > MAX_HEADER {
            return None;
        }
    }
}

/// Read until `done` or the overall request deadline; per-read timeouts alone allow trickled bytes.
fn read_until(
    stream: &mut TcpStream,
    data: &mut Vec<u8>,
    deadline: std::time::Instant,
    limit: usize,
    done: impl Fn(&[u8]) -> bool,
) -> bool {
    let mut buf = [0; 4096];
    while !done(data) {
        if shutdown::requested() {
            return false;
        }
        let Some(left) = deadline
            .checked_duration_since(std::time::Instant::now())
            .filter(|d| !d.is_zero())
        else {
            return false;
        };
        let _ = stream.set_read_timeout(Some(left.min(std::time::Duration::from_secs(3))));
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => return false,
            Ok(n) => data.extend_from_slice(&buf[..n]),
        }
        if data.len() > limit {
            return false;
        }
    }
    true
}

/// One connection under the default loopback policy (for tests and local callers).
#[cfg(test)]
pub(crate) fn handle(stream: TcpStream, state: Store, access: Arc<Access>, spawner: &Spawner) {
    handle_with(stream, state, access, &Policy::loopback(), spawner, None)
}

/// One connection: read the head, let `routes` admit it, read the body and
/// write the response `routes` builds, then start the work it asked for.
/// Long-lived SSE `/events` streams are handed off to `event_tasks` so they
/// release their `MAX_HANDLERS` slot immediately.
pub(crate) fn handle_with(
    mut stream: TcpStream,
    state: Store,
    access: Arc<Access>,
    policy: &Policy,
    spawner: &Spawner,
    event_tasks: Option<&Arc<Mutex<Vec<Task<()>>>>>,
) {
    let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(3)));
    if shutdown::requested() {
        let _ = control_http::respond(
            &mut stream,
            "503 Service Unavailable",
            "text/plain",
            b"Control is stopping.",
            "",
            control_http::Policy::Page,
        );
        return;
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut data = zeroize::Zeroizing::new(Vec::new());
    let Some(header_end) = read_head(&mut stream, &mut data, deadline) else {
        return;
    };
    let header = String::from_utf8_lossy(&data[..header_end]).into_owned();
    let request = Request::parse(&header);
    let length = match routes::admit_with(&request, &access, policy) {
        Admission::Answer(answer) => {
            let _ = stream.write_all(&answer);
            return;
        }
        Admission::Events => {
            match live_updates::subscribe() {
                Ok((reader, feed)) => {
                    if let Some(pool) = event_tasks {
                        if let Ok(task) = spawner.spawn(Kind::Service, Some("control-sse".into()), move || {
                            let _reader = reader;
                            let _ = send(&mut stream, feed);
                        }) {
                            pool.lock().unwrap_or_else(|e| e.into_inner()).push(task);
                        }
                    } else {
                        let _reader = reader;
                        let _ = send(&mut stream, feed);
                    }
                }
                Err(refusal) => {
                    let _ = stream.write_all(&refusal);
                }
            }
            return;
        }
        Admission::Body(length) => length,
    };
    if !read_until(&mut stream, &mut data, deadline, usize::MAX, |d| {
        d.len() >= header_end + length
    }) {
        return;
    }
    let mut effects = Vec::new();
    let response = routes::respond(
        &request,
        &data[header_end..header_end + length],
        &state,
        &access,
        spawner,
        &mut effects,
    );
    let _ = write(&mut stream, &response);
    drop(stream);
    // A refused start runs its own compensation, which records why.
    spawner.run_all(effects);
}

pub(crate) fn write(output: &mut impl Write, response: &Response) -> io::Result<()> {
    match response {
        Response::Built(bytes) => output.write_all(bytes),
        Response::Static { head, body } => {
            output.write_all(head.as_bytes())?;
            output.write_all(body)
        }
    }
}

/// Writes a stream of chunks (`live_updates`) until it ends or a write fails.
pub(crate) fn send(output: &mut impl Write, mut feed: impl Iterator<Item = &'static [u8]>) -> io::Result<()> {
    feed.try_for_each(|chunk| output.write_all(chunk))
}

#[cfg(test)]
mod tests;
