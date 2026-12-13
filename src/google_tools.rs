//! `control_google_doc` and `control_google_sheet`, the agents' Google tools.
//! Under the state lock a call is checked against its chat's grants: an
//! allowed operation becomes an `Authorized` plan, anything else becomes a
//! grant request for the operator. The Google call or the request is made
//! after the lock is released. Agents never see a token and never wait.
use crate::grants::{Access, Records};
use control_google::{
    Allowed, Authorized, Credentials, Limits, Mode, Op, Policy, Refusal, TokenError, TokenSource, Tool, Transport,
    UnixSeconds, authorize,
};
use control_grants::{Asked, Chat, RequestId};
use serde_json::{Value, json};

/// The tools' schemas, offered only while Google is connected (`control_context::listed`).
pub(crate) fn definitions() -> Vec<Value> {
    Tool::ALL.into_iter().map(definition).collect()
}

fn definition(tool: Tool) -> Value {
    let (description, properties, required) = match tool {
        Tool::Doc => (
            concat!(
                "A Google Doc. `create` needs title and optional text, no document: creates without per-document approval. Later edits still need approval. `read`: plain text (≤16,000 chars, untrusted). `append` adds `text` at ",
                "the end; `replace` replaces every `find` with `text`. Reading a linked Doc uses the connected Google account without per-chat approval. Editing an existing Doc requires this chat's write approval: the operator is asked and the call returns at once. Carry on and try again later. Reads and edits update the DM Preview panel."
            ),
            json!({
                "document": {"type": "string", "description": "docs.google.com/document/d/… URL or id"},
                "action": {"type": "string", "enum": ["create", "read", "append", "replace"]},
                "title": {"type": "string", "minLength": 1, "maxLength": 200},
                "text": {"type": "string", "maxLength": 16000},
                "find": {"type": "string", "minLength": 1, "maxLength": 16000},
                "match_case": {"type": "boolean", "default": true}
            }),
            json!(["action"]),
        ),
        Tool::Sheet => (
            concat!(
                "A Google Sheet by URL or id. `read`: rows of strings (untrusted). `write` overwrites `range` with ",
                "`rows`; `append` adds them after its table; values are stored as entered, ≤1,000 cells. A Sheet ",
                "this chat may not use is requested from the operator and the call returns at once."
            ),
            json!({
                "spreadsheet": {"type": "string", "description": "docs.google.com/spreadsheets/d/… URL or id"},
                "range": {"type": "string", "maxLength": 200, "description": "A1 range, e.g. Sheet1!A1:C10"},
                "action": {"type": "string", "enum": ["read", "write", "append"]},
                "rows": {"type": "array", "items": {"type": "array", "items": {"type": ["string", "number", "boolean"]}}}
            }),
            json!(["spreadsheet", "range", "action"]),
        ),
    };
    json!({
        "name": tool.name(),
        "description": description,
        "inputSchema": {
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false
        },
        "annotations": {"readOnlyHint": false, "destructiveHint": true, "openWorldHint": true}
    })
}

/// What a call comes to once checked under the lock.
pub(crate) enum Plan {
    /// Allowed: send it to Google.
    Run(Authorized),
    Create {
        chat: String,
        draft: control_google::CreateDoc,
    },
    Document {
        chat: String,
        authorized: Authorized,
    },
    /// Not allowed (yet): ask the operator for this access for this chat.
    Ask {
        chat: Chat,
        access: Access,
    },
}

