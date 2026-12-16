//! Operator-approved project resources. Models can request access, never grant it.
//! Host Git only touches the initial operator-approved source and fresh metadata;
//! subsequent agent-written repositories are copied without executing host Git.
mod publish;
mod repositories;

pub(crate) use publish::{PublishPlan, skip_publish};
pub(crate) use repositories::configure_github_checkout;

use crate::application::effects::Effects;
use crate::store::{Applied, Commit, Save, Store};
use crate::{State, identity::Action};
use control_effect::spawn::{Kind, Start, Task};
use control_journal::snapshot::Part;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Mount {
    pub name: String,
    pub path: String,
    pub message_index: Option<usize>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub read_only: bool,
}
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Project {
    pub request: String,
    pub path: String,
    pub grant: Option<String>,
    pub head: Option<String>,
    #[serde(default)]
    pub message_index: Option<usize>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub pending: bool,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub mounts: Vec<Mount>,
    #[serde(default)]
    pub named: bool,
    /// When true on a pending request, the requested folder opens read-only
    /// (skipping per-turn checkpointing and preview publication).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub read_only: bool,
    /// A pending request's predecessor: the chat's project before it was made,
    /// restored when the operator dismisses it. `None` when there was none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<Box<Project>>,
    /// The turn that asked for a pending request, told if it is dismissed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    /// More folders a pending operator `/open` list requested with this one,
    /// opened beside it by the same approval.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also: Vec<Mount>,
    /// Operator approved this pending request while a turn was active; the
    /// import starts automatically once the chat's active turn finishes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub approved_pending_turn: bool,
}
impl Project {
    pub(crate) fn needs_approval(&self) -> bool {
        self.pending || self.grant.is_none()
    }
    /// True when every approved mount is read-only.
    pub(crate) fn is_read_only(&self) -> bool {
        if self.mounts.is_empty() {
            self.read_only
        } else {
            self.mounts.iter().all(|m| m.read_only)
        }
    }
    /// Approved named mount folders marked read-only (for mixed-mount chats).
    pub(crate) fn read_only_mounts(&self) -> Vec<String> {
        if !self.named {
            return Vec::new();
        }
        self.mounts
            .iter()
            .filter(|m| m.read_only)
            .map(|m| m.name.clone())
            .collect()
    }
    /// Every folder this request opens, as (name, path): its own, then `also`.
    fn folders(&self) -> impl Iterator<Item = (&str, &str)> {
        std::iter::once((self.name.as_str(), self.path.as_str()))
            .chain(self.also.iter().map(|m| (m.name.as_str(), m.path.as_str())))
    }
    pub fn approved(&self) -> Option<Self> {
        self.grant.as_ref()?;
        let mut inherited = self.clone();
        inherited.pending = false;
        inherited.approved_pending_turn = false;
        inherited.error = None;
        inherited.message_index = None;
        inherited.previous = None;
        inherited.origin = None;
        inherited.also.clear();
        if let Some(mount) = inherited.mounts.last() {
            inherited.path = mount.path.clone();
            inherited.name = mount.name.clone();
            inherited.read_only = mount.read_only;
        }
        for mount in &mut inherited.mounts {
            mount.message_index = None;
        }
        Some(inherited)
    }
}
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('.')
        && !skip(name, false)
        && name.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
}
fn root() -> io::Result<PathBuf> {
    crate::config::state("projects").map_err(io::Error::other)
}
/// Time-ordered and unique within this process.
fn nonce() -> String {
    format!("p-{:x}", crate::ids::stamp())
}
/// Who is asking for a folder. Only the operator may learn whether a host path
/// exists, so only an operator's `/open` probes it.
#[derive(Clone, Copy)]
pub enum Requester<'a> {
    /// `/open`, typed or posted by the authenticated operator: a mistyped or
    /// missing folder fails at once instead of waiting for approval.
    Operator,
    /// `control_project_request` (worker) or `control.project.request` (MCP).
    /// Never probed. `run` is the requesting turn, if any.
    Agent { run: Option<&'a str> },
}
pub fn request(state: &mut State, id: &str, path: &str, requester: Requester<'_>) -> Result<Value, &'static str> {
    request_named(state, id, path, None, requester)
}

/// Check sources on the external chat bridge before it files a batch.
pub(crate) fn valid_source(path: &str) -> bool {
    absolute_folder(path) || repositories::Repository::parse(path).is_ok_and(|source| source.is_some())
}

fn absolute_folder(path: &str) -> bool {
    path.len() <= 4096 && Path::new(path).is_absolute() && !path.contains(['\n', '\r', '\0', ','])
}

pub fn request_named(
    state: &mut State,
    id: &str,
    path: &str,
    name: Option<&str>,
    requester: Requester<'_>,
) -> Result<Value, &'static str> {
    request_with_access(state, id, path, name, false, requester)
}

