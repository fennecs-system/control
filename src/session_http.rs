use crate::application::{effects::Effects, runs::Tx};
use crate::server::routes::cookie;
use crate::store::{Applied, Commit};
use crate::{State, chat, storage};
use serde_json::{Value, json};

pub(crate) mod reads;
use reads::ReadTool;

/// Mark the document body as a full-height chat session view.
fn session_page(page: &str) -> String {
    page.replace("<body>", "<body class='session-view'>")
}
/// A chat page; a rejected submission shows its escaped error and keeps the draft.
fn chat_page(state: &State, lens: &str, id: &str, error: &str, draft: &str, header: &str) -> String {
    let page = session_page(&crate::render_with(
        state,
        "session",
        lens,
        id,
        crate::Sidebar::of(header),
    ));
    if error.is_empty() {
        page
    } else {
        chat::rejected(&page, error, draft)
    }
}
/// A chat page that loads the Rust/WASM client.
fn respond_chat(
    status: &str,
    html: &str,
    extra: &str,
    policy: control_http::Policy,
) -> crate::server::routes::Response {
    let page = crate::web_assets::with_client(html);
    crate::server::routes::Response::built(status, "text/html; charset=utf-8", page.as_bytes(), extra, policy)
}

/// Whether the client asked for the composer's JSON reply.
fn accepts_json(header: &str) -> bool {
    header.lines().any(|line| {
        line.split_once(':').is_some_and(|(name, value)| {
            name.eq_ignore_ascii_case("accept") && value.split(',').any(|mime| mime.trim() == "application/json")
        })
    })
}
/// What a send decided under the lock.
enum Sent {
    /// A change to save: what its reply shows once durable, the wake to
    /// release then, and the rollback if storage refuses it while the lock
    /// is held.
    Changed {
        answer: Answer,
        effects: Effects,
        checkpoint: Box<chat::Checkpoint>,
    },
    /// Nothing changed (`/open`, or a refusal already rolled back).
    Answered(Vec<u8>),
}
/// A refused send: the chat page with the error and the draft kept, or the
/// composer's JSON error.
fn refused_send(
    state: &State,
    lens: &str,
    id: &str,
    header: &str,
    fields: &std::collections::HashMap<String, String>,
    message: &str,
) -> Vec<u8> {
    if accepts_json(header) {
        crate::server::routes::Response::built(
            "400 Bad Request",
            "application/json",
            json!({"error":message}).to_string().as_bytes(),
            "",
            control_http::Policy::Embedded,
        )
        .into_bytes()
    } else {
        respond_chat(
            "400 Bad Request",
            &chat_page(
                state,
                lens,
                id,
                message,
                fields.get("message").map(String::as_str).unwrap_or(""),
                header,
            ),
            "",
            crate::previews::dm_policy(&state.previews, id),
        )
        .into_bytes()
    }
}
/// What a saved send answers, copied under the lock and encoded after it.
pub(crate) enum Answer {
    /// Back to the chat page (the native form).
    Chat(String),
    /// The composer's JSON: the chat's title and mode.
    Composer { title: String, improve: bool },
}
impl Answer {
    fn of(state: &State, id: &str, header: &str) -> Self {
        match state.chats.iter().find(|chat| chat.id == id) {
            Some(session) if accepts_json(header) => Self::Composer {
                title: crate::callsigns::name_or_id(&state.chats, id).into_owned(),
                improve: session.improve_mode,
            },
            _ => Self::Chat(id.to_owned()),
        }
    }
    pub(crate) fn render(self) -> Vec<u8> {
        let mut reply = Vec::new();
        let _ = match self {
            Self::Composer { title, improve } => control_http::respond(
                &mut reply,
                "200 OK",
                "application/json",
                json!({"title":title,"improve":improve}).to_string().as_bytes(),
                "",
                control_http::Policy::Embedded,
            ),
            Self::Chat(id) => control_http::respond(
                &mut reply,
                "303 See Other",
                "text/plain",
                b"",
                &format!("Location: /dm/{id}\r\n"),
                control_http::Policy::Embedded,
            ),
        };
        reply
    }
}
// Both native forms and the WASM composer use the same checkpointed command.
fn send_change(
    state: &mut State,
    id: &str,
    lens: &str,
    header: &str,
    fields: &std::collections::HashMap<String, String>,
    tx: Tx,
) -> Sent {
    if fields.get("message").is_some_and(|message| message.trim() == "/open") {
        let response = match chat::viewable(&state.chats, id) {
            Ok(_) => crate::server::routes::Response::built(
                "303 See Other",
                "text/plain",
                b"",
                &format!("Location: /dm/{id}/project\r\n"),
                control_http::Policy::Embedded,
            ),
            Err(message) => respond_chat(
                "400 Bad Request",
                &chat_page(state, lens, id, message, "/open", header),
                "",
                crate::previews::dm_policy(&state.previews, id),
            ),
        };
        return Sent::Answered(response.into_bytes());
    }
    let mut arguments = json!({"id":id,"message":fields.get("message").map(String::as_str).unwrap_or("")});
    if fields.contains_key("composition") {
        arguments["lenses"] = chat::form_lenses(fields, "none");
    }
    if fields.contains_key("queue_mode_present") || fields.contains_key("queue_mode") {
        arguments["queue_mode"] = json!(
            fields
                .get("queue_mode")
                .is_some_and(|value| matches!(value.as_str(), "1" | "true" | "on"))
        );
    }
    let sent = staged(state, "control_chat_send", &arguments, |state| {
        chat::send_applied(state, &arguments, tx).map(|effects| ((), effects))
    });
    match sent {
        Ok(((), effects, checkpoint)) => Sent::Changed {
            answer: Answer::of(state, id, header),
            effects,
            checkpoint: Box::new(checkpoint),
        },
        Err(message) => Sent::Answered(refused_send(state, lens, id, header, fields, &message)),
    }
}
/// `send_change` saved under the lock by `save`, for a caller that already
/// holds the state; the server uses `messages`, which releases it first.
fn send_message(
    state: &mut State,
    id: &str,
    lens: &str,
    header: &str,
    fields: &std::collections::HashMap<String, String>,
    mut save: impl crate::store::Save,
) -> crate::server::routes::Response {
    let reply = match send_change(state, id, lens, header, fields, crate::store::legacy_tx()) {
        Sent::Answered(reply) => reply,
        Sent::Changed {
            answer,
            effects,
            checkpoint,
        } => {
            if save.save_then(state, effects).is_ok() {
                answer.render()
            } else {
                checkpoint.restore(state);
                refused_send(state, lens, id, header, fields, SAVE_FAILED)
            }
        }
    };
    crate::server::routes::Response::Built(reply)
}
/// What a caller is told when its change was refused and rolled back.
const SAVE_FAILED: &str = "Could not save the chat. Try again.";