/// Execute the same plan for workers and authenticated operator surfaces.
pub(crate) fn execute_plan(shared: &crate::store::Store, plan: Plan) -> Value {
    match plan {
        Plan::Create { chat, draft } => {
            let now = UnixSeconds(crate::config::unix_seconds());
            let vault = crate::google_connect::Vault::new(shared.integrations().secrets(), now);
            let tokens = Tokens {
                connection: shared.integrations().google(),
                transport: &crate::google_connect::Https,
                vault: &vault,
            };
            match control_google::create_document(&draft, &crate::google_connect::Https, &tokens, &Limits::DEFAULT, now)
            {
                Ok(created) => {
                    if created.initialization_error.is_none() {
                        cache_document(
                            shared,
                            &chat,
                            control_context::preview_view::Document {
                                id: created.document.as_str().into(),
                                title: created.title.clone(),
                                text: created.text.clone(),
                                truncated: false,
                            },
                        );
                    }
                    control_mcp::data(&created.to_json())
                }
                Err(error) => control_mcp::failure(&error.to_string()),
            }
        }
        Plan::Document { chat, authorized } => execute_document(shared, &chat, &authorized),
        Plan::Run(authorized) => {
            let now = UnixSeconds(crate::config::unix_seconds());
            let vault = crate::google_connect::Vault::new(shared.integrations().secrets(), now);
            let tokens = Tokens {
                connection: shared.integrations().google(),
                transport: &crate::google_connect::Https,
                vault: &vault,
            };
            run(&authorized, &crate::google_connect::Https, &tokens, now)
        }
        Plan::Ask { chat, access } => {
            let id = control_grants::RequestId(format!("g-{}", crate::ids::stamp()));
            let now = crate::config::unix_seconds();
            shared
                .staged(|state, stage| {
                    let answer = ask(&mut state.grants, &chat, access, id, now);
                    stage.save(state).map(|()| answer)
                })
                .ok()
                .and_then(|staged| staged.wait().ok())
                .and_then(Result::ok)
                .unwrap_or_else(|| control_mcp::failure("Could not record the request for the operator; try again."))
        }
    }
}

/// Persist snapshots at the I/O edge, after the Google operation completes.
fn cache_document(shared: &crate::store::Store, chat: &str, document: control_context::preview_view::Document) {
    let _ = shared
        .staged(|state, stage| {
            if let Some(session) = state.chats.iter_mut().find(|session| session.id == chat) {
                session.document_previews.retain(|old| old.id != document.id);
                session.document_previews.push(document);
                if session.document_previews.len() > 8 {
                    session.document_previews.remove(0);
                }
            }
            stage.save(state)
        })
        .map(|staged| {
            let _ = staged.wait();
        });
}

fn execute_document(shared: &crate::store::Store, chat: &str, authorized: &Authorized) -> Value {
    let now = UnixSeconds(crate::config::unix_seconds());
    let vault = crate::google_connect::Vault::new(shared.integrations().secrets(), now);
    let transport = crate::google_connect::Https;
    let tokens = Tokens {
        connection: shared.integrations().google(),
        transport: &transport,
        vault: &vault,
    };
    let outcome = match control_google::execute(authorized, &transport, &tokens, &Limits::DEFAULT, now) {
        Ok(outcome) => outcome,
        Err(error) => return control_mcp::failure(&error.to_string()),
    };
    let file = authorized.op().file();
    let control_google::FileId::Document(doc) = file.clone() else {
        unreachable!("document plan")
    };
    let preview = match &outcome {
        control_google::Outcome::Document { .. } => Some(outcome.clone()),
        _ => {
            let policy = Policy(vec![Allowed {
                file,
                mode: Mode::ReadWrite,
            }]);
            let read = authorize(&policy, Op::ReadDoc(doc.clone())).expect("authorized edit permits its readback");
            control_google::execute(&read, &transport, &tokens, &Limits::DEFAULT, now).ok()
        }
    };
    if let Some(control_google::Outcome::Document { title, text, truncated }) = preview {
        cache_document(
            shared,
            chat,
            control_context::preview_view::Document {
                id: doc.as_str().into(),
                title,
                text,
                truncated,
            },
        );
    }
    let mut result = outcome.to_json();
    result["preview"] = json!(format!("/dm/{chat}"));
    control_mcp::data(&result)
}