pub fn request_with_access(
    state: &mut State,
    id: &str,
    path: &str,
    name: Option<&str>,
    read_only: bool,
    requester: Requester<'_>,
) -> Result<Value, &'static str> {
    let path = path.trim();
    let repository = repositories::Repository::parse(path)?;
    if repository.is_none() && !absolute_folder(path) {
        return Err("Use /open followed by an absolute path on the Control node.");
    }
    let chat = state.chats.iter().find(|c| c.id == id).ok_or("Chat not found.")?;
    crate::identity::authorize(&chat.actor, Action::Task)?;
    let mut folder = if let Some(repository) = repository {
        let name = name.filter(|s| !s.is_empty()).unwrap_or_else(|| repository.name());
        if !valid_name(name) {
            return Err("Choose a simple workspace name with /open --as NAME SOURCE.");
        }
        Mount {
            name: name.into(),
            path: path.into(),
            message_index: None,
            read_only,
        }
    } else {
        folder(path, name, requester)?
    };
    folder.read_only = read_only;
    file(state, id, vec![folder], requester)
}
/// One folder of a request, checked alone: an absolute path (probed only for
/// the operator) and its workspace name.
fn folder(path: &str, name: Option<&str>, requester: Requester<'_>) -> Result<Mount, &'static str> {
    let path = path.trim();
    if !absolute_folder(path) {
        return Err("Use /open followed by an absolute path on the Control node.");
    }
    if matches!(requester, Requester::Operator) {
        match fs::metadata(path) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => return Err("That path is not a folder. Use /open followed by a folder's absolute path."),
            Err(_) => {
                return Err("No readable folder at that path on this node. Check it and use /open /absolute/path.");
            }
        }
    }
    let name = name
        .filter(|s| !s.is_empty())
        .or_else(|| Path::new(path).file_name().and_then(|s| s.to_str()))
        .ok_or("Choose a named project folder.")?;
    if !valid_name(name) {
        return Err(
            "Folder names must use letters, numbers, dots, dashes or underscores, without a leading dot. Use /open --as NAME /absolute/path.",
        );
    }
    Ok(Mount {
        name: name.into(),
        path: path.into(),
        message_index: None,
        read_only: false,
    })
}
/// The operator's `/open` with several folders: each path is checked alone and
/// reported on its own line. When all pass they become one request, reviewed and
/// trusted once; each opens at its own `/workspace/NAME`. Returns the reply
/// lines and whether a request was made.
pub fn request_list(state: &mut State, id: &str, paths: &[String]) -> Result<(String, bool), &'static str> {
    let chat = state.chats.iter().find(|c| c.id == id).ok_or("Chat not found.")?;
    crate::identity::authorize(&chat.actor, Action::Task)?;
    let open = chat
        .project
        .as_ref()
        .map(|p| p.mounts.iter().map(|m| m.name.clone()).collect::<Vec<_>>())
        .unwrap_or_default();
    let mut folders: Vec<Mount> = Vec::new();
    let mut lines = Vec::new();
    for path in paths {
        let checked = folder(path, None, Requester::Operator).and_then(|folder| {
            if open.contains(&folder.name) || folders.iter().any(|f| f.name == folder.name) {
                Err("That workspace name is already used; open this one alone with /open --as NAME /absolute/path.")
            } else if open.len() + folders.len() >= 16 {
                Err("A chat holds at most 16 open folders.")
            } else {
                Ok(folder)
            }
        });
        lines.push(match checked {
            Ok(folder) => {
                let line = format!("- {} → /workspace/{}", folder.path, folder.name);
                folders.push(folder);
                line
            }
            Err(error) => format!("- {}: {error}", path.trim()),
        });
    }
    // All or nothing: a later `/open` replaces the pending request, so a partial one
    // would be lost when the refused paths are sent again.
    let made = folders.len() == paths.len();
    if made {
        file(state, id, folders, Requester::Operator)?;
    }
    Ok((lines.join("\n"), made))
}
/// Replaces the chat's pending request with `folders` (at least one): the
/// first is the request's own path and name, the rest open with it.
fn file(state: &mut State, id: &str, folders: Vec<Mount>, requester: Requester<'_>) -> Result<Value, &'static str> {
    let chat = state.chats.iter().find(|c| c.id == id).ok_or("Chat not found.")?;
    let message_index = chat.messages.len().checked_sub(1);
    let mut folders = folders.into_iter();
    let first = folders
        .next()
        .ok_or("Use /open followed by an absolute path on the Control node.")?;
    let also = folders
        .map(|folder| Mount {
            message_index,
            ..folder
        })
        .collect::<Vec<_>>();
    let mut mounts = chat.project.as_ref().map(|p| p.mounts.clone()).unwrap_or_default();
    if let Some(previous) = chat
        .project
        .as_ref()
        .filter(|p| p.grant.is_some() && !p.named && p.mounts.is_empty())
    {
        let name = Path::new(&previous.path)
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| valid_name(s))
            .unwrap_or("project");
        mounts.push(Mount {
            name: name.into(),
            path: previous.path.clone(),
            message_index: previous.message_index,
            read_only: previous.read_only,
        });
    }
    if mounts.len() + also.len() >= 16 {
        return Err("This chat already has 16 open folders.");
    }
    let title = Path::new(&first.path)
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let title = repositories::Repository::parse(&first.path)
        .ok()
        .flatten()
        .map_or(title, |repository| repository.name().to_owned());
    let project = Project {
        request: nonce(),
        path: first.path,
        message_index,
        pending: true,
        name: first.name,
        grant: chat.project.as_ref().and_then(|p| p.grant.clone()),
        head: chat.project.as_ref().and_then(|p| p.head.clone()),
        mounts,
        named: chat.project.as_ref().is_some_and(|p| p.named),
        read_only: first.read_only,
        // A replaced request restores what preceded it, not itself.
        previous: chat.project.as_ref().and_then(|p| {
            if p.needs_approval() {
                p.previous.clone()
            } else {
                Some(Box::new(p.clone()))
            }
        }),
        origin: match requester {
            Requester::Agent { run } => run.map(str::to_owned),
            Requester::Operator => None,
        },
        also,
        ..Project::default()
    };
    let mut result = json!({"approval_required":true,"request":project.request,"path":project.path,"mount":format!("/workspace/{}",project.name),"url":format!("/dm/{id}/project")});
    if project.read_only {
        result["read_only"] = json!(true);
    }
    let chat = state.chats.iter_mut().find(|c| c.id == id).unwrap();
    if chat.messages.is_empty() {
        chat.title = title;
    }
    chat.project = Some(project);
    chat.revision = chat.revision.saturating_add(1);
    Ok(result)
}
/// The folders of an operator's `/open`. Commas or new lines separate paths,
/// and each item is one path, spaces included. On one line without commas, a
/// space separates paths only before the next path's `/` or `~`, so a path with
/// spaces still opens alone; quote a path ('…' or "…") whose name has a space
/// before a `/`. `~` and `~/…` name the Control node user's home.
pub fn paths(tail: &str, home: Option<&str>) -> Vec<String> {
    if let Some(name) = tail.trim().strip_prefix("--new ") {
        return vec![format!("new:{}", name.trim())];
    }
    let unquote = |item: &str| {
        let item = item.trim();
        ['"', '\'']
            .into_iter()
            .find_map(|quote| item.strip_prefix(quote)?.strip_suffix(quote))
            .unwrap_or(item)
            .to_owned()
    };
    let items = if tail.contains(['\n', ',']) {
        tail.split(['\n', ',']).map(unquote).collect::<Vec<_>>()
    } else {
        let mut items = Vec::new();
        let mut current = String::new();
        let mut chars = tail.trim().chars().peekable();
        while let Some(c) = chars.next() {
            if matches!(c, '"' | '\'') && current.trim().is_empty() {
                items.push(chars.by_ref().take_while(|&next| next != c).collect::<String>());
                current.clear();
            } else if c.is_whitespace() && chars.peek().is_some_and(|next| matches!(next, '/' | '~' | '"' | '\'')) {
                items.push(std::mem::take(&mut current));
            } else {
                current.push(c);
            }
        }
        items.push(current);
        items.into_iter().map(|item| item.trim().to_owned()).collect()
    };
    items
        .into_iter()
        .filter(|item| !item.is_empty())
        .map(|item| match (item.as_str(), home) {
            ("~", Some(home)) => home.to_owned(),
            (_, Some(home)) if item.starts_with("~/") => format!("{}/{}", home.trim_end_matches('/'), &item[2..]),
            _ => item,
        })
        .collect()
}
pub fn definition(worker: bool) -> Value {
    json!({
        "name": "control_project_request",
        "description": concat!(
            "Request an isolated project at /workspace/name. Path accepts an absolute folder on this node, ",
            "https://github.com/OWNER/REPO for a public checkout, github:OWNER/REPO for a vault-bound checkout, ",
            "or new:NAME to initialize a local Git repository. The operator confirms in Control. Supply name to ",
            "resolve duplicate workspace names. Set read_only=true for reference or bundle folders that skip ",
            "per-turn checkpointing and preview publication."
        ),
        "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false},
        "inputSchema": {
            "type": "object",
            "properties": {
                "id": {"type": "string"},
                "path": {"type": "string", "maxLength": 4096},
                "name": {"type": "string", "maxLength": 128},
                "read_only": {"type": "boolean"}
            },
            "required": if worker {json!(["path"])}else{json!(["id","path"])},
            "additionalProperties": false
        }
    })
}
pub fn panel(chats: &[Part<crate::chat::Session>], id: &str) -> String {
    Panel::of(chats, id).map_or_else(String::new, |panel| panel.render())
}
/// What a chat's folder panel shows, copied out of state so it can render
/// after the state lock is released.
pub(crate) struct Panel {
    chat: String,
    folder: Option<Folder>,
    /// The approved import of this request that is still copying.
    running: Option<Importing>,
}
/// The folder request a panel shows.
struct Folder {
    request: String,
    path: String,
    name: String,
    error: Option<String>,
    approved: bool,
    deferred: bool,
    read_only: bool,
    /// Every folder a pending `/open` list opens, as (name, path), when it
    /// names more than one.
    list: Vec<(String, String)>,
    /// An approved folder's worktree.
    workspace: Option<String>,
}
impl Panel {
    pub(crate) fn of(chats: &[Part<crate::chat::Session>], id: &str) -> Option<Self> {
        let chat = chats.iter().find(|c| c.id == id)?;
        let project = chat.project.as_ref();
        Some(Self {
            chat: id.to_owned(),
            running: project
                .filter(|p| p.needs_approval())
                .and_then(|p| importing(id).filter(|import| import.request == p.request)),
            folder: project.map(|project| Folder {
                request: project.request.clone(),
                path: project.path.clone(),
                name: project.name.clone(),
                error: project.error.clone(),
                approved: !project.needs_approval(),
                deferred: project.needs_approval() && project.approved_pending_turn,
                read_only: if project.needs_approval() {
                    project.read_only
                } else {
                    project.is_read_only()
                },
                list: if project.also.is_empty() {
                    Vec::new()
                } else {
                    project
                        .folders()
                        .map(|(name, path)| (name.to_owned(), path.to_owned()))
                        .collect()
                },
                workspace: project
                    .head
                    .as_deref()
                    .filter(|_| !project.needs_approval())
                    .and_then(|id| crate::runtime::workspace(id).ok())
                    .map(|workspace| workspace.display().to_string()),
            }),
        })
    }
    pub(crate) fn render(&self) -> String {
        let id = &self.chat;
        let approved = self.folder.as_ref().is_some_and(|p| p.approved);
        let deferred = self.folder.as_ref().is_some_and(|p| p.deferred);
        let running = self.running.as_ref();
        let repository = self
            .folder
            .as_ref()
            .and_then(|project| repositories::Repository::parse(&project.path).ok().flatten());
        let mut html = format!(
            "<details class='project-picker' data-transcript-key='project-{}-{}'{}><summary>{}</summary>",
            self.folder.as_ref().map(|p| p.request.as_str()).unwrap_or("new"),
            if approved {
                "approved"
            } else if running.is_some() {
                "importing"
            } else if deferred {
                "deferred"
            } else {
                "pending"
            },
            if self.folder.as_ref().is_some_and(|p| !p.approved) {
                " open"
            } else {
                ""
            },
            match (repository.is_some(), approved, running.is_some(), deferred) {
                (true, true, _, _) => "Repository opened",
                (true, false, true, _) => "Preparing repository…",
                (true, false, false, true) => "Repository approved",
                (true, false, false, false) => "Open repository",
                (false, true, _, _) => "Folder opened",
                (false, false, true, _) => "Importing folder…",
                (false, false, false, true) => "Folder approved",
                (false, false, false, false) => "Open folder",
            }
        );
        if let Some(project) = &self.folder {
            html.push_str(&format!("<p><code>{}</code></p>", crate::escape(&project.path)));
            if let Some(import) = &running
                && repository.is_some()
            {
                html.push_str(&format!(
                    "<p role='status'>Preparing <code>/workspace/{}</code> · {} s</p>",
                    crate::escape(&project.name),
                    import.elapsed.as_secs()
                ));
            } else if let Some(import) = &running {
                // An earlier attempt's error gives way to this attempt's outcome.
                html.push_str(&format!("<p role='status'>Approved · copying into <code>/workspace/{}</code> · {} {} copied · {} s</p><p class='muted'>The folder opens in this chat when the copy finishes. You can return to the chat; the import continues.</p>",
                    crate::escape(&project.name), import.entries, if import.entries == 1 {"entry"} else {"entries"}, import.elapsed.as_secs()));
            } else if project.deferred {
                if !project.list.is_empty() {
                    html.push_str(&render_folder_list(&project.list));
                }
                let detail = if project.list.is_empty() {
                    format!(
                        "Control will copy into <code>/workspace/{}</code> when the active turn finishes.",
                        crate::escape(&project.name)
                    )
                } else {
                    "Control will copy these folders into the worktree when the active turn finishes.".to_owned()
                };
                html.push_str(&format!(
                    "<p role='status'>Approved · mounting after current turn</p><p class='muted'>{detail}</p><form class='decision-form' method='post' action='/dm/{id}/project' target='_top'><input type='hidden' name='request' value='{}'><button class='secondary' name='dismiss' value='yes'>Dismiss</button><p role='alert' hidden></p></form>",
                    crate::escape(&project.request),
                ));
            } else if let Some(error) = &project.error {
                html.push_str(&format!("<p role='alert'>{}</p>", crate::escape(error)));
            }
            if running.is_some() || project.deferred {
            } else if project.approved {
                html.push_str(if project.read_only {
                    "<p class='muted'>Read-only mount: per-turn checkpointing and preview publication are skipped.</p>"
                } else if repository.is_some() {
                    "<p class='muted'>Changes stay in this chat’s worktree.</p>"
                } else {
                    "<p class='muted'>Changes stay in this chat’s worktree. The original folder is unchanged.</p>"
                });
                if let Some(workspace) = &project.workspace {
                    html.push_str(&format!("<p><code>{}</code></p>", crate::escape(workspace)));
                }
            } else if project.list.is_empty() {
                let (description, label) = match repository {
                    Some(repositories::Repository::Github { private: false, .. }) => (
                        "Allow Control to download this public GitHub repository and trust its code for this chat and local previews?",
                        "Trust repository and check out",
                    ),
                    Some(repositories::Repository::Github { private: true, .. }) => (
                        "Allow Control to use the vault credential bound to this GitHub repository and trust its code for this chat and local previews?",
                        "Trust repository and check out",
                    ),
                    Some(repositories::Repository::New(_)) => (
                        "Create a local Git repository in this chat’s isolated worktree?",
                        "Create local repository",
                    ),
                    None => (
                        "Trust this folder’s code for this chat and allow local previews? Control will copy its files into an isolated worktree. Credentials, generated directories and symlinks are excluded. The original folder stays unchanged.",
                        "Trust folder and open",
                    ),
                };
                let name = crate::escape(&project.name);
                let request = crate::escape(&project.request);
                let path = crate::escape(&project.path);
                let (field, change) = if repository.is_some() {
                    (
                        format!("<input type='hidden' name='path' value='{path}'>"),
                        "Change name",
                    )
                } else {
                    (
                        format!("<label>Folder on this node<input name='path' value='{path}' required></label>"),
                        "Change folder",
                    )
                };
                let read_only = if project.read_only { " (read-only)" } else { "" };
                html.push_str(&format!("<p>Open as <code>/workspace/{name}</code>{read_only}</p><form class='decision-form' method='post' action='/dm/{id}/project' target='_top'><input type='hidden' name='request' value='{request}'><p>{description}</p><button class='primary' name='approve' value='yes'>{label}</button><button class='secondary' name='dismiss' value='yes'>Dismiss</button><p role='alert' hidden></p></form><form method='post' action='/dm/{id}/project' target='_top'>{field}<label>Workspace name<input name='name' value='{name}' required></label><button>{change}</button></form>"));
            } else {
                // A list from one `/open`: one decision for all; changing it is a new /open.
                let list = render_folder_list(&project.list);
                html.push_str(&format!("{list}<form class='decision-form' method='post' action='/dm/{id}/project' target='_top'><input type='hidden' name='request' value='{}'><p>Trust these {} folders’ code for this chat and allow local previews? Control will copy their files into an isolated worktree. Credentials, generated directories and symlinks are excluded. The original folders stay unchanged.</p><button class='primary' name='approve' value='yes'>Trust folders and open</button><button class='secondary' name='dismiss' value='yes'>Dismiss</button><p role='alert' hidden></p></form><p class='muted'>To change the list, dismiss it and use /open again.</p>",crate::escape(&project.request),project.list.len()));
            }
        } else {
            html.push_str(&format!("<form method='post' action='/dm/{id}/project' target='_top'><label>Local folder or repository<input name='path' aria-describedby='project-source-help' required></label><p id='project-source-help' class='muted'>Use an absolute path, a GitHub URL, github:OWNER/REPO, or new:NAME.</p><button>Continue</button></form>"));
        }
        html.push_str("</details>");
        html
    }
}
fn render_folder_list(list: &[(String, String)]) -> String {
    let rows = list
        .iter()
        .map(|(name, path)| {
            format!(
                "<li><code>{}</code> → <code>/workspace/{}</code></li>",
                crate::escape(path),
                crate::escape(name)
            )
        })
        .collect::<String>();
    format!("<ul class='project-folders'>{rows}</ul>")
}
/// The reply an `/open` command shows once its request is dismissed.
pub(crate) const DISMISSED: &str = "Folder request dismissed.";
/// The operator rejects the displayed request. The chat's project returns to
/// what it was before the request, with any checkpoint agents have made since,
/// so approved folders keep working. `Ok(None)` when that request is no longer
/// pending (dismissed, replaced or approved): nothing changes, so a stale page
/// cannot dismiss a newer request. An approved request that is still importing
/// cannot be dismissed; the copy is not cancellable and attaches when done.
/// Like port and bot decisions, the dismissal is noted in the chat and resumes
/// the requesting agent's finished turn. Callers checkpoint, then wake on
/// `Resumed`.
pub fn dismiss(state: &mut State, id: &str, request: &str) -> Result<Option<crate::approvals::Outcome>, &'static str> {
    use crate::application::approval_resume::{self, FOLDER_DECISIONS};
    let chat = state.chats.iter().find(|c| c.id == id).ok_or("Chat not found.")?;
    crate::identity::authorize(&chat.actor, Action::Task)?;
    let Some(pending) = chat
        .project
        .clone()
        .filter(|p| p.request == request && p.needs_approval())
    else {
        return Ok(None);
    };
    if importing(id).is_some_and(|import| import.request == request) {
        return Err("This folder is already approved and importing; it opens when the copy finishes.");
    }
    let restored = match pending.previous.clone() {
        Some(mut previous) => {
            previous.head = pending.head.clone();
            Some(*previous)
        }
        // Requests saved before predecessors were recorded keep their folders.
        None => pending.grant.is_some().then(|| {
            let mut kept = Project {
                request: nonce(),
                pending: false,
                approved_pending_turn: false,
                error: None,
                previous: None,
                origin: None,
                also: Vec::new(),
                ..pending.clone()
            };
            if let Some(mount) = kept.mounts.last() {
                (kept.path, kept.name, kept.message_index, kept.read_only) = (
                    mount.path.clone(),
                    mount.name.clone(),
                    mount.message_index,
                    mount.read_only,
                );
            }
            kept
        }),
    };
    let chat = state.chats.iter_mut().find(|c| c.id == id).unwrap();
    chat.project = restored;
    if let Some(message) = pending
        .message_index
        .and_then(|index| chat.messages.get_mut(index))
        .filter(|m| {
            m.run_id.is_none()
                && control_context::commands::tail(m.text.trim(), control_context::commands::Kind::Open).is_some()
        })
    {
        message.reply = DISMISSED.into();
    }
    chat.revision = chat.revision.saturating_add(1);
    let lines = format!(
        "{} ({}): dismissed by the operator; it is not mounted.",
        pending.path, pending.request
    );
    let origins = pending.origin.iter().map(String::as_str).collect::<Vec<_>>();
    let task = state
        .runtime
        .runs
        .iter()
        .find(|run| pending.origin.as_deref() == Some(run.id().as_str()))
        .map(|run| (*run.objective).clone())
        .unwrap_or_default();
    let outcome = crate::approvals::resume(
        state,
        crate::approvals::Decisions {
            chat: id,
            origins: &origins,
            heading: FOLDER_DECISIONS,
            lines: &lines,
            instruction: "Continue the original task without that folder; request it again only if it is still needed.",
            task: &task,
            kind: crate::runtime::RunKind::FolderDecision,
            source: "folder-decision",
            grants: Vec::new(),
        },
    );
    // A busy chat cannot resume now. A request has no receipt to retry later,
    // so the decision is only noted; the agent reads it on its next turn.
    Ok(Some(if outcome == crate::approvals::Outcome::Wait {
        let runtime = &mut *state.runtime;
        approval_resume::record(
            approval_resume::Edit {
                runs: &mut runtime.runs,
                notice: &mut runtime.notice,
                chats: &mut state.chats,
            },
            id,
            None,
            format!("{FOLDER_DECISIONS}\n{lines}"),
        )
    } else {
        outcome
    }))
}
pub fn message_index(chat: &crate::chat::Session) -> Option<usize> {
    let project = chat.project.as_ref()?;
    project
        .message_index
        .filter(|index| *index < chat.messages.len())
        .or_else(|| {
            chat.messages.iter().rposition(|m| {
                m.text
                    .trim()
                    .strip_prefix("/open")
                    .is_some_and(|p| p.trim() == project.path)
            })
        })
        .or_else(|| chat.messages.len().checked_sub(1))
}
fn git(args: &[&std::ffi::OsStr]) -> io::Result<()> {
    git_output(args, &[]).map(drop).map_err(|_| io::Error::other("Could not prepare an isolated Git worktree; check that Git is installed and this is a readable checkout with a commit."))
}
/// Host Git with no system/global config, hooks, fsmonitor, prompts,
/// credential helpers or auto maintenance. Returns stdout; stderr is discarded.
/// A commit otherwise detaches `git maintenance run --auto`, which creates and
/// removes `objects/maintenance.lock` after Git returns, while the import
/// still walks, syncs and moves that repository (ENOENT, failed approvals).
pub(crate) fn git_output(args: &[&std::ffi::OsStr], envs: &[(&str, &std::ffi::OsStr)]) -> io::Result<Vec<u8>> {
    let output = git_command().envs(envs.iter().copied()).args(args).output()?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(io::Error::other("Git command failed"))
    }
}

