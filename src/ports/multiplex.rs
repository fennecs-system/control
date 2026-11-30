//! One verified container listener, with independent bounded TCP sessions.
use super::multiplex_transport::{Incoming, Transport};
use super::*;
use crate::store::Store;
const _: () = assert!(MAX_CONNECTIONS == super::multiplex_transport::CONNECTIONS);

struct Process {
    child: Child,
    transport: Arc<Transport>,
    reader: Option<std::thread::JoinHandle<()>>,
    heartbeat: Option<Task<()>>,
}
impl Drop for Process {
    fn drop(&mut self) {
        self.transport.stop();
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(task) = self.reader.take() {
            let _ = task.join();
        }
        if let Some(task) = self.heartbeat.take() {
            let _ = task.join();
        }
    }
}
/// Runs one `listen-multi` relay, which `spawn` starts inside a verified
/// container, until it fails or `alive` turns false, handing every stream the
/// container opens to `session` on its own thread. Returns once all sessions end.
pub(super) fn serve(
    spawner: &Spawner,
    spawn: impl FnOnce() -> io::Result<Child>,
    alive: &dyn Fn() -> bool,
    ready: &dyn Fn(),
    session: impl Fn(Incoming, Arc<Transport>) + Clone + Send + 'static,
) -> io::Result<()> {
    let mut child = spawn()?;
    let output = handshake(
        spawner,
        &mut child,
        b"CONTROL_RELAY_V3_READY\n",
        Duration::from_secs(3),
        alive,
    )?;
    let Some(input) = child.stdin.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(io::Error::other("Relay input unavailable"));
    };
    let (transport, incoming, reader) = Transport::start(output, input, true);
    let ping = transport.clone();
    let heartbeat = started(spawner, Kind::Service, move || {
        while ping.alive() {
            if ping.send(0, protocol::Kind::Ping, &[]).is_err() {
                ping.stop();
                break;
            }
            thread::sleep(Duration::from_millis(250));
        }
    });
    let process = Process {
        child,
        transport,
        reader: Some(reader),
        heartbeat: Some(heartbeat),
    };
    ready();
    let mut sessions: Vec<Task<()>> = Vec::new();
    while process.transport.alive() && alive() {
        sessions.retain(|task| !task.is_finished());
        match incoming.recv_timeout(Duration::from_millis(50)) {
            Ok(connection) => {
                let (session, link) = (session.clone(), process.transport.clone());
                sessions.push(started(spawner, Kind::Job, move || session(connection, link)));
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(_) => break,
        }
    }
    drop(process);
    for task in sessions {
        let _ = task.join();
    }
    Err(io::Error::other("Relay stopped or lost its host connection"))
}
fn listen(spawner: &Spawner, shared: &Store, port: &Port, cancel: &Arc<AtomicBool>) -> io::Result<()> {
    let service = live_service(shared, port, cancel)?;
    let binding = crate::services::port_binding(crate::engine::isolation(), &service, &port.container)?;
    live_service(shared, port, cancel)?;
    let (owner, route, stop) = (shared.clone(), port.clone(), cancel.clone());
    let expires = port.approval.as_ref().unwrap().expires;
    serve(
        spawner,
        || {
            binding.spawn(
                crate::engine::isolation(),
                RelayMode::Multiplex,
                port.service_port,
                expires,
            )
        },
        &|| live_service(shared, port, cancel).is_ok(),
        &|| receipt(shared, port, true, ""),
        move |connection, link| {
            let (shared, port, cancel) = (&owner, &route, &stop);
            // Every stream receives the same exact endpoint and live
            // generation/grant checks; no client-provided target exists.
            let socket = (|| {
                live_service(shared, port, cancel)?;
                if !shared.read(|state| peer_listening(&state.ports, port)).unwrap_or(false) {
                    return Err(io::Error::other("Peer ingress is not listening"));
                }
                let target = port
                    .approval
                    .as_ref()
                    .and_then(|approval| approval.pinned)
                    .ok_or_else(|| io::Error::other("Missing pinned target"))?;
                let socket = TcpStream::connect_timeout(&target, Duration::from_secs(2))?;
                live_service(shared, port, cancel)?;
                Ok(socket)
            })();
            match socket {
                Ok(socket) => {
                    let _ = link.attach(connection, socket);
                }
                Err(error) => {
                    link.reject(connection);
                    receipt(shared, port, true, &error.to_string());
                }
            }
        },
    )
}
pub(super) fn egress(shared: Store, port: Port, cancel: Arc<AtomicBool>, spawner: &Spawner) -> io::Result<()> {
    while live_service(&shared, &port, &cancel).is_ok() {
        if let Err(error) = listen(spawner, &shared, &port, &cancel) {
            receipt(&shared, &port, false, &error.to_string());
        }
        for _ in 0..10 {
            if live_service(&shared, &port, &cancel).is_err() {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
    receipt(&shared, &port, false, "");
    Ok(())
}