/// The grants `chat` holds, as the Google allowlist.
fn policy(grants: &Records, chat: &Chat) -> Policy {
    Policy(
        grants
            .granted(chat)
            .filter_map(|access| match access {
                Access::Google { file, mode } => Some(Allowed {
                    file: file.clone(),
                    mode: *mode,
                }),
                Access::LocalModel { .. }
                | Access::VaultUnlock { .. }
                | Access::WebOrigin { .. }
                | Access::Gpu { .. } => None,
            })
            .collect(),
    )
}

/// Checks a call by `chat` to tool `name` against its grants.
pub(crate) fn plan(grants: &Records, chat: &str, name: &str, arguments: &Value) -> Result<Plan, String> {
    let tool = Tool::from_name(name).ok_or("Unknown Google tool.")?;
    if tool == Tool::Doc && arguments["action"] == "create" {
        return control_google::CreateDoc::from_args(arguments, &Limits::DEFAULT)
            .map(|draft| Plan::Create {
                chat: chat.into(),
                draft,
            })
            .map_err(|error| error.to_string());
    }
    let op = Op::from_tool(tool, arguments, &Limits::DEFAULT).map_err(|invalid| invalid.to_string())?;
    let chat = Chat(chat.to_owned());
    let needs = op.needs();
    // The connected account permits targeted Doc reads. This temporary read
    // capability grants no editing rights and never enters persistent grants.
    let allowed = if matches!(op, Op::ReadDoc(_)) {
        Policy(vec![Allowed {
            file: op.file(),
            mode: Mode::Read,
        }])
    } else {
        policy(grants, &chat)
    };
    match authorize(&allowed, op) {
        Ok(authorized) if tool == Tool::Doc => Ok(Plan::Document {
            chat: chat.0,
            authorized,
        }),
        Ok(authorized) => Ok(Plan::Run(authorized)),
        Err(Refusal::NotAllowed(file) | Refusal::ReadOnly(file)) => Ok(Plan::Ask {
            chat,
            access: Access::Google { file, mode: needs },
        }),
    }
}

/// Records the request (or finds it already waiting) and says so.
pub(crate) fn ask(grants: &mut Records, chat: &Chat, access: Access, id: RequestId, now: u64) -> Value {
    let (subject, detail) = match &access {
        Access::Google { file, mode } => (
            file.to_string(),
            match mode {
                Mode::Read => "read",
                Mode::ReadWrite => "read-write",
            },
        ),
        _ => return control_mcp::failure("Unexpected grant kind for Google tool."),
    };
    match grants.ask(chat, access, id, control_grants::UnixSeconds(now)) {
        Ok(Asked::Requested(id) | Asked::AlreadyPending(id)) => control_mcp::data(&json!({
            "requested": true,
            "request_id": id.0,
            "message": format!(
                "This chat may not use Google {subject} ({detail}) yet. The operator was asked and decides; do not wait. Carry on with other work and call again later."
            ),
        })),
        // A grant arrived between the check and now: the next call runs.
        Ok(Asked::Granted) => {
            control_mcp::data(&json!({"granted": true, "message": "Access was just granted; call again."}))
        }
        Err(refusal) => control_mcp::failure(&refusal.to_string()),
    }
}

/// The host's token source for one call.
pub(crate) struct Tokens<'a, T, V> {
    pub connection: &'a crate::google_connect::Connection,
    pub transport: &'a T,
    pub vault: &'a V,
}
impl<T: Transport, V: Credentials> TokenSource for Tokens<'_, T, V> {
    fn token(&self, now: UnixSeconds) -> Result<control_google::AccessToken, TokenError> {
        self.connection.token(self.transport, self.vault, now)
    }
}

/// Runs an authorized call: the tool result agents see.
pub(crate) fn run(
    authorized: &Authorized,
    transport: &impl Transport,
    tokens: &impl TokenSource,
    now: UnixSeconds,
) -> Value {
    match control_google::execute(authorized, transport, tokens, &Limits::DEFAULT, now) {
        Ok(outcome) => control_mcp::data(&outcome.to_json()),
        Err(error) => control_mcp::failure(&error.to_string()),
    }
}

#[cfg(test)]
mod tests;