fn git_command() -> Command {
    let mut command = Command::new("git");
    command
        .env_clear()
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "credential.helper=",
            "-c",
            "protocol.file.allow=always",
            "-c",
            "maintenance.auto=false",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(path) = std::env::var_os("PATH") {
        command.env("PATH", path);
    }
    command
}
/// Names project import never copies. Tool package admission rejects them.
pub(crate) fn excluded_name(name: &str) -> bool {
    skip(name, false)
}
fn skip(name: &str, metadata: bool) -> bool {
    (name.starts_with(".control-") && !(metadata && name == ".control-git"))
        || (!metadata && name == ".git")
        || crate::backend::private_name(name)
        || matches!(
            name,
            ".env"
                | "discord.env"
                | "auth.json"
                | ".agents"
                | ".control"
                | ".nix"
                | ".cache"
                | ".claude"
                | ".codex"
                | ".gemini"
                | ".grok"
                | ".ssh"
                | ".aws"
                | ".config"
                | ".secrets"
                | ".direnv"
                | "credentials.json"
                | ".credentials.json"
                | ".git-credentials"
                | ".netrc"
                | "id_rsa"
                | "id_ed25519"
                | "target"
                | "node_modules"
                | "dist"
                | ".venv"
                | "result"
                | "_build"
                | "deps"
                | ".elixir_ls"
                | ".next"
                | ".nuxt"
                | ".turbo"
                | "dist-newstyle"
                | "__pycache__"
                | ".pytest_cache"
                | ".mypy_cache"
        )
        || name.starts_with(".env.")
}
/// Imports and published checkpoints must be durable before being referenced.
pub(crate) fn copy_tree(source: &Path, destination: &Path, metadata: bool) -> io::Result<()> {
    copy_tree_with(source, destination, metadata, Durability::Checkpoint, &[])
}
/// Checkpoint copy excluding top-level read-only mount directories (restored
/// from the immutable baseline instead of the agent workspace).
pub(crate) fn copy_tree_excluding(
    source: &Path,
    destination: &Path,
    metadata: bool,
    exclude_top_level: &[String],
) -> io::Result<()> {
    copy_tree_with(source, destination, metadata, Durability::Checkpoint, exclude_top_level)
}
/// A disposable attempt view of an already durable source; no per-file sync.
pub(crate) fn copy_working(source: &Path, destination: &Path) -> io::Result<()> {
    copy_tree_with(source, destination, false, Durability::WorkingCopy, &[])
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Durability {
    WorkingCopy,
    Checkpoint,
}
/// Descriptor-relative no-follow reads prevent a source path from redirecting a
/// copy into another host directory. Preserve executable bits, never hardlinks.
fn copy_tree_with(
    source: &Path,
    destination: &Path,
    metadata: bool,
    durability: Durability,
    exclude_top_level: &[String],
) -> io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    fn walk(
        source: &fs::File,
        destination: &Path,
        metadata: bool,
        depth: usize,
        git_metadata: bool,
        durability: Durability,
        exclude_top_level: &[String],
    ) -> io::Result<()> {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
        if depth > 64 {
            return Err(io::Error::other("Project directory depth exceeds 64"));
        }
        fs::DirBuilder::new().mode(0o700).create(destination)?;
        let mut names = crate::artifacts::directory_names(source, None)?;
        names.sort();
        // Process regular files before recursing into subdirectories so the
        // per-directory clone fd is closed before descending, and store only
        // subdirectory names (never open handles) so peak open fds stay O(depth).
        #[cfg(target_os = "macos")]
        let mut destination_fd: Option<fs::File> = None;
        let mut subdirs: Vec<(std::ffi::OsString, bool)> = Vec::new();
        for name in names {
            if name == "." || name == ".." {
                continue;
            }
            let label = name
                .to_str()
                .ok_or_else(|| io::Error::other("Project filenames must be UTF-8"))?;
            if !git_metadata && skip(label, metadata) {
                continue;
            }
            if depth == 0 && exclude_top_level.iter().any(|ignored| ignored == label) {
                continue;
            }
            copied_entry()?;
            let mut input = match crate::artifacts::diff_open_child(source, &name) {
                Ok(input) => input,
                // openat is relative to the pinned parent and never follows links.
                // Both dangling and directory links return ELOOP on supported hosts.
                Err(error) if error.raw_os_error() == Some(libc::ELOOP) => continue,
                Err(error) => {
                    return Err(io::Error::other(format!(
                        "Project entry {label} is unreadable ({})",
                        error.kind()
                    )));
                }
            };
            let info = input.metadata()?;
            let target = destination.join(&name);
            if info.is_dir() {
                drop(input);
                let child_git = git_metadata || matches!(label, ".git" | ".control-git");
                subdirs.push((name, child_git));
            } else if info.is_file() {
                #[cfg(target_os = "macos")]
                {
                    use std::os::fd::AsRawFd;
                    use std::os::unix::ffi::OsStrExt;
                    let dir_fd = match &destination_fd {
                        Some(fd) => fd,
                        None => destination_fd.insert(fs::File::open(destination)?),
                    };
                    let name = std::ffi::CString::new(name.as_bytes())
                        .map_err(|_| io::Error::other("Invalid project filename"))?;
                    // APFS copy-on-write keeps project turns cheap without sharing
                    // writable inodes or following source paths a second time.
                    if unsafe { libc::fclonefileat(input.as_raw_fd(), dir_fd.as_raw_fd(), name.as_ptr(), 0) } == 0 {
                        let desired = 0o600 | (info.permissions().mode() & 0o111);
                        if (info.permissions().mode() & 0o7777) != desired {
                            fs::set_permissions(&target, fs::Permissions::from_mode(desired))?;
                        }
                        // CoW clones share existing extents; directory fsync plus
                        // the final checkpoint `sync_all` (`F_FULLFSYNC`) makes the
                        // cloned tree durable without per-file metadata flushes.
                        continue;
                    }
                    if target.try_exists()? {
                        return Err(io::Error::other(
                            "A project clone failed after creating its destination",
                        ));
                    }
                }
                let mut output = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600 | (info.permissions().mode() & 0o111))
                    .open(target)?;
                #[cfg(target_os = "linux")]
                let cloned = {
                    use std::os::fd::AsRawFd;
                    // FICLONE: instant CoW reflink on btrfs/XFS/bcachefs; falls back to copy on ext4.
                    const FICLONE: libc::Ioctl = 0x4004_9409 as libc::Ioctl;
                    unsafe { libc::ioctl(output.as_raw_fd(), FICLONE, input.as_raw_fd()) == 0 }
                };
                #[cfg(not(target_os = "linux"))]
                let cloned = false;
                if !cloned {
                    let copied = io::copy(&mut (&mut input).take(info.len() + 1), &mut output)?;
                    if copied != info.len() {
                        return Err(io::Error::other(
                            "Project files changed while being copied; retry after saving the folder",
                        ));
                    }
                }
                if durability == Durability::Checkpoint {
                    crate::artifacts::fsync_file(&output)?;
                }
            } else {
                return Err(io::Error::other(
                    "Project contains a socket, device or other special file",
                ));
            }
        }
        #[cfg(target_os = "macos")]
        drop(destination_fd);
        for (name, child_git) in subdirs {
            let label = name.to_str().unwrap_or_default();
            let input = match crate::artifacts::diff_open_child(source, &name) {
                Ok(input) => input,
                Err(error) if error.raw_os_error() == Some(libc::ELOOP) => continue,
                Err(error) => {
                    return Err(io::Error::other(format!(
                        "Project entry {label} is unreadable ({})",
                        error.kind()
                    )));
                }
            };
            if !input.metadata()?.is_dir() {
                return Err(io::Error::other(
                    "Project files changed while being copied; retry after saving the folder",
                ));
            }
            walk(
                &input,
                &destination.join(&name),
                metadata,
                depth + 1,
                child_git,
                durability,
                &[],
            )?;
            drop(input);
        }
        if durability == Durability::Checkpoint {
            crate::artifacts::fsync_file(&fs::File::open(destination)?)?;
        }
        Ok(())
    }
    let source = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(source)?;
    walk(&source, destination, metadata, 0, false, durability, exclude_top_level)?;
    // Copied entries and every directory were fsynced on the way (while APFS
    // CoW clones share existing extents); one full flush of the drive's cache
    // makes the checkpoint durable (`sync_all` is F_FULLFSYNC on Apple).
    match durability {
        Durability::Checkpoint => fs::File::open(destination)?.sync_all(),
        Durability::WorkingCopy => Ok(()),
    }
}
/// Operator-chosen host folders must not be the home directory, the
/// filesystem root, or Control's own configuration or state.
pub(crate) fn check_source(source: &Path) -> io::Result<PathBuf> {
    let source = source.canonicalize()?;
    if source == Path::new("/") || std::env::var_os("HOME").is_some_and(|home| source == Path::new(&home)) {
        return Err(io::Error::other(
            "Choose a project folder, not the home directory or filesystem root",
        ));
    }
    for private in [
        crate::config::directory().map_err(io::Error::other)?,
        crate::config::state_directory().map_err(io::Error::other)?,
    ] {
        if let Ok(private) = private.canonicalize()
            && (source.starts_with(&private) || private.starts_with(&source))
        {
            return Err(io::Error::other(
                "Control configuration and state cannot be opened as a project",
            ));
        }
    }
    Ok(source)
}
fn seed(source: &Path, destination: &Path) -> io::Result<()> {
    let source = check_source(source)?;
    // Start with the current files, including uncommitted edits. Reading is an
    // explicit operator action, and no source Git metadata is ever mounted.
    copy_tree(&source, destination, false)?;
    let metadata = destination.parent().unwrap().join("repository.git");
    let git_source = source.join(".git");
    if fs::symlink_metadata(&git_source).is_ok_and(|meta| !meta.file_type().is_symlink()) {
        git(&[
            "clone".as_ref(),
            "--bare".as_ref(),
            "--no-hardlinks".as_ref(),
            "--dissociate".as_ref(),
            source.as_os_str(),
            metadata.as_os_str(),
        ])?;
        // An empty worktree gives portable, private Git metadata. Overlay the
        // current files after checkout, so dirty edits/deletions are preserved.
        let tree = destination.parent().unwrap().join("checkout");
        git(&[
            "--git-dir".as_ref(),
            metadata.as_os_str(),
            "worktree".as_ref(),
            "add".as_ref(),
            "--relative-paths".as_ref(),
            "--detach".as_ref(),
            tree.as_os_str(),
            "HEAD".as_ref(),
        ])?;
        let worktree_metadata = tree.join(".git");
        git(&[
            "--git-dir".as_ref(),
            metadata.as_os_str(),
            "config".as_ref(),
            "--remove-section".as_ref(),
            "remote.origin".as_ref(),
        ])?;
        for entry in fs::read_dir(&tree)? {
            let entry = entry?;
            if entry.file_name() == ".git" {
                continue;
            }
            if entry.file_type()?.is_dir() {
                fs::remove_dir_all(entry.path())?;
            } else {
                fs::remove_file(entry.path())?;
            }
        }
        for entry in fs::read_dir(destination)? {
            let entry = entry?;
            fs::rename(entry.path(), tree.join(entry.file_name()))?;
        }
        fs::remove_dir(destination)?;
        fs::rename(&metadata, tree.join(".control-git"))?;
        fs::write(worktree_metadata, "gitdir: .control-git/worktrees/checkout\n")?;
        // Clones have their own config and no copied credential helpers/hooks.
        // Preserve the clone's object-format settings, with no host remote URL.
        fs::write(tree.join(".control-git/worktrees/checkout/gitdir"), "../../../.git\n")?;
        fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(tree.join(".control-git/info/exclude"))?
            .write_all(b"\n/.control-git/\n")?;
        fs::rename(tree, destination)?;
    } else {
        // Plain folders remain usable; their first baseline is a private Git repo.
        init_repository(destination, "Approved project baseline")?;
    }
    crate::artifacts::sync_tree(destination)
}