/// `POST /dm/{id}/messages`, from the native form and the WASM composer. The
/// message is applied under the lock and saved after it is released
/// (`Store::commit`). The caller hears of success only once it is durable.
/// If storage fails after the release, others may already see the message,
/// so it stays and is saved when storage recovers: the caller gets a 503
/// saying "not saved yet". If storage refuses before the release (it was
/// already unavailable), nothing changed: the usual rejection, saying "not
/// saved". Other `/dm/` routes fall through to `handle`.
pub(crate) fn messages(
    store: &crate::Store,
    method: &str,
    path: &str,
    header: &str,
    requested_lens: Option<&str>,
    body: &[u8],
) -> Option<Vec<u8>> {
    let id = path
        .strip_prefix("/dm/")
        .and_then(|route| route.strip_suffix("/messages"))
        .filter(|id| method == "POST" && chat::valid_id(id))?;
    let fields = crate::fields(&String::from_utf8_lossy(body));
    if fields.get("message").is_some_and(|message| {
        control_context::commands::tail(message.trim(), control_context::commands::Kind::Model).is_some()
    }) {
        crate::providers::accounts::refresh(store);
    }
    let lens = |state: &State| crate::lens_ui::selected(&state.lens_library, header, requested_lens).to_owned();
    let committed = send_commit(
        store,
        id,
        header,
        requested_lens,
        &fields,
        crate::storage::submit,
        crate::worker::wake,
    );
    let unavailable = || {
        let mut reply = Vec::new();
        crate::unavailable(&mut reply);
        reply
    };
    let reply = match committed {
        Ok(Commit::Saved(answer)) => answer.render(),
        Ok(Commit::Refused(reply, seen)) => {
            seen.wait();
            reply
        }
        Ok(Commit::NotYet(_, unsaved)) => not_saved_yet(header, &unsaved.to_string()),
        Ok(Commit::NotSaved(error)) => {
            let refused =
                store.read_seen(|state| refused_send(state, &lens(state), id, header, &fields, &error.to_string()));
            refused.map_or_else(
                |_| unavailable(),
                |(reply, seen)| {
                    seen.wait();
                    reply
                },
            )
        }
        Err(_) => unavailable(),
    };
    Some(reply)
}
/// A send as a transaction, with the stage and the wake passed in (tests
/// script the disk). Success carries what its reply shows, encoded after
/// the lock is released; a refusal, rendered under the lock, its bytes.
pub(crate) fn send_commit(
    store: &crate::Store,
    id: &str,
    header: &str,
    requested_lens: Option<&str>,
    fields: &std::collections::HashMap<String, String>,
    submit: impl FnOnce(&mut State, crate::store::Staging) -> std::io::Result<storage::Saving>,
    wake: impl FnOnce(),
) -> Result<Commit<Answer, Vec<u8>>, crate::store::Unavailable> {
    store.commit_with(
        |state, tx| {
            let lens = crate::lens_ui::selected(&state.lens_library, header, requested_lens).to_owned();
            match send_change(state, id, &lens, header, fields, tx) {
                Sent::Changed {
                    answer,
                    effects,
                    checkpoint,
                } => Ok(Applied {
                    answer,
                    effects,
                    undo: move |state: &mut State| checkpoint.restore(state),
                }),
                Sent::Answered(reply) => Err(reply),
            }
        },
        submit,
        wake,
    )
}
/// The message is in the chat but not durable: storage failed after others
/// could see it, so it stays and is saved once storage recovers.
pub(crate) fn not_saved_yet(header: &str, message: &str) -> Vec<u8> {
    let mut reply = Vec::new();
    let _ = if accepts_json(header) {
        control_http::respond(
            &mut reply,
            "503 Service Unavailable",
            "application/json",
            json!({"error":message}).to_string().as_bytes(),
            "",
            control_http::Policy::Embedded,
        )
    } else {
        control_http::respond(
            &mut reply,
            "503 Service Unavailable",
            "text/plain; charset=utf-8",
            message.as_bytes(),
            "",
            control_http::Policy::Embedded,
        )
    };
    reply
}
#[cfg(test)]
pub(crate) fn change_with_save(
    state: &mut State,
    name: &str,
    arguments: &Value,
    mut save: impl crate::store::Save,
) -> Result<Value, std::borrow::Cow<'static, str>> {
    change(state, name, arguments, &mut save)
}
fn change(
    state: &mut State,
    name: &str,
    arguments: &Value,
    save: &mut impl crate::store::Save,
) -> Result<Value, std::borrow::Cow<'static, str>> {
    let tx = crate::store::legacy_tx();
    saved_under_lock(
        state,
        name,
        arguments,
        |state| tool_change(state, name, arguments, tx),
        save,
    )
}
/// `POST /dm/{id}/lenses`: the chat's genes from the form, saved by `save`
/// under the lock.
fn change_lenses(
    state: &mut State,
    id: &str,
    fields: &std::collections::HashMap<String, String>,
    mut save: impl crate::store::Save,
) -> Result<(), std::borrow::Cow<'static, str>> {
    let arguments = json!({"id":id,"lenses":chat::form_lenses(fields,"none")});
    saved_under_lock(
        state,
        "control_chat_lenses",
        &arguments,
        |state| {
            chat::set_lenses(state, &arguments)
                .map(|_| ((), Effects::none()))
                .map_err(Into::into)
        },
        &mut save,
    )
}
fn parse_queue_reorder(fields: &std::collections::HashMap<String, String>) -> Result<chat::QueueReorder, &'static str> {
    if let Some(order) = fields.get("order") {
        let ids: Vec<String> = order
            .split(',')
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .collect();
        if ids.is_empty() {
            return Err("Provide the queued turn order.");
        }
        return Ok(chat::QueueReorder::Order(ids));
    }
    if let Some(run_id) = fields.get("move_id").map(|id| id.trim()).filter(|id| !id.is_empty()) {
        let direction = match fields.get("direction").map(String::as_str) {
            Some("up") => chat::QueueStep::Up,
            Some("down") => chat::QueueStep::Down,
            _ => return Err("Use direction up or down."),
        };
        return Ok(chat::QueueReorder::Step {
            run_id: run_id.to_owned(),
            direction,
        });
    }
    Err("Provide the queued turn order.")
}
/// `POST /dm/{id}/queue`: reorder pending queued turns for chat `id`, saved
/// atomically behind its checkpoint.
fn reorder_queue(
    state: &mut State,
    id: &str,
    fields: &std::collections::HashMap<String, String>,
    mut save: impl crate::store::Save,
) -> Result<Vec<String>, std::borrow::Cow<'static, str>> {
    let request = parse_queue_reorder(fields)?;
    let arguments = json!({"id": id});
    saved_under_lock(
        state,
        "control_chat_queue",
        &arguments,
        |state| {
            chat::reorder_queue(state, id, &request)
                .map(|order| (order, Effects::none()))
                .map_err(Into::into)
        },
        &mut save,
    )
}
/// `control.chat.send` as the operator endpoint runs it (saved under the
/// lock), answering the chat's tail (`chat::Tail`) instead of its detail.
pub(crate) fn send_with_tail(
    state: &mut State,
    arguments: &Value,
    mut save: impl crate::store::Save,
) -> Result<chat::Tail, std::borrow::Cow<'static, str>> {
    let tx = crate::store::legacy_tx();
    saved_under_lock(
        state,
        "control_chat_send",
        arguments,
        |state| {
            let effects = chat::send_applied(state, arguments, tx)?;
            Ok((chat::Tail::of(state, chat::chat_id(arguments)?)?, effects))
        },
        &mut save,
    )
}
/// Applies tool `name` by `apply` behind its checkpoint (`staged`) and saves
/// by `save` under the lock, restoring the checkpoint if the save is refused.
fn saved_under_lock<T>(
    state: &mut State,
    name: &str,
    arguments: &Value,
    apply: impl FnOnce(&mut State) -> Result<(T, Effects), std::borrow::Cow<'static, str>>,
    save: &mut impl crate::store::Save,
) -> Result<T, std::borrow::Cow<'static, str>> {
    let (value, effects, checkpoint) = staged(state, name, arguments, apply)?;
    if save.save_then(state, effects).is_err() {
        checkpoint.restore(state);
        return Err(SAVE_FAILED.into());
    }
    Ok(value)
}
/// A checkpointed tool's change and its answer.
fn tool_change(
    state: &mut State,
    name: &str,
    arguments: &Value,
    tx: Tx,
) -> Result<(Value, Effects), std::borrow::Cow<'static, str>> {
    if crate::tool_registry::lookup(name).is_some_and(|tool| tool.route == crate::tool_registry::Route::Project) {
        let read_only = match arguments.get("read_only") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(value)) => *value,
            Some(_) => return Err("read_only must be a boolean".into()),
        };
        crate::projects::request_with_access(
            state,
            arguments["id"].as_str().unwrap_or(""),
            arguments["path"].as_str().unwrap_or(""),
            arguments["name"].as_str(),
            read_only,
            crate::projects::Requester::Agent { run: None },
        )
        .map(|value| (value, Effects::none()))
        .map_err(Into::into)
    } else if name == "control_models_default" {
        crate::inference::set_default(&mut state.runtime, arguments, crate::providers::save_settings)
            .map(|value| (value, Effects::none()))
            .map_err(Into::into)
    } else if name == "control_accounts_clear" {
        crate::operator_tools::accounts_clear(state, arguments)
            .map(|value| (value, Effects::none()))
            .map_err(Into::into)
    } else if name == "control_bot_manage" {
        crate::operator_tools::bot_manage(state, arguments).map_err(Into::into)
    } else if name == "control_room_claim_release" {
        crate::operator_tools::room_claim_release(state, arguments).map_err(Into::into)
    } else if name == "control_knowledge_save" {
        crate::operator_tools::knowledge_save(state, arguments).map_err(Into::into)
    } else if name == "control_run_cancel" {
        crate::operator_tools::run_cancel(state, arguments, tx)
    } else if name == "control_run_retry" {
        crate::operator_tools::run_retry(state, arguments).map_err(Into::into)
    } else if name == "control_limits_set" {
        crate::operator_tools::limits_set(state, arguments).map_err(Into::into)
    } else if name == "control_chat_model" {
        crate::operator_tools::chat_model(state, arguments)
    } else if name == "control_policy_set" {
        crate::hooks::policy_set(state, arguments)
    } else if name == "control_hooks_lambda_set" {
        crate::hooks::lambda_set(state, arguments)
    } else if name == "control_hooks_defaults" {
        crate::hooks::defaults_set(state, arguments)
    } else if name == "control_chat_hooks" {
        crate::hooks::chat_hooks_set(state, arguments)
    } else if crate::tool_registry::lookup(name).is_some_and(|tool| tool.route == crate::tool_registry::Route::Room) {
        crate::rooms::tool(state, name, arguments)
            .map(|value| (value, Effects::none()))
            .map_err(Into::into)
    } else if name == "control_factory_apply" {
        crate::factory::apply(state, arguments, tx)
    } else if name == "control_factory_destroy" {
        crate::factory::destroy(state, arguments, tx)
    } else if name == "control_program_submit" {
        crate::programs::submit(state, arguments, tx)
    } else if name == "control_program_control" {
        crate::programs::control(state, arguments, tx)
    } else {
        chat::tool_queued(state, name, arguments, tx)
    }
}
/// Applies a checkpointed command by `apply`, which answers what the caller
/// needs. A refusal restores chats, runs and posts together and is
/// returned; otherwise the caller saves, restoring with the checkpoint if
/// the save is refused.
fn staged<T>(
    state: &mut State,
    name: &str,
    arguments: &Value,
    apply: impl FnOnce(&mut State) -> Result<(T, Effects), std::borrow::Cow<'static, str>>,
) -> Result<(T, Effects, chat::Checkpoint), std::borrow::Cow<'static, str>> {
    let related = if name == "control_chat_send" {
        arguments["message"].as_str().and_then(|text| {
            if let Some(answer) = control_context::commands::tail(text.trim(), control_context::commands::Kind::Answer)
            {
                answer
                    .trim()
                    .split_once(char::is_whitespace)
                    .and_then(|(question, _)| {
                        crate::design::answer_target(state, arguments["id"].as_str().unwrap_or(""), question).ok()
                    })
                    .map(str::to_owned)
            } else if let Some(option) =
                control_context::commands::tail(text.trim(), control_context::commands::Kind::Grant)
            {
                option
                    .split_whitespace()
                    .nth(1)
                    .and_then(|request_id| state.grants.waiting().find(|pending| pending.id.0 == request_id))
                    .map(|pending| pending.chat.0.clone())
            } else {
                None
            }
        })
    } else if name == "control_chat_ask" && arguments["id"].is_null() {
        crate::design::desk(state).map(str::to_owned)
    } else if name == "control_chat_withdraw" {
        crate::design::question_chat(state, arguments["question_id"].as_str().unwrap_or("")).map(str::to_owned)
    } else {
        None
    };
    let factory_targets: Vec<&str> = if matches!(name, "control_factory_apply" | "control_factory_destroy") {
        state
            .chats
            .iter()
            .filter(|c| c.scheduled_task.is_some())
            .map(|c| c.id.as_str())
            .collect()
    } else {
        Vec::new()
    };
    let targets: std::collections::HashSet<_> = arguments["id"]
        .as_str()
        .into_iter()
        .chain(related.as_deref())
        .chain(factory_targets)
        .collect();
    let checkpoint = match (name, arguments["message"].as_str()) {
        ("control_chat_send", Some(text)) => chat::Checkpoint::for_send(state, &targets, text),
        _ => chat::Checkpoint::capture(state, &targets),
    };
    match apply(state) {
        Ok((value, effects)) => Ok((value, effects, checkpoint)),
        Err(error) => {
            checkpoint.restore(state);
            Err(error)
        }
    }
}
/// Apply `operation` and checkpoint once; any failure restores chats, runs and posts together.
fn transact<T>(
    state: &mut State,
    operation: impl FnOnce(&mut State) -> Result<(T, Effects), std::borrow::Cow<'static, str>>,
    mut save: impl crate::store::Save,
) -> Result<T, std::borrow::Cow<'static, str>> {
    let checkpoint = chat::Checkpoint::capture(state, &std::collections::HashSet::new());
    let (value, effects) = match operation(state) {
        Ok(applied) => applied,
        Err(error) => {
            checkpoint.restore(state);
            return Err(error);
        }
    };
    if save.save_then(state, effects).is_err() {
        checkpoint.restore(state);
        return Err(SAVE_FAILED.into());
    }
    Ok(value)
}

