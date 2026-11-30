//! Bounded blocking HTTP transport: the only module that reads or writes the
//! server's sockets or starts its threads. It decides nothing about a request;
//! `routes` does, from the bytes read here.
use super::routes::{self, Admission, Request, Response};
use crate::{access::Access, live_updates, shutdown, store::Store};
use std::{
    io::{self, Read as _, Write},
    net::{TcpListener, TcpStream},
    sync::Arc,
    thread::{Builder, JoinHandle},
};

/// Includes long-lived routes; live-update streams have their own limit of 16.
pub(crate) const MAX_HANDLERS: usize = 32;

pub(crate) struct Requests {
    tasks: Vec<JoinHandle<()>>,
    failed: bool,
    overload: Vec<u8>,
}
impl Requests {
    pub fn new() -> Self {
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
            tasks: Vec::with_capacity(MAX_HANDLERS),
            failed: false,
            overload,
        }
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
        self.tasks.push(spawn(Some("control-http"), move || handle(stream))?);
        Ok(true)
    }

    pub fn join(mut self) -> io::Result<()> {
        for task in self.tasks {
            self.failed |= task.join().is_err();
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

/// The server's one way to start a thread. Without a name it is
/// `std::thread::spawn`'s builder.
pub(crate) fn spawn<T: Send + 'static>(
    name: Option<&str>,
    task: impl FnOnce() -> T + Send + 'static,
) -> io::Result<JoinHandle<T>> {
    name.map_or_else(Builder::new, |name| Builder::new().name(name.to_owned()))
        .spawn(task)
}

/// Runs `beside` on a scoped thread while `here` runs on the caller, and
/// returns both results: two independent steps that may borrow the caller's
/// values. `None` when `beside`'s thread could not start or panicked; `here`
/// has run either way.
pub(crate) fn alongside<A: Send, B>(beside: impl FnOnce() -> A + Send, here: impl FnOnce() -> B) -> (Option<A>, B) {
    std::thread::scope(|scope| {
        let thread = Builder::new().spawn_scoped(scope, beside);
        let here = here();
        (thread.ok().and_then(|thread| thread.join().ok()), here)
    })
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
/// through the same loopback listener, without doing socket I/O in a signal handler.
pub(crate) fn wake_on_shutdown(listener: &TcpListener) -> io::Result<JoinHandle<()>> {
    let wake_address = listener.local_addr()?;
    let accept_cancel = shutdown::token();
    Ok(spawn(None, move || {
        accept_cancel.wait(None);
        let _ = TcpStream::connect_timeout(&wake_address, std::time::Duration::from_secs(1));
    })
    .expect("failed to spawn thread"))
}

/// Accepts connections until shutdown is requested, each handled on a thread
/// `requests` admits. Answers the error that stopped the listener, if any.
pub(crate) fn accept(
    listener: TcpListener,
    state: &Store,
    access: &Arc<Access>,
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
                if let Err(error) = requests.dispatch(stream, move |stream| handle(stream, state, access)) {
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

/// One connection: read the head, let `routes` admit it, read the body and
/// write the response `routes` builds.
pub(crate) fn handle(mut stream: TcpStream, state: Store, access: Arc<Access>) {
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
    let mut data = Vec::new();
    if !read_until(&mut stream, &mut data, deadline, MAX_HEADER, |d| {
        d.windows(4).any(|w| w == b"\r\n\r\n")
    }) {
        return;
    }
    let header_end = data.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
    let header = String::from_utf8_lossy(&data[..header_end]).into_owned();
    let request = Request::parse(&header);
    let length = match routes::admit(&request, &access) {
        Admission::Answer(answer) => {
            let _ = stream.write_all(&answer);
            return;
        }
        Admission::Events => {
            let _ = match live_updates::subscribe() {
                Ok((_reader, feed)) => send(&mut stream, feed),
                Err(refusal) => stream.write_all(&refusal),
            };
            return;
        }
        Admission::Body(length) => length,
    };
    if !read_until(&mut stream, &mut data, deadline, usize::MAX, |d| {
        d.len() >= header_end + length
    }) {
        return;
    }
    let response = routes::respond(&request, &data[header_end..header_end + length], &state, &access);
    let _ = write(&mut stream, &response);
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