fn init_repository(destination: &Path, message: &str) -> io::Result<()> {
    git(&["init".as_ref(), "--template=".as_ref(), destination.as_os_str()])?;
    git(&["-C".as_ref(), destination.as_os_str(), "add".as_ref(), "--all".as_ref()])?;
    git(&[
        "-C".as_ref(),
        destination.as_os_str(),
        "-c".as_ref(),
        "user.name=Control".as_ref(),
        "-c".as_ref(),
        "user.email=control@localhost".as_ref(),
        "commit".as_ref(),
        "--allow-empty".as_ref(),
        "-m".as_ref(),
        message.as_ref(),
    ])
}

/// The immutable source tree (`checkpoints/<parent>` or `grants/<grant>/seed`)
/// an attempt starts from. Live diffs read this directly instead of duplicating
/// the entire project into a second `runs/<attempt>/baseline` tree.
pub(crate) fn source_dir(attempt: &crate::usage::Attempt) -> io::Result<PathBuf> {
    source_dir_in(&root()?, attempt)
}
fn source_dir_in(root: &Path, attempt: &crate::usage::Attempt) -> io::Result<PathBuf> {
    let grant = attempt
        .project
        .as_deref()
        .filter(|id| crate::chat::valid_id(id))
        .ok_or_else(|| io::Error::other("Missing project grant"))?;
    match &attempt.project_parent {
        Some(id) if crate::chat::valid_id(id) => Ok(root.join("checkpoints").join(id)),
        Some(_) => Err(io::Error::other("Invalid project checkpoint")),
        None => Ok(root.join("grants").join(grant).join("seed")),
    }
}
pub fn prepare(attempt: &crate::usage::Attempt, workspace: &Path) -> io::Result<()> {
    prepare_in(&root()?, attempt, workspace)
}
fn prepare_in(root: &Path, attempt: &crate::usage::Attempt, workspace: &Path) -> io::Result<()> {
    let source = source_dir_in(root, attempt)?;
    fs::create_dir_all(
        workspace
            .parent()
            .ok_or_else(|| io::Error::other("Missing project workspace parent"))?,
    )?;
    // The captured source is already validated, symlink-free, and durable, so
    // an APFS whole-directory clonefile gives an O(1) CoW working copy in one
    // syscall before falling back to file-by-file CoW/copy.
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt;
        // `CLONE_NOFOLLOW` from `<sys/clonefile.h>` (0x0001): never follow symlinks.
        const CLONE_NOFOLLOW: u32 = 0x0001;
        if let (Ok(src), Ok(dst)) = (
            std::ffi::CString::new(source.as_os_str().as_bytes()),
            std::ffi::CString::new(workspace.as_os_str().as_bytes()),
        ) && unsafe { libc::clonefile(src.as_ptr(), dst.as_ptr(), CLONE_NOFOLLOW) } == 0
        {
            return Ok(());
        }
    }
    copy_tree_with(&source, workspace, true, Durability::WorkingCopy, &[])
}
/// Removes an unreferenced project checkpoint directory after callers verify no
/// live chat head, active/queued run, or recovery candidate still points to it.
pub(crate) fn remove_checkpoint(id: &str) {
    if !crate::chat::valid_id(id) {
        return;
    }
    if let Ok(root) = root() {
        let path = root.join("checkpoints").join(id);
        if path.exists() {
            let _ = fs::remove_dir_all(path);
        }
    }
}
fn compose(root: &Path, project: &Project, directory: &Path) -> io::Result<()> {
    for (name, _) in project.folders() {
        if !valid_name(name) {
            return Err(io::Error::other("Invalid workspace folder name"));
        }
        if project.mounts.iter().any(|m| m.name == name) {
            return Err(io::Error::other(
                "That workspace name is already open. Change the name below and try again.",
            ));
        }
    }
    let combined = directory.join("combined");
    if let Some(grant) = &project.grant {
        if !crate::chat::valid_id(grant) {
            return Err(io::Error::other("Invalid project grant"));
        }
        let source = match &project.head {
            Some(head) if crate::chat::valid_id(head) => root.join("checkpoints").join(head),
            Some(_) => return Err(io::Error::other("Invalid project checkpoint")),
            None => root.join("grants").join(grant).join("seed"),
        };
        if project.named {
            copy_tree(&source, &combined, true)?;
        } else {
            let name = &project
                .mounts
                .first()
                .ok_or_else(|| io::Error::other("Missing existing folder identity"))?
                .name;
            if !valid_name(name) {
                return Err(io::Error::other("Invalid existing folder name"));
            }
            fs::create_dir(&combined)?;
            copy_tree(&source, &combined.join(name), true)?;
        }
    } else {
        fs::create_dir(&combined)?;
    }
    let incoming = directory.join("incoming");
    fs::create_dir(&incoming)?;
    for (index, (name, path)) in project.folders().enumerate() {
        let staged = incoming.join(if index == 0 {
            "project".to_owned()
        } else {
            format!("project-{index}")
        });
        match repositories::Repository::parse(path).map_err(io::Error::other)? {
            Some(repository) => repository.seed(&staged)?,
            None => seed(Path::new(path), &staged)?,
        }
        // Refuse collisions with scratch files as well as previously opened folders.
        if combined.join(name).try_exists()? {
            return Err(io::Error::other(
                "That name is already used in the workspace. Choose another name.",
            ));
        }
        fs::rename(staged, combined.join(name))?;
    }
    // Each input was already copied and validated. Publish without another full
    // tree copy; the grant's parent is synced before attachment below.
    fs::rename(combined, directory.join("seed"))?;
    fs::remove_dir_all(incoming)?;
    fs::File::open(directory)?.sync_all()?;
    Ok(())
}
/// Inspect `workspace` against the attempt's immutable baseline and decide
/// whether post-turn checkpointing and preview publication should run.
pub(crate) fn inspect_publish(attempt: &crate::usage::Attempt, workspace: &Path) -> io::Result<PublishPlan> {
    publish::inspect_in(&root()?, attempt, workspace)
}