const OPERATOR: control_mcp::Server = control_mcp::Server {
    name: "control",
    version: env!("CARGO_PKG_VERSION"),
    instructions: None,
    invalid: (control_mcp::INVALID_REQUEST, "Invalid request."),
    unknown: (control_mcp::METHOD_NOT_FOUND, "Method not found."),
};
/// The operator's tools, run under the state lock the caller holds, saving
/// through its `save`.
struct Operator<'a, S>(&'a mut State, S);
impl<S: crate::store::Save> control_mcp::Tools for Operator<'_, S> {
    fn list(&mut self) -> Vec<Value> {
        crate::tool_registry::http_definitions()
    }
    fn call(&mut self, call: control_mcp::Call<'_>) -> Value {
        let (state, save, name, arguments) = (&mut *self.0, &mut self.1, call.name, call.arguments);
        let result: Result<Value, std::borrow::Cow<'static, str>> = if let Some(read) = ReadTool::of(name, arguments) {
            // The steps `/mcp` takes around the lock, here under it.
            read.view(state).and_then(reads::Viewed::value).map_err(Into::into)
        } else if name == "control_accounts_clear" {
            crate::operator_tools::accounts_clear(state, arguments).map_err(Into::into)
        } else if name == "control_channel_bind" {
            crate::operator_tools::channel_bind(state, arguments).map_err(Into::into)
        } else if name == "control_channel_unbind" {
            crate::operator_tools::channel_unbind(arguments).map_err(Into::into)
        } else if name == "control_chat_delete" {
            crate::cleanup::delete_tool(state, arguments, |state| save.save(state)).map_err(Into::into)
        } else if name == "control_state_prune" {
            crate::cleanup::prune_tool(state, arguments, |state| save.save(state)).map_err(Into::into)
        } else if crate::knowledge_tools::known(name) {
            crate::knowledge_tools::local(state, name, arguments, |state| save.save(state)).map_err(Into::into)
        } else if crate::tool_registry::checkpoint(name) {
            change(state, name, arguments, save)
        } else {
            match crate::tool_registry::lookup(name).map(|tool| tool.route) {
                // Served by `mcp_http` before the state lock is taken.
                Some(crate::tool_registry::Route::Package) => {
                    Err("Package tools are served by the HTTP MCP endpoint.".into())
                }
                // Tools that queue work go through the checkpoint above.
                _ => chat::fixed_tool(state, name, arguments).map_err(Into::into),
            }
        };
        match result {
            Ok(value) => control_mcp::data(&value),
            Err(message) => control_mcp::failure(&message),
        }
    }
}

