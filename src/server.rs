//! `control serve`: load the node, start its supervisors, serve HTTP until
//! shutdown, then stop them and leave a compact state file.
pub(crate) mod routes;
pub(crate) mod socket;

use crate::{access, config, model_calls, ports, previews, projects, scores, services, shutdown, storage, worker};
use control_effect::spawn::{Kind, Spawner};
use std::sync::Arc;

pub(crate) fn serve(spawner: &Spawner, addr: &str) -> std::io::Result<()> {
    let listener = socket::bind(addr)?;
    storage::initialize()?;
    let _state_lock = storage::lock()?;
    let access = Arc::new(access::Access::load()?);
    let mut loaded = storage::load()?;
    if let Err(error) = model_calls::recover() {
        loaded.runtime.notice = format!("Text-call cleanup needs inspection: {error}");
    }
    // No import runs yet; a staged copy left by the last process is unreferenced.
    if let Err(error) = projects::discard_interrupted_imports() {
        eprintln!("Could not remove interrupted folder imports: {error}");
    }
    let state = crate::Store::new(loaded);
    // The one unlock this process makes on its own: a hardware factor prompts
    // here, once. If it is refused, integrations that need secrets report
    // themselves unavailable until the operator unlocks from `/google`.
    if !state.integrations().unlock(crate::secrets_cli::node_store) {
        eprintln!("Secrets vault locked or not set up; integrations that need it are unavailable.");
    }
    shutdown::install(spawner)?;
    let accept_wake = socket::wake_on_shutdown(spawner, &listener)?;
    let preview_state = state.clone();
    let preview_restore = spawner
        .spawn(Kind::Job, None, move || previews::restore(preview_state))
        .expect("failed to spawn thread");
    let workers = worker::start(state.clone(), spawner);
    let services = services::supervise(state.clone(), spawner);
    let ports = ports::supervise(state.clone(), spawner);
    let scores = scores::supervise(state.clone(), spawner);
    println!(
        "control · {} · run control open in another terminal to sign in",
        config::server_url()
    );
    let mut requests = socket::Requests::new(spawner.clone());
    let listener_error = socket::accept(listener, &state, &access, &mut requests);
    let _ = accept_wake.join();
    eprintln!("Control is stopping; waiting for owned workers and saving state.");
    let stopped = workers.join();
    let service_failed = services.join().is_err();
    let port_failed = ports.join().is_err();
    let _ = scores.join();
    let _ = preview_restore.join();
    // Already-admitted HTTP tool calls have their own bounded waits. Let those
    // handlers finish too before the final state save and process exit.
    let requests_result = requests.join();
    // Approved folder imports run after their HTTP response; each stops at its
    // next copied entry and records the interruption beside its request.
    projects::join_imports();
    state
        .read(|state| -> std::io::Result<()> {
            // A stopped node leaves a self-contained `state.json` (empty patch log), so
            // older builds and offline readers need nothing else.
            storage::compact(state)?;
            stopped?;
            if service_failed {
                return Err(std::io::Error::other(
                    "Service supervisor stopped unexpectedly; inspect retained service identities.",
                ));
            }
            if port_failed {
                return Err(std::io::Error::other(
                    "Port supervisor stopped unexpectedly; inspect retained port approvals.",
                ));
            }
            requests_result?;
            match listener_error {
                Some(error) => Err(error),
                None => Ok(()),
            }
        })
        .map_err(|_| {
            std::io::Error::other("State unavailable during shutdown; retained attempts require inspection on restart.")
        })?
}