/// Apply a planned project publication, persisting a new checkpoint and
/// publishing `/workspace/outputs` when present.
pub(crate) fn apply_publish(
    attempt: &mut crate::usage::Attempt,
    workspace: &Path,
    id: &str,
    plan: PublishPlan,
) -> io::Result<Option<String>> {
    publish::apply_in(&root()?, attempt, workspace, id, plan, |checkpoint, selected| {
        crate::artifacts::publish_preview(checkpoint, selected, id).map(|m| m.id)
    })
}

/// Publish the workspace, returning an advisory if a project's preview fails
/// after its authoritative checkpoint has been saved. Skips no-op turns and
/// read-only mounts cleanly.
pub fn publish(attempt: &mut crate::usage::Attempt, workspace: &Path, id: &str) -> io::Result<Option<String>> {
    if attempt.project.is_none() {
        attempt.artifact = Some(crate::artifacts::publish(workspace, id)?.id);
        return Ok(None);
    }
    publish_with(&root()?, attempt, workspace, id, |checkpoint, selected| {
        crate::artifacts::publish_preview(checkpoint, selected, id).map(|m| m.id)
    })
}
fn publish_with(
    root: &Path,
    attempt: &mut crate::usage::Attempt,
    workspace: &Path,
    id: &str,
    preview: impl FnOnce(&Path, &Path) -> io::Result<String>,
) -> io::Result<Option<String>> {
    let plan = publish::inspect_in(root, attempt, workspace)?;
    publish::apply_in(root, attempt, workspace, id, plan, preview)
}