/// The chat pages that only read state: `GET /dm/{id}`, its transcript, its
/// DM picker and its requests panel. The server copies their view under the
/// state lock and renders it after the lock is released (`crate::Read`).
pub(crate) enum ChatPage {
    Page {
        id: String,
        sidebar: crate::Sidebar,
    },
    Transcript(String),
    Conversations(String),
    /// The panel shows each question's age at `now`, read before locking.
    Requests {
        id: String,
        now: crate::design::UnixSeconds,
    },
}
impl ChatPage {
    pub(crate) fn of(method: &str, path: &str, header: &str) -> Option<Self> {
        let route = path.strip_prefix("/dm/").filter(|_| method == "GET")?;
        let (id, operation) = route.split_once('/').unwrap_or((route, ""));
        let id = Some(id).filter(|id| chat::valid_id(id))?.to_owned();
        match operation {
            "" => Some(Self::Page {
                id,
                sidebar: crate::Sidebar::of(header),
            }),
            "transcript" => Some(Self::Transcript(id)),
            "conversations" => Some(Self::Conversations(id)),
            "requests" => Some(Self::Requests {
                id,
                now: crate::design::UnixSeconds::now(),
            }),
            _ => None,
        }
    }
}
pub(crate) enum ChatView {
    Page {
        id: String,
        sidebar: crate::Sidebar,
        dms: crate::navigation::SidebarDms,
        page: Result<chat::Page, Absent>,
        /// What the page may frame, from the same snapshot as its drawer.
        policy: control_http::Policy,
    },
    Transcript(Result<chat::Transcript, &'static str>),
    Conversations(Result<crate::navigation::Picker, &'static str>),
    Requests(Result<chat::Requests, &'static str>, crate::design::UnixSeconds),
}
/// Why a DM page is not shown.
pub(crate) enum Absent {
    /// A Discord DM whose first message has not arrived yet.
    Waiting,
    Refused(&'static str),
}
pub(crate) const CHAT_PAGES: crate::Read<ChatPage, ChatView> = crate::Read {
    view: |state, page| match page {
        ChatPage::Page { id, sidebar } => ChatView::Page {
            policy: crate::previews::dm_policy(&state.previews, &id),
            dms: crate::navigation::SidebarDms::of(state, &id),
            page: chat::Page::of(state, &id).map_err(|message| {
                if chat::discord_actor(&id)
                    .is_some_and(|actor| crate::identity::authorize(&actor, crate::identity::Action::Task).is_ok())
                {
                    Absent::Waiting
                } else {
                    Absent::Refused(message)
                }
            }),
            id,
            sidebar,
        },
        ChatPage::Transcript(id) => ChatView::Transcript(chat::transcript(state, &id)),
        ChatPage::Conversations(id) => ChatView::Conversations(
            chat::viewable(&state.chats, &id).map(|_| crate::navigation::Picker::of(&state.chats, &id)),
        ),
        ChatPage::Requests { id, now } => ChatView::Requests(chat::Requests::of(state, &id), now),
    },
    render: |view| {
        let embedded = |status, mime, body: String| crate::Reply {
            status,
            mime,
            body,
            extra: String::new(),
            policy: control_http::Policy::Embedded,
        };
        let html = |result: Result<String, &'static str>| match result {
            Ok(html) => embedded("200 OK", "text/html; charset=utf-8", html),
            Err(message) => embedded("404 Not Found", "text/plain", message.to_owned()),
        };
        match view {
            ChatView::Page {
                id,
                sidebar,
                dms,
                policy,
                page: Ok(page),
            } => crate::Reply {
                status: "200 OK",
                mime: "text/html; charset=utf-8",
                body: crate::web_assets::with_client(&session_page(&crate::dm_shell(&page, sidebar, &dms))),
                extra: format!("Set-Cookie: control_recent_chat={id}; Path=/; HttpOnly; SameSite=Strict\r\n"),
                policy,
            },
            ChatView::Page {
                page: Err(Absent::Waiting),
                ..
            } => embedded("202 Accepted", "text/html; charset=utf-8", "<!doctype html><html lang='en'><head><meta charset='utf-8'><meta name='color-scheme' content='dark'><meta name='darkreader-lock'><meta http-equiv='refresh' content='2'><title>Control / DM</title></head><body><p>Waiting for the Discord message…</p></body></html>".to_owned()),
            ChatView::Page {
                page: Err(Absent::Refused(message)),
                ..
            } => embedded("404 Not Found", "text/plain", message.to_owned()),
            ChatView::Transcript(transcript) => html(transcript.map(|transcript| transcript.render())),
            ChatView::Conversations(picker) => html(picker.map(|picker| picker.render())),
            ChatView::Requests(requests, now) => html(requests.map(|requests| requests.render(now))),
        }
    },
};
/// `GET /dm/{id}/artifacts`, `/memory`, `/context` and `/stats`: what a DM's
/// turns left behind. The view copies the Memory Tree or stats and locates the
/// artifacts and Control input in state; files and authorization run after the
/// lock is released.
pub(crate) struct FilePage {
    id: String,
    query: std::collections::HashMap<String, String>,
    kind: crate::navigation::DmSubpage,
    sidebar: crate::Sidebar,
}
impl FilePage {
    pub(crate) fn of(
        method: &str,
        path: &str,
        query: &std::collections::HashMap<String, String>,
        sidebar: crate::Sidebar,
    ) -> Option<Self> {
        use crate::navigation::DmSubpage;
        let route = path.strip_prefix("/dm/").filter(|_| method == "GET")?;
        let (id, operation) = route.split_once('/')?;
        let kind = match operation {
            "artifacts" => DmSubpage::Artifacts,
            "memory" => DmSubpage::Memory,
            "context" => DmSubpage::Context,
            "stats" => DmSubpage::Stats,
            _ => return None,
        };
        chat::valid_id(id).then(|| Self {
            id: id.to_owned(),
            query: query.clone(),
            kind,
            sidebar,
        })
    }
}
pub(crate) enum Located {
    Artifacts(Result<crate::artifacts::Page, &'static str>),
    Memory(Result<Box<crate::identity::Unchecked<crate::compaction::tree::Overview>>, &'static str>),
    Context(std::io::Result<crate::turn_context::Trace>),
    Stats(Result<Box<crate::identity::Unchecked<control_web::usage::ChatStats>>, &'static str>),
}
impl Located {
    fn section(&self) -> crate::navigation::DmSubpage {
        use crate::navigation::DmSubpage;
        match self {
            Self::Artifacts(_) => DmSubpage::Artifacts,
            Self::Memory(_) => DmSubpage::Memory,
            Self::Context(_) => DmSubpage::Context,
            Self::Stats(_) => DmSubpage::Stats,
        }
    }
}
pub(crate) struct FileView {
    chat_id: String,
    located: Located,
    sidebar: crate::Sidebar,
    dms: crate::navigation::SidebarDms,
}
pub(crate) const FILE_PAGES: crate::Read<FilePage, FileView> = crate::Read {
    view: |state,
           FilePage {
               id,
               query,
               kind,
               sidebar,
           }| {
        use crate::navigation::DmSubpage;
        let located = match kind {
            DmSubpage::Artifacts => Located::Artifacts(crate::artifacts::Page::of(state, &id, &query)),
            DmSubpage::Memory => Located::Memory(crate::compaction::overview(state, &id, &query).map(Box::new)),
            DmSubpage::Context => Located::Context(crate::turn_context::Trace::of(state, &id, &query)),
            DmSubpage::Stats => Located::Stats(crate::usage::chat_stats(state, &id).map(Box::new)),
        };
        let dms = crate::navigation::SidebarDms::of(state, &id);
        FileView {
            chat_id: id,
            located,
            sidebar,
            dms,
        }
    },
    render: |FileView {
                 chat_id,
                 located,
                 sidebar,
                 dms,
             }| {
        let section = located.section();
        let html = match located {
            Located::Artifacts(page) => page.and_then(|page| page.read()).map_err(str::to_owned),
            Located::Memory(overview) => overview
                .and_then(|overview| overview.check(crate::identity::authorize))
                .and_then(|overview| overview.render())
                .map_err(str::to_owned),
            Located::Context(trace) => trace.and_then(|trace| trace.read()).map_err(|error| error.to_string()),
            Located::Stats(stats) => stats
                .and_then(|stats| stats.check(crate::identity::authorize))
                .map(|stats| stats.render())
                .map_err(str::to_owned),
        };
        let (status, mime, body) = match html {
            Ok(html) => {
                let chat_title = dms.title(&chat_id).unwrap_or(&chat_id);
                let heading = crate::navigation::dm_subpage_heading(&chat_id, chat_title, section);
                (
                    "200 OK",
                    "text/html; charset=utf-8",
                    crate::shell_with_heading("artifact-page", &heading, &html, sidebar, &dms),
                )
            }
            Err(message) => ("404 Not Found", "text/plain", message),
        };
        crate::Reply {
            status,
            mime,
            body,
            extra: String::new(),
            policy: control_http::Policy::Embedded,
        }
    },
};

/// `GET /dms`: the New DM page, or the DM the browser remembers.
pub(crate) struct Dms {
    /// The remembered DM, unless the request asks for a new one.
    recent: Option<String>,
    /// The lens the request names (`lens_ui::requested`); the view keeps it
    /// only when the library has it.
    lens: String,
    discuss: Option<String>,
    improve: bool,
    sidebar: crate::Sidebar,
}
impl Dms {
    pub(crate) fn of(query: &std::collections::HashMap<String, String>, header: &str, lens: String) -> Self {
        let fresh = ["new", "discuss", "improve"].iter().any(|key| query.contains_key(*key));
        Self {
            recent: cookie(header, "control_recent_chat")
                .filter(|id| !fresh && chat::valid_id(id))
                .map(str::to_owned),
            lens,
            discuss: query.get("discuss").cloned(),
            improve: query.get("improve").is_some_and(|v| v == "1"),
            sidebar: crate::Sidebar::of(header),
        }
    }
}
pub(crate) enum DmsView {
    Recent(String),
    New {
        landing: Box<chat::Landing>,
        sidebar: crate::Sidebar,
        dms: crate::navigation::SidebarDms,
    },
}
pub(crate) const DMS: crate::Read<Dms, DmsView> = crate::Read {
    view: |state, dms| match dms.recent.filter(|id| chat::viewable(&state.chats, id).is_ok()) {
        Some(id) => DmsView::Recent(id),
        None => DmsView::New {
            landing: Box::new(chat::Landing::of(
                state,
                crate::lens_ui::known(&state.lens_library, &dms.lens),
                dms.discuss.as_deref(),
                dms.improve,
            )),
            sidebar: dms.sidebar,
            dms: crate::navigation::SidebarDms::of(state, ""),
        },
    },
    render: |view| match view {
        DmsView::Recent(id) => crate::Reply {
            status: "303 See Other",
            mime: "text/plain",
            body: String::new(),
            extra: format!("Location: /dm/{id}\r\n"),
            policy: control_http::Policy::Embedded,
        },
        DmsView::New { landing, sidebar, dms } => crate::Reply {
            status: "200 OK",
            mime: "text/html; charset=utf-8",
            body: crate::web_assets::with_client(&session_page(&crate::shell_with_dms(
                "session-list",
                &landing.render(),
                sidebar,
                &dms,
            ))),
            extra: String::new(),
            policy: control_http::Policy::Chat,
        },
    },
};

/// The operator MCP: `/mcp` over HTTP and the chat bridge's in-process
/// calls, saving through `save`.
pub fn rpc_with(state: &mut State, save: impl crate::store::Save, request: &Value) -> Value {
    control_mcp::serve(&OPERATOR, request, &mut Operator(state, save))
}
/// `rpc_with`, saving under the lock.
#[cfg(test)]
pub fn rpc(state: &mut State, request: &Value) -> Value {
    rpc_with(state, storage::save, request)
}

/// `handle_with`, saving under the lock.
#[cfg(test)]
pub(crate) fn handle(
    state: &mut State,
    method: &str,
    target: &str,
    lens: &str,
    header: &str,
    body: &[u8],
) -> Option<crate::server::routes::Response> {
    handle_with(state, storage::save, method, target, lens, header, body)
}
/// The chat routes that change state, saving through `save`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn handle_with(
    state: &mut State,
    mut save: impl crate::store::Save,
    method: &str,
    target: &str,
    lens: &str,
    header: &str,
    body: &[u8],
) -> Option<crate::server::routes::Response> {
    use crate::server::routes::Response;
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if method == "GET" && path == "/" && crate::fields(query).get("view").is_some_and(|v| v == "evolution") {
        return Some(Response::built(
            "303 See Other",
            "text/plain",
            b"",
            "Location: /dms?improve=1\r\n",
            control_http::Policy::Embedded,
        ));
    }
    if path == crate::history_view::PATH && method == "GET" {
        // Older history URLs redirect here (`url_names::history`). The client
        // loads a DM's turns when its row opens. The server serves this and
        // the turns before taking the lock; a caller holding state gets the
        // same bytes.
        let filter = crate::history_view::Filter::from(&crate::fields(query));
        return Some(
            crate::history_view::HISTORY
                .reply(state, (filter, crate::Sidebar::of(header)))
                .into_response(),
        );
    }
    if path == "/bots/history/turns" && method == "GET" {
        let filter = crate::history_view::Filter::from(&crate::fields(query));
        return Some(crate::history_view::DM_TURNS.reply(state, filter).into_response());
    }
    if path == "/bots/graveyard" && method == "GET" {
        // The scroll loader's next page: rows only, no page shell. The server
        // serves it before taking the lock; a caller holding state gets the
        // same bytes.
        let query = crate::graveyard::Query::from(&crate::fields(query));
        return Some(crate::graveyard::NEXT_PAGE.reply(state, query).into_response());
    }
    if path == "/dms" && method == "GET" {
        // The server serves this before taking the lock; a caller holding
        // state gets the same bytes.
        let landing = Dms::of(&crate::fields(query), header, lens.to_owned());
        return Some(DMS.reply(state, landing).into_response());
    }
    if ["/dms", "/improve"].contains(&path) && method == "POST" {
        let fields = crate::fields(&String::from_utf8_lossy(body));
        let chosen = fields.get("lens").map(String::as_str).unwrap_or(lens);
        let arguments = json!({"lenses":chat::form_lenses(&fields,lens),"room":fields.get("room").filter(|room|!room.is_empty()),"design_context":fields.get("design_context"),"mode":if path == "/improve" {json!("improve")} else {Value::Null}});
        let text = fields
            .get(if path == "/improve" { "objective" } else { "message" })
            .filter(|text| !text.trim().is_empty());
        // Create and first message commit together, so a rejected message leaves no empty chat.
        let result = transact(
            state,
            |state| {
                let tx = crate::store::legacy_tx();
                let id = chat::create_from(state, &arguments)?;
                let effects = match text {
                    Some(text) => chat::send_applied(state, &json!({"id":id,"message":text}), tx)?,
                    None => Effects::none(),
                };
                Ok((id, effects))
            },
            |state: &mut State| save.save(state),
        );
        let response = match result {
            Ok(id) => Response::built(
                "303 See Other",
                "text/plain",
                b"",
                &format!("Location: /dm/{}\r\n{}", id, crate::lens_ui::cookie(chosen)),
                control_http::Policy::Embedded,
            ),
            Err(message) => {
                let html = chat::rejected(
                    &chat::landing_mode(state, lens, fields.get("design_context").map(String::as_str), false),
                    &message,
                    text.map(String::as_str).unwrap_or(""),
                );
                let dms = crate::navigation::SidebarDms::of(state, "");
                respond_chat(
                    "400 Bad Request",
                    &session_page(&crate::shell_with_dms(
                        "session-list",
                        &html,
                        crate::Sidebar::of(header),
                        &dms,
                    )),
                    "",
                    control_http::Policy::Chat,
                )
            }
        };
        return Some(response);
    }
    let route = path.strip_prefix("/dm/")?;
    // The server serves these before taking the lock (`read_reply`);
    // a caller already holding the state, such as a test, gets the same bytes.
    if let Some(page) = ChatPage::of(method, path, header) {
        return Some(CHAT_PAGES.reply(state, page).into_response());
    }
    if let Some(page) = FilePage::of(method, path, &crate::fields(query), crate::Sidebar::of(header)) {
        return Some(FILE_PAGES.reply(state, page).into_response());
    }
    let (id, operation) = route.split_once('/').unwrap_or((route, ""));
    if !chat::valid_id(id) {
        return Some(Response::built(
            "404 Not Found",
            "text/plain",
            b"Chat not found.",
            "",
            control_http::Policy::Embedded,
        ));
    }
    let response = if method == "POST" && operation == "lenses" {
        let fields = crate::fields(&String::from_utf8_lossy(body));
        match change_lenses(state, id, &fields, |state: &mut State| save.save(state)) {
            Ok(_) => Response::built(
                "303 See Other",
                "text/plain",
                b"",
                &format!("Location: /dm/{id}\r\n"),
                control_http::Policy::Embedded,
            ),
            Err(message) => respond_chat(
                "400 Bad Request",
                &chat_page(state, lens, id, &message, "", header),
                "",
                crate::previews::dm_policy(&state.previews, id),
            ),
        }
    } else if method == "POST" && operation == "messages" {
        let fields = crate::fields(&String::from_utf8_lossy(body));
        send_message(state, id, lens, header, &fields, save)
    } else if method == "POST" && operation == "queue" {
        let fields = crate::fields(&String::from_utf8_lossy(body));
        let wants_json = accepts_json(header) || fields.get("response").is_some_and(|v| v == "json");
        match reorder_queue(state, id, &fields, |state: &mut State| save.save(state)) {
            Ok(order) if wants_json => Response::built(
                "200 OK",
                "application/json",
                json!({"ok": true, "order": order}).to_string().as_bytes(),
                "",
                control_http::Policy::Embedded,
            ),
            Ok(_) => Response::built(
                "303 See Other",
                "text/plain",
                b"",
                &format!("Location: /dm/{id}/transcript#latest\r\n"),
                control_http::Policy::Embedded,
            ),
            Err(message) if wants_json => Response::built(
                "400 Bad Request",
                "application/json",
                json!({"error": message}).to_string().as_bytes(),
                "",
                control_http::Policy::Embedded,
            ),
            Err(message) => Response::built(
                "400 Bad Request",
                "text/plain; charset=utf-8",
                message.as_bytes(),
                "",
                control_http::Policy::Embedded,
            ),
        }
    } else {
        Response::built(
            "405 Method Not Allowed",
            "text/plain",
            b"Unsupported chat operation.",
            "",
            control_http::Policy::Embedded,
        )
    };
    Some(response)
}

#[cfg(test)]
mod tests;