/// Stages the checkpoint of an approval outcome under the lock, waited for
/// after it (`storage::submit` outside tests).
type Submit = fn(&mut State, crate::store::Staging) -> io::Result<crate::storage::Saving>;
/// A folder import running in the background after the operator's approval.
/// Held in memory only: a restart interrupts it, grants nothing, and the
/// approval form reappears for the unchanged request.
struct Import {
    chat: String,
    request: String,
    started: std::time::Instant,
    entries: Arc<AtomicUsize>,
}
static IMPORTS: Mutex<Vec<Import>> = Mutex::new(Vec::new());
static IMPORT_THREADS: Mutex<Vec<Task<()>>> = Mutex::new(Vec::new());
thread_local! {
    static IMPORT_PROGRESS: std::cell::RefCell<Option<Arc<AtomicUsize>>> = const { std::cell::RefCell::new(None) };
    /// When this thread's import last hinted readers about its progress.
    static IMPORT_HINTED: std::cell::Cell<Option<std::time::Instant>> = const { std::cell::Cell::new(None) };
}
/// Counts entries copied by this thread's import; stopping Control abandons it.
/// The count is in memory only, so open pages are hinted (throttled) to re-read
/// the request panel that shows it.
fn copied_entry() -> io::Result<()> {
    IMPORT_PROGRESS.with(|progress| match progress.borrow().as_ref() {
        Some(_) if crate::shutdown::requested() => {
            Err(io::Error::other("Control is stopping; folder access was not granted"))
        }
        Some(entries) => {
            entries.fetch_add(1, Ordering::Relaxed);
            IMPORT_HINTED.with(|hinted| {
                let mut last = hinted.get();
                crate::live_updates::progress(&mut last, std::time::Instant::now());
                hinted.set(last);
            });
            Ok(())
        }
        None => Ok(()),
    })
}
/// The visible state of an import that has been approved but not yet attached.
pub struct Importing {
    pub request: String,
    pub elapsed: std::time::Duration,
    pub entries: usize,
}
pub fn importing(id: &str) -> Option<Importing> {
    IMPORTS
        .lock()
        .ok()?
        .iter()
        .find(|import| import.chat == id)
        .map(|import| Importing {
            request: import.request.clone(),
            elapsed: import.started.elapsed(),
            entries: import.entries.load(Ordering::Relaxed),
        })
}
/// Remove imports a crash or restart cut short. Call at startup while holding
/// the state lock and before serving, so no live import owns these directories.
pub fn discard_interrupted_imports() -> io::Result<()> {
    discard_interrupted_in(&root()?)
}
fn discard_interrupted_in(root: &Path) -> io::Result<()> {
    let entries = match fs::read_dir(root.join("grants")) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        if entry.file_name().to_str().is_some_and(|name| name.starts_with(STAGING)) {
            fs::remove_dir_all(entry.path())?;
        }
    }
    Ok(())
}
/// Wait for approved imports during shutdown; each stops at its next entry.
pub fn join_imports() {
    let threads = IMPORT_THREADS
        .lock()
        .map(|mut threads| std::mem::take(&mut *threads))
        .unwrap_or_default();
    for thread in threads {
        let _ = thread.join();
    }
}
/// Removes the registry entry once the outcome is recorded, including on unwind.
struct Registered {
    chat: String,
    request: String,
}
impl Drop for Registered {
    fn drop(&mut self) {
        if let Ok(mut imports) = IMPORTS.lock() {
            imports.retain(|import| !(import.chat == self.chat && import.request == self.request));
        }
        // An import that ended without a checkpoint, or whose error was saved
        // while it still showed as running, must not leave pages on its progress.
        crate::live_updates::notify();
        // Wake the dispatcher so any queued turn held for this import starts now.
        crate::worker::wake();
    }
}

/// Whether `run` holds or expects the chat's current workspace/project
/// checkpoint, so mounting a new folder must wait for it to finish.
/// Fresh `Queued` turns (no prior attempts, no continuation) read `chat.project`
/// at dispatch time, so they wait for the mount rather than blocking it.
fn turn_blocks_mount(run: &crate::runtime::Run) -> bool {
    use crate::runtime::RunStatus;
    run.status.occupies_slot()
        || run.status == RunStatus::Waiting
        || (run.status == RunStatus::Queued && (!run.attempts.is_empty() || run.continuation.is_some()))
}

fn has_blocking_turn(state: &State, id: &str) -> bool {
    state
        .runtime
        .runs
        .iter()
        .any(|r| r.chat_id.as_deref() == Some(id) && turn_blocks_mount(r))
}

/// True when `run` is a fresh queued turn whose chat is mounting (or queued to
/// mount) an operator-approved folder. Holding it in the scheduler ensures it
/// launches with `/workspace/<name>` mounted instead of racing the import.
pub(crate) fn holds_queued_turn(state: &State, run: &crate::runtime::Run) -> bool {
    if run.status != crate::runtime::RunStatus::Queued || !run.attempts.is_empty() || run.continuation.is_some() {
        return false;
    }
    let Some(chat_id) = run.chat_id.as_deref() else {
        return false;
    };
    if importing(chat_id).is_some() {
        return true;
    }
    state.chats.iter().any(|c| {
        c.id == chat_id
            && c.project
                .as_ref()
                .is_some_and(|p| p.needs_approval() && p.approved_pending_turn)
    })
}

/// Starts background imports for any chats whose operator-approved folder
/// request was waiting on an active turn that has now finished.
pub(crate) fn start_deferred(shared: &Store, save: Submit) -> Vec<Start> {
    if crate::shutdown::requested() {
        return Vec::new();
    }
    let Ok(ready) = shared.read(|state| {
        state
            .chats
            .iter()
            .filter_map(|chat| {
                let project = chat.project.as_ref()?;
                if project.needs_approval()
                    && project.approved_pending_turn
                    && !has_blocking_turn(state, &chat.id)
                    && importing(&chat.id).is_none()
                {
                    Some((chat.id.clone(), project.request.clone()))
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
    }) else {
        return Vec::new();
    };
    let mut effects = Vec::new();
    for (chat_id, request) in ready {
        if let Ok(Some(job)) = start(shared, &chat_id, &request, save) {
            effects.push(job);
        }
    }
    effects
}

// Retain a candidate on unwind: a checkpoint may already reference its files.
// Ordinary rejected/failed approvals still remove their unpublished directory.
struct PendingGrant(Option<PathBuf>);
impl Drop for PendingGrant {
    fn drop(&mut self) {
        if !std::thread::panicking()
            && let Some(path) = &self.0
        {
            let _ = fs::remove_dir_all(path);
        }
    }
}
/// Called only after HTTP operator authentication, never from model tools.
/// Validates the displayed request and returns the copy as a job for the
/// caller to start. Failures, including a job that cannot start, are recorded
/// beside the request (`Project::error`). `Ok(None)` means nothing to start:
/// already accepted, or the refusal recorded; `Err` only when even the error
/// could not be saved.
fn start(shared: &Store, id: &str, request: &str, save: Submit) -> io::Result<Option<Start>> {
    let (project, entries) = match accept(shared, id, request, save) {
        Ok(Accept::Start(project, entries)) => (*project, entries),
        Ok(Accept::AlreadyAccepted | Accept::Deferred) => return Ok(None),
        Err(error) => return record(shared, id, request, error, save).map(|()| None),
    };
    let registered = Registered {
        chat: id.into(),
        request: request.into(),
    };
    let (thread_state, chat, approved) = (shared.clone(), id.to_owned(), request.to_owned());
    let (unstarted, chat_id, requested) = (shared.clone(), id.to_owned(), request.to_owned());
    let (start, task) = Start::joined(Kind::Job, Some("control-import".into()), move || {
        let _registered = registered;
        IMPORT_PROGRESS.with(|progress| *progress.borrow_mut() = Some(entries));
        let result = import(&thread_state, &chat, &approved, project, save);
        IMPORT_PROGRESS.with(|progress| *progress.borrow_mut() = None);
        if let Err(error) = result {
            let _ = record(&thread_state, &chat, &approved, error, save);
        }
    });
    if let Ok(mut threads) = IMPORT_THREADS.lock() {
        threads.retain(|thread| !thread.is_finished());
        threads.push(task);
    }
    // Unstarted, the job and with it the registry entry are dropped unrun.
    Ok(Some(start.or_else(move |_| {
        let _ = record(
            &unstarted,
            &chat_id,
            &requested,
            io::Error::other("Could not start the folder import; try again"),
            save,
        );
        crate::worker::wake();
    })))
}
/// Show an import failure beside the request it belongs to. A request that has
/// since been replaced or approved keeps its own state.
fn record(shared: &Store, id: &str, request: &str, error: io::Error, save: Submit) -> io::Result<()> {
    shared
        .staged_with(
            |state, stage| {
                let chat = state
                    .chats
                    .iter_mut()
                    .find(|c| c.id == id)
                    .ok_or_else(|| io::Error::other("Chat not found"))?;
                if !chat
                    .project
                    .as_ref()
                    .is_some_and(|p| p.request == request && p.needs_approval())
                {
                    return Err(error);
                }
                let previous = chat.clone();
                let pending = chat.project.as_mut().unwrap();
                pending.error = Some(error.to_string());
                pending.approved_pending_turn = false;
                chat.revision = chat.revision.saturating_add(1);
                if stage.save(state).is_err() {
                    *state.chats.iter_mut().find(|c| c.id == id).unwrap() = previous;
                    return Err(io::Error::other("Could not save folder error; access was not granted"));
                }
                Ok(())
            },
            save,
        )?
        .wait()?
}
enum Accept {
    /// Already importing or already approved and waiting on the active turn.
    AlreadyAccepted,
    /// Approved while a turn is active; persisted to mount after the turn finishes.
    Deferred,
    /// Ready to import immediately in the background.
    Start(Box<Project>, Arc<AtomicUsize>),
}
/// Check the displayed request and either register its immediate import or
/// persist a deferred approval when a turn is active on this chat. Approving
/// again once attached is refused: an approval is never replayed.
fn accept(shared: &Store, id: &str, request: &str, save: Submit) -> io::Result<Accept> {
    if crate::shutdown::requested() {
        return Err(io::Error::other("Control is stopping; folder access was not granted"));
    }
    shared
        .staged_with(
            |state, stage| {
                let index = state
                    .chats
                    .iter()
                    .position(|c| c.id == id)
                    .ok_or_else(|| io::Error::other("Chat not found"))?;
                let mut imports = IMPORTS
                    .lock()
                    .map_err(|_| io::Error::other("Import state unavailable"))?;
                if let Some(running) = imports.iter().find(|import| import.chat == id) {
                    return if running.request == request {
                        Ok(Accept::AlreadyAccepted)
                    } else {
                        Err(io::Error::other(
                            "Another folder is still importing into this chat; wait for it to finish",
                        ))
                    };
                }
                let project = state.chats[index]
                    .project
                    .clone()
                    .filter(|p| p.request == request && p.needs_approval())
                    .ok_or_else(|| io::Error::other("Project request changed; review the current request"))?;
                crate::identity::authorize(&state.chats[index].actor, Action::Task).map_err(io::Error::other)?;
                if has_blocking_turn(state, id) {
                    drop(imports);
                    if project.approved_pending_turn {
                        return Ok(Accept::AlreadyAccepted);
                    }
                    let previous = state.chats[index].clone();
                    let pending = state.chats[index].project.as_mut().unwrap();
                    pending.approved_pending_turn = true;
                    pending.error = None;
                    state.chats[index].revision = state.chats[index].revision.saturating_add(1);
                    if stage.save(state).is_err() {
                        state.chats[index] = previous;
                        return Err(io::Error::other(
                            "Could not save folder approval; access was not granted",
                        ));
                    }
                    crate::live_updates::notify();
                    return Ok(Accept::Deferred);
                }
                let entries = Arc::new(AtomicUsize::new(0));
                imports.push(Import {
                    chat: id.into(),
                    request: request.into(),
                    started: std::time::Instant::now(),
                    entries: entries.clone(),
                });
                crate::live_updates::notify();
                Ok(Accept::Start(Box::new(project), entries))
            },
            save,
        )?
        .wait()?
}
/// Slow copies/Git run without holding the shared state lock; the approval is
/// rechecked before its durable attachment to the chat.
fn import(shared: &Store, id: &str, request: &str, project: Project, save: Submit) -> io::Result<()> {
    import_in(&root()?, shared, id, request, project, save)
}
/// Staging prefix of grants still being composed. Nothing references them.
const STAGING: &str = ".pending-";
/// The copy is composed in `grants/.pending-<grant>` and renamed into place
/// under the state lock just before the checkpoint that attaches it. A failed
/// import removes its directory; one cut short by a crash or restart leaves
/// only a staging directory, discarded at the next start, so a partial copy is
/// never published or mounted.
fn import_in(root: &Path, shared: &Store, id: &str, request: &str, project: Project, save: Submit) -> io::Result<()> {
    let grant = nonce();
    let grants = root.join("grants");
    fs::create_dir_all(&grants)?;
    let staging = grants.join(format!("{STAGING}{grant}"));
    let mut staging_guard = crate::cleanup::StagingGuard::track(staging.clone());
    fs::create_dir(&staging)?;
    let mut pending = PendingGrant(Some(staging.clone()));
    compose(root, &project, &staging)?;
    // Where a slow copy keeps an import running: tests hold it here, before the
    // state lock, to observe the chat while the copy is still in progress.
    #[cfg(test)]
    tests::hold(id);
    // The grant is attached once its checkpoint is durable.
    shared
        .staged_with(
            |state, stage| {
                if crate::shutdown::requested() {
                    return Err(io::Error::other(
                        "Control stopped during approval; folder access was not granted",
                    ));
                }
                if has_blocking_turn(state, id) {
                    return Err(io::Error::other("Chat changed during approval; request access again"));
                }
                let chat = state
                    .chats
                    .iter_mut()
                    .find(|c| c.id == id)
                    .ok_or_else(|| io::Error::other("Chat not found"))?;
                if !chat.project.as_ref().is_some_and(|p| {
                    p.request == request && p.needs_approval() && p.grant == project.grant && p.head == project.head
                }) {
                    return Err(io::Error::other("Project request changed during approval"));
                }
                let previous = chat.clone();
                crate::identity::authorize(&chat.actor, Action::Task).map_err(io::Error::other)?;
                let directory = grants.join(&grant);
                fs::rename(&staging, &directory)?;
                staging_guard.disarm();
                pending.0 = Some(directory);
                fs::File::open(&grants)?.sync_all()?;
                chat.project.as_mut().unwrap().grant = Some(grant);
                chat.project.as_mut().unwrap().error = None;
                let approved = chat.project.as_mut().unwrap();
                approved.head = None;
                approved.pending = false;
                approved.approved_pending_turn = false;
                approved.named = true;
                approved.previous = None;
                approved.origin = None;
                approved.mounts.push(Mount {
                    name: approved.name.clone(),
                    path: approved.path.clone(),
                    message_index: approved.message_index,
                    read_only: approved.read_only,
                });
                let also = std::mem::take(&mut approved.also);
                approved.mounts.extend(also);
                chat.workspace = None;
                chat.improve_mode = false;
                chat.revision = chat.revision.saturating_add(1);
                if stage.save(state).is_err() {
                    *state.chats.iter_mut().find(|c| c.id == id).unwrap() = previous;
                    return Err(io::Error::other("Could not save project approval"));
                }
                pending.0 = None;
                Ok(())
            },
            save,
        )?
        .wait()?
}

/// Single transaction + rollback path for dismissing a folder request, shared by
/// `POST /dm/{id}/project` and `control.gate.decide`.
fn dismiss_staged<T>(
    shared: &Store,
    id: &str,
    request: &str,
    save: impl FnMut(&mut State, crate::store::Staging) -> io::Result<crate::storage::Saving>,
    map: impl FnOnce(&State, &'static str) -> T,
) -> io::Result<T> {
    // A resumed run is woken once the dismissal is durable.
    shared
        .staged_with(
            |state, mut stage| {
                let index = state
                    .chats
                    .iter()
                    .position(|c| c.id == id)
                    .ok_or_else(|| io::Error::other("Chat not found"))?;
                let (previous, runs, notice) = (
                    state.chats[index].clone(),
                    state.runtime.runs.len(),
                    state.runtime.notice.clone(),
                );
                let message = match dismiss(state, id, request).map_err(io::Error::other)? {
                    None => "That folder request was already dismissed, replaced or approved; nothing changed.",
                    Some(outcome) => {
                        let wake = if matches!(outcome, crate::approvals::Outcome::Resumed(_)) {
                            Effects::wake()
                        } else {
                            Effects::none()
                        };
                        if stage.save_then(state, wake).is_err() {
                            state.chats[index] = previous;
                            state.runtime.runs.truncate(runs);
                            state.runtime.notice = notice;
                            return Err(io::Error::other(
                                "Could not save the dismissal; the request is unchanged",
                            ));
                        }
                        crate::live_updates::notify();
                        DISMISSED
                    }
                };
                Ok(map(state, message))
            },
            save,
        )?
        .wait()?
}

/// Typed operator folder dismissal shared by `POST /dm/{id}/project` and
/// `control.gate.decide`.
pub(crate) fn dismiss_operator(
    shared: &Store,
    id: &str,
    request: &str,
    save: impl FnMut(&mut State, crate::store::Staging) -> io::Result<crate::storage::Saving>,
) -> io::Result<String> {
    dismiss_staged(shared, id, request, save, |_, message| message.to_owned())
}

enum ApproveOutcome {
    Accepted { current: String, deferred: bool },
    Rejected { current: String, reason: String },
}

/// Single approval + status check path shared by `POST /dm/{id}/project` and
/// `control.gate.decide`.
fn approve_staged(
    shared: &Store,
    id: &str,
    request: &str,
    save: Submit,
    effects: &mut Vec<Start>,
) -> io::Result<ApproveOutcome> {
    effects.extend(start(shared, id, request, save)?);
    Ok(shared.read(|state| {
        let current = state.chats.iter().find(|c| c.id == id).and_then(|c| c.project.as_ref());
        let current_id = current.map(|p| p.request.clone()).unwrap_or_default();
        let running = importing(id).is_some_and(|import| import.request == request);
        match current.filter(|p| p.request == request) {
            Some(p) if running || !p.needs_approval() => ApproveOutcome::Accepted {
                current: current_id,
                deferred: false,
            },
            Some(p) if p.approved_pending_turn => ApproveOutcome::Accepted {
                current: current_id,
                deferred: true,
            },
            Some(p) => ApproveOutcome::Rejected {
                current: current_id,
                reason: p
                    .error
                    .clone()
                    .unwrap_or_else(|| "Folder was not opened; review the request".into()),
            },
            None => ApproveOutcome::Rejected {
                current: current_id,
                reason: "Project request changed; review the current request".into(),
            },
        }
    })?)
}

/// Typed operator folder approval shared by `POST /dm/{id}/project` and
/// `control.gate.decide`. Starts the background import (appending its `Start`
/// effect into `effects`), or records a deferred approval while a turn is
/// active, returning `true` when deferred until the active turn finishes.
pub(crate) fn approve_operator(
    shared: &Store,
    id: &str,
    request: &str,
    save: Submit,
    effects: &mut Vec<Start>,
) -> io::Result<bool> {
    match approve_staged(shared, id, request, save, effects)? {
        ApproveOutcome::Accepted { deferred, .. } => Ok(deferred),
        ApproveOutcome::Rejected { reason, .. } => Err(io::Error::other(reason)),
    }
}

pub(crate) fn http(
    shared: &Store,
    method: &str,
    path: &str,
    query: &str,
    body: &[u8],
    effects: &mut Vec<Start>,
) -> Option<crate::server::routes::Response> {
    http_in(shared, method, path, query, body, crate::storage::submit, effects)
}
#[allow(clippy::too_many_arguments)]
fn http_in(
    shared: &Store,
    method: &str,
    path: &str,
    query: &str,
    body: &[u8],
    save: Submit,
    effects: &mut Vec<Start>,
) -> Option<crate::server::routes::Response> {
    use crate::server::routes::Response;
    if let Some(id) = path
        .strip_prefix("/dm/")
        .and_then(|p| p.strip_suffix("/preview/stop"))
        .filter(|id| crate::chat::valid_id(id))
    {
        if method != "POST" {
            return Some(Response::built(
                "405 Method Not Allowed",
                "text/plain",
                b"",
                "",
                control_http::Policy::Restricted,
            ));
        }
        let fields = crate::fields(&String::from_utf8_lossy(body));
        let result = crate::previews::stop(shared, id, fields.get("id").map(String::as_str).unwrap_or(""));
        let (status, text) = match result {
            Ok(()) => ("303 See Other", String::new()),
            Err(error) => ("400 Bad Request", crate::escape(&error.to_string())),
        };
        return Some(Response::built(
            status,
            "text/plain",
            text.as_bytes(),
            &format!("Location: /dm/{id}\r\n"),
            control_http::Policy::Restricted,
        ));
    }
    let id = path
        .strip_prefix("/dm/")
        .and_then(|p| p.strip_suffix("/project"))
        .filter(|id| crate::chat::valid_id(id))?;
    // The approval page polls an import by its request nonce (`p-<hex>`).
    let watched = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("importing="))
        .filter(|request| {
            request.len() <= 64
                && request
                    .strip_prefix("p-")
                    .is_some_and(|hex| !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()))
        });
    enum Reply {
        Page(String),
        Redirect(String),
        Accepted,
        Dismissed(String),
    }
    let page = |state: &State, status: &str| {
        format!(
            "<!doctype html><html lang='en'><head><meta charset='utf-8'><meta name='color-scheme' content='dark'><meta name='darkreader-lock'><title>Open project</title><link rel='stylesheet' href='/style.css'><link rel='stylesheet' href='/workspace.css'></head><body><main>{status}{}<a href='/dm/{id}'>Back to DM</a></main></body></html>",
            panel(&state.chats, id)
        )
    };
    // The chat client posts decisions with `response=json`, like port requests.
    let fields = crate::fields(&String::from_utf8_lossy(body));
    let asynchronous = method == "POST" && fields.get("response").is_some_and(|value| value == "json");
    let result: io::Result<Reply> = (|| {
        if method == "GET" {
            return shared.read(|state| {
                let chat = state
                    .chats
                    .iter()
                    .find(|c| c.id == id)
                    .ok_or_else(|| io::Error::other("Chat not found"))?;
                let waiting = chat.project.as_ref().filter(|p| {
                    importing(id).is_some_and(|import| import.request == p.request)
                        || (p.needs_approval() && p.approved_pending_turn)
                });
                if let Some(project) = waiting {
                    let title = if importing(id).is_some_and(|import| import.request == project.request) {
                        "Importing folder"
                    } else {
                        "Folder approved"
                    };
                    // Meta refresh needs no script; it returns to the chat once attached.
                    return Ok(Reply::Page(format!(
                        "<!doctype html><html lang='en'><head><meta charset='utf-8'><meta name='color-scheme' content='dark'><meta name='darkreader-lock'><meta http-equiv='refresh' content='1;url=/dm/{id}/project?importing={}'><title>{title}</title><link rel='stylesheet' href='/style.css'><link rel='stylesheet' href='/workspace.css'></head><body><main>{}<a href='/dm/{id}'>Back to DM</a></main></body></html>",
                        crate::escape(&project.request),
                        panel(&state.chats, id)
                    )));
                }
                if let Some(request) = watched
                    && chat
                        .project
                        .as_ref()
                        .is_some_and(|p| p.request == request && !p.needs_approval())
                {
                    return Ok(Reply::Redirect(format!("/dm/{id}")));
                }
                Ok(Reply::Page(page(state, "")))
            })?;
        }
        if method != "POST" {
            return Err(io::Error::other("Use GET or POST"));
        }
        if fields.get("dismiss").is_some_and(|v| v == "yes") {
            // Names the displayed request, like approval; a stale one is a no-op.
            let request = fields.get("request").map(String::as_str).unwrap_or("");
            return dismiss_staged(shared, id, request, save, |state, message| {
                if asynchronous {
                    Reply::Dismissed(message.into())
                } else {
                    Reply::Page(page(state, &format!("<p role='status'>{}</p>", crate::escape(message))))
                }
            });
        }
        if fields.get("approve").is_some_and(|v| v == "yes") {
            // Respond at once; the approval page shows the import's progress,
            // returns to the chat when it opens, or shows its error inline.
            let request = fields.get("request").map(String::as_str).unwrap_or("");
            return match approve_staged(shared, id, request, save, effects)? {
                ApproveOutcome::Accepted { .. } if asynchronous => Ok(Reply::Accepted),
                ApproveOutcome::Rejected { reason, .. } if asynchronous => Err(io::Error::other(reason)),
                ApproveOutcome::Accepted { current, .. } | ApproveOutcome::Rejected { current, .. } => Ok(
                    Reply::Redirect(format!("/dm/{id}/project?importing={}", crate::escape(&current))),
                ),
            };
        }
        let path = fields.get("path").map(String::as_str).unwrap_or("");
        let command = match fields.get("name").filter(|name| !name.is_empty()) {
            Some(name) if valid_name(name) => format!("/open --as {name} {path}"),
            Some(_) => {
                return Err(io::Error::other(
                    "Choose a simple workspace name without spaces or path separators",
                ));
            }
            None => format!("/open {path}"),
        };
        match shared.commit_with(
            |state, tx| {
                let index = state
                    .chats
                    .iter()
                    .position(|c| c.id == id)
                    .ok_or_else(|| io::Error::other("Chat not found"))?;
                let previous = state.chats[index].clone();
                let undo = move |state: &mut State| state.chats[index] = previous;
                match crate::chat::send_queued(state, id, &command, "website", tx) {
                    Ok(effects) => Ok(Applied {
                        answer: (),
                        effects,
                        undo,
                    }),
                    Err(error) => {
                        undo(state);
                        Err(io::Error::other(error))
                    }
                }
            },
            save,
            crate::worker::wake,
        )? {
            Commit::Saved(()) => {}
            Commit::NotSaved(_) => return Err(io::Error::other("Could not save project request")),
            Commit::NotYet((), error) => return Err(error.into()),
            Commit::Refused(error, seen) => {
                seen.wait();
                return Err(error);
            }
        }
        Ok(Reply::Redirect(format!("/dm/{id}")))
    })();
    if asynchronous && method == "POST" {
        let (status, value) = match result {
            Ok(Reply::Dismissed(message)) => ("200 OK", json!({"ok":true,"message":message})),
            Ok(_) => ("200 OK", json!({"ok":true})),
            Err(error) => ("400 Bad Request", json!({"error":error.to_string()})),
        };
        return Some(Response::built(
            status,
            "application/json",
            value.to_string().as_bytes(),
            "",
            control_http::Policy::Page,
        ));
    }
    let response = match result {
        Ok(Reply::Accepted | Reply::Dismissed(_)) => Response::Built(Vec::new()),
        Ok(Reply::Page(body)) => Response::built(
            "200 OK",
            "text/html; charset=utf-8",
            body.as_bytes(),
            "",
            control_http::Policy::RestrictedEmbedded,
        ),
        Ok(Reply::Redirect(location)) => Response::built(
            "303 See Other",
            "text/plain",
            b"",
            &format!("Location: {location}\r\n"),
            control_http::Policy::Restricted,
        ),
        Err(error) => {
            let body = crate::error_page(&error.to_string(), &format!("/dm/{id}/project"));
            Response::built(
                "400 Bad Request",
                "text/html; charset=utf-8",
                body.as_bytes(),
                "",
                control_http::Policy::Restricted,
            )
        }
    };
    Some(response)
}

#[cfg(test)]
mod tests;
