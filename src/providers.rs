//! Operator-managed model selection; unsupported adapters never silently fall back.
use control_journal::snapshot::Part;
use std::collections::HashMap;

/// A model choice: a catalogue entry, or what a chat selected for its future
/// turns. Its account is a choice too (a pool stays a pool); [`Target`] is
/// what a run captures from it.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Model {
    pub(crate) backend: crate::backend::Backend,
    #[serde(default, skip_serializing_if = "crate::accounts::AccountChoice::is_default")]
    pub(crate) account: crate::accounts::AccountChoice,
    pub(crate) model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    capacity: Option<control_context::turn_context::Capacity>,
}
impl Model {
    pub(crate) fn captured(backend: crate::backend::Backend, model: String) -> Self {
        Self {
            backend,
            account: Default::default(),
            model,
            capacity: None,
        }
    }
    fn same(&self, other: &Self) -> bool {
        self.backend == other.backend && self.model == other.model
    }
}
impl std::fmt::Display for Model {
    /// `backend[+account]:model`, the account only when it is not the default.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        shown(f, self.backend, self.account.suffix(), &self.model)
    }
}
fn shown(
    f: &mut std::fmt::Formatter<'_>,
    backend: crate::backend::Backend,
    account: Option<&str>,
    model: &str,
) -> std::fmt::Result {
    match account {
        Some(account) => write!(f, "{}+{account}:{model}", backend.id()),
        None => write!(f, "{}:{model}", backend.id()),
    }
}
/// What a run executes on: backend, the concrete account captured at
/// admission, and model (none: the backend's default model). Runs, follow-ups,
/// spawn seeds and delegations copy it as one value, so no part can be left
/// behind, and a later change of default never re-points captured work.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Target {
    #[serde(default)]
    pub(crate) backend: crate::backend::Backend,
    #[serde(default, skip_serializing_if = "crate::accounts::AccountName::is_implicit")]
    pub(crate) account: crate::accounts::AccountName,
    #[serde(default)]
    pub(crate) model: Option<String>,
}
impl Target {
    /// The model it runs, naming the backend default when none was captured.
    pub(crate) fn model_or_default(&self) -> String {
        self.model.clone().unwrap_or_else(|| self.backend.default_model())
    }
    /// The captured model as a status line shows it: the model ID, or the
    /// whole `backend+account:model` when the account is not the implicit one.
    pub(crate) fn shown_model(&self) -> Option<String> {
        let model = self.model.as_ref()?;
        Some(if self.account.is_implicit() {
            model.clone()
        } else {
            self.to_string()
        })
    }
    /// An agent running on this target, as the account policy sees it.
    pub(crate) fn agent(&self) -> crate::accounts::Chooser<'_, crate::backend::Backend> {
        crate::accounts::Chooser::Agent {
            backend: self.backend,
            on: &self.account,
        }
    }
    /// The choice a child chat keeps for its later turns: this backend, model
    /// and account. The implicit account is kept as the default choice, so
    /// nodes without accounts save exactly what they saved before.
    pub(crate) fn choice(&self) -> Model {
        Model {
            account: if self.account.is_implicit() {
                crate::accounts::AccountChoice::Default
            } else {
                crate::accounts::AccountChoice::Named(self.account.clone())
            },
            ..Model::captured(self.backend, self.model_or_default())
        }
    }
}
impl std::fmt::Display for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let account = (!self.account.is_implicit()).then(|| self.account.as_str());
        shown(f, self.backend, account, &self.model_or_default())
    }
}
pub(crate) mod accounts;
pub(crate) mod selection;
/// The hosted CLI backend an operator named; local endpoints are not one.
fn hosted(id: &str) -> Option<crate::backend::Backend> {
    crate::backend::Backend::named(id).filter(|backend| backend.default_capable())
}
pub fn capacity(
    runtime: &crate::runtime::Runtime,
    backend: crate::backend::Backend,
    model: &str,
) -> Option<control_context::turn_context::Capacity> {
    if backend == crate::backend::Backend::Local {
        // Declared endpoint limits, reserving the tool loop's schemas and repair budget.
        return endpoint(runtime, model).map(|e| control_context::turn_context::Capacity {
            context_tokens: e.limits.context_tokens,
            output_tokens: e.limits.output_tokens,
            overhead_tokens: control_local::OVERHEAD_TOKENS,
        });
    }
    runtime
        .models
        .iter()
        .find(|m| m.backend == backend && m.model == model)
        .and_then(|m| m.capacity)
}
/// The private endpoint a `local:NAME` selection refers to.
pub(crate) fn endpoint<'a>(
    runtime: &'a crate::runtime::Runtime,
    name: &str,
) -> Option<&'a crate::model_calls::Endpoint> {
    local(runtime).find(|m| m.id == name)
}
/// The node default may be a local endpoint that serves tool calls. It is not a
/// saved hosted model: the endpoint entry is its only record.
fn local_default(models: &[crate::model_calls::Endpoint], selected: &Model) -> bool {
    selected.backend == crate::backend::Backend::Local
        && models
            .iter()
            .any(|m| m.cli.is_none() && m.tools && m.id == selected.model)
}
const LOCAL_DEFAULT: &str = "This local model is the default for new DMs. Choose another default first.";
/// Capability, not a listing, decides whether an agent turn can run.
pub(crate) fn agent_capable(runtime: &crate::runtime::Runtime, model: &Model) -> bool {
    model.backend != crate::backend::Backend::Local || endpoint(runtime, &model.model).is_some_and(|e| e.tools)
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    #[serde(default)]
    models: Vec<Model>,
    #[serde(default)]
    backend: crate::backend::Backend,
    #[serde(default)]
    model: String,
    #[serde(default)]
    text_models: Vec<crate::model_calls::Endpoint>,
    #[serde(default)]
    compaction: crate::compaction::Settings,
}

pub fn initialization_options(
    args: &[String],
) -> std::io::Result<(Option<crate::backend::Backend>, Option<std::path::PathBuf>)> {
    let mut provider = None;
    let mut source = None;
    let (options, remainder) = args.as_chunks::<2>();
    for pair in options {
        match pair[0].as_str() {
            "--provider" if provider.is_none() => {
                provider = Some(
                    hosted(&pair[1])
                        .ok_or_else(|| std::io::Error::other("Provider must be codex, claude, grok or antigravity"))?,
                );
            }
            "--source-root" if source.is_none() && std::path::Path::new(&pair[1]).is_absolute() => {
                source = Some(std::path::PathBuf::from(&pair[1]))
            }
            _ => {
                return Err(std::io::Error::other(
                    "Use config init [--provider codex|claude|grok|antigravity] [--source-root /absolute/checkout]",
                ));
            }
        }
    }
    if !remainder.is_empty() {
        return Err(std::io::Error::other("Configuration option requires a value"));
    }
    Ok((provider, source))
}

/// Setup chooses the first provider explicitly, without replacing a saved library.
pub fn initialize(backend: crate::backend::Backend) -> std::io::Result<()> {
    initialize_in(&crate::config::directory().map_err(std::io::Error::other)?, backend)
}

fn initialize_in(directory: &std::path::Path, backend: crate::backend::Backend) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let path = directory.join("model.json");
    let settings = Settings {
        models: vec![Model {
            backend,
            model: backend.default_model(),
            ..Default::default()
        }],
        backend,
        model: backend.default_model(),
        ..Default::default()
    };
    if path.try_exists()? || std::fs::symlink_metadata(&path).is_ok() {
        return Ok(());
    }
    let temporary = directory.join(format!(".model-init.{}.tmp", std::process::id()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)?;
    let result = (|| {
        file.write_all(&serde_json::to_vec_pretty(&settings).map_err(std::io::Error::other)?)?;
        file.sync_all()?;
        // Publish only complete settings, without replacing a racing setup or operator save.
        match std::fs::hard_link(&temporary, &path) {
            Ok(()) => std::fs::File::open(directory)?.sync_all(),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
            Err(error) => Err(error),
        }
    })();
    let cleanup = std::fs::remove_file(temporary);
    result.and(cleanup)
}

pub fn save_settings(runtime: &crate::runtime::Runtime) -> std::io::Result<()> {
    let settings = Settings {
        models: configured(runtime),
        backend: runtime.backend,
        model: runtime.configured_model(),
        text_models: runtime.compaction.models.clone(),
        compaction: runtime.compaction.settings.clone(),
    };
    let bytes = serde_json::to_vec_pretty(&settings).map_err(std::io::Error::other)?;
    crate::config::write_private("model.json", &bytes)
}

/// Returns local model names retired by merging duplicate entries, with their
/// replacements, so a caller holding chats can repoint their selections.
pub fn load_settings(runtime: &mut crate::runtime::Runtime) -> std::io::Result<Vec<(String, String)>> {
    let path = crate::config::directory()
        .map_err(std::io::Error::other)?
        .join("model.json");
    match std::fs::read(&path) {
        Ok(bytes) => {
            let settings: Settings = serde_json::from_slice(&bytes)
                .map_err(|_| std::io::Error::other("Invalid model.json configuration"))?;
            let installed: Vec<_> = crate::backend::Backend::hosted()
                .filter(|b| b.image().is_some())
                .collect();
            let mut settings = migrate(settings, &installed)?;
            let renamed = merge_duplicates(&mut settings.text_models, &mut settings.compaction);
            validate_text(&settings.text_models, &settings.compaction)?;
            if settings.backend == crate::backend::Backend::Local {
                if let Some((_, to)) = renamed.iter().find(|(from, _)| *from == settings.model) {
                    settings.model = to.clone();
                }
                if !local_default(
                    &settings.text_models,
                    &Model::captured(settings.backend, settings.model.clone()),
                ) {
                    return Err(std::io::Error::other("Invalid saved models or default in model.json"));
                }
            }
            runtime.compaction.models = settings.text_models;
            runtime.compaction.settings = settings.compaction;
            runtime.models = settings.models;
            runtime.model = Some(settings.model);
            runtime.backend = settings.backend;
            Ok(renamed)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if let Some(model) = &runtime.model {
                if !crate::usage::valid_model(model) {
                    return Err(std::io::Error::other("Invalid legacy model configuration"));
                }
                // Preserve an old default before the next checkpoint omits it.
                let bytes = serde_json::to_vec_pretty(&Settings {
                    models: vec![Model {
                        backend: crate::backend::Backend::Codex,
                        model: model.clone(),
                        ..Default::default()
                    }],
                    backend: crate::backend::Backend::Codex,
                    model: model.clone(),
                    ..Default::default()
                })
                .map_err(std::io::Error::other)?;
                crate::config::write_private("model.json", &bytes)?;
            }
            Ok(Vec::new())
        }
        Err(error) => Err(error),
    }
}

fn migrate(mut settings: Settings, installed: &[crate::backend::Backend]) -> std::io::Result<Settings> {
    // A library with one entry needs no separate selection. Multiple entries do:
    // never guess over an explicit choice or silently reroute an invalid selection.
    if settings.model.is_empty() && settings.models.len() == 1 {
        settings.backend = settings.models[0].backend;
        settings.model = settings.models[0].model.clone();
    }
    let selected = Model {
        backend: settings.backend,
        model: settings.model.clone(),
        ..Default::default()
    };
    let local = selected.backend == crate::backend::Backend::Local;
    if settings.models.is_empty() && !local {
        settings.models.push(selected.clone());
        // Older settings retained only the selection. Seed other installed backends.
        for &backend in installed {
            if backend != selected.backend {
                settings.models.push(Model {
                    backend,
                    model: backend.default_model(),
                    ..Default::default()
                });
            }
        }
    }
    validate_models(&settings.models, &selected)?;
    Ok(settings)
}

fn validate_models(models: &[Model], selected: &Model) -> std::io::Result<()> {
    // A local default is checked against the endpoint entries once they are read.
    let local = selected.backend == crate::backend::Backend::Local;
    if models.len() > 64
        || (!local && !selected.backend.default_capable())
        || models.iter().any(|m| !m.backend.default_capable())
        || (!local && !models.iter().any(|m| m.same(selected)))
        || models.iter().enumerate().any(|(i, m)| {
            !crate::usage::valid_model(&m.model)
                || models[..i].iter().any(|other| other.same(m))
                || m.capacity.is_some_and(|c| c.input_bytes().is_none())
        })
    {
        return Err(std::io::Error::other("Invalid saved models or default in model.json"));
    }
    Ok(())
}
fn configured(runtime: &crate::runtime::Runtime) -> Vec<Model> {
    let mut models = runtime.models.clone();
    let current = Model {
        backend: runtime.backend,
        model: runtime.configured_model(),
        ..Default::default()
    };
    if current.backend.default_capable() && !models.iter().any(|m| m.same(&current)) {
        models.push(current);
    }
    models
}
/// Everything a chat or spawn may name: saved agent models plus each private
/// endpoint text model, listed with its capability rather than as interchangeable.
pub(crate) fn choices(runtime: &crate::runtime::Runtime) -> Vec<Model> {
    let mut models = configured(runtime);
    models.extend(local(runtime).map(|m| Model::captured(crate::backend::Backend::Local, m.id.clone())));
    models
}
fn local(runtime: &crate::runtime::Runtime) -> impl Iterator<Item = &crate::model_calls::Endpoint> {
    runtime.compaction.models.iter().filter(|m| m.cli.is_none())
}

/// The Models page, copied out of state so it renders after the state lock.
pub(crate) struct Page {
    backend: crate::backend::Backend,
    /// The default model (`Runtime::configured_model`).
    model: String,
    saved: Vec<Model>,
    endpoints: Vec<crate::model_calls::Endpoint>,
    settings: crate::compaction::Settings,
}
type Account = crate::accounts::Account<crate::backend::Backend>;
impl Page {
    pub(crate) fn of(runtime: &crate::runtime::Runtime) -> Self {
        Self {
            backend: runtime.backend,
            model: runtime.configured_model(),
            saved: configured(runtime),
            endpoints: runtime.compaction.models.clone(),
            settings: runtime.compaction.settings.clone(),
        }
    }
    pub(crate) fn render(&self) -> String {
        let page = self;
        // While this page is open its client reads each local server's statistics
        // every few seconds; a closed or hidden page reads nothing.
        let live = if page.endpoints.iter().any(|m| m.cli.is_none()) {
            " data-live-src='/providers/live' data-live-every='5'"
        } else {
            ""
        };
        let mut html = format!(
            "<div class='providers-page'{live}><h2>Models</h2><p id='saved' class='provider-saved save-confirmation' role='status'>Saved.</p><section class='provider-section' aria-labelledby='agent-models-heading'><h3 id='agent-models-heading'>Agent models</h3><p class='provider-description'>Choose the model for new DMs and spawned agents that don’t specify one.</p><h4 class='model-group'>Hosted</h4><div class='model-list' aria-label='Hosted models'>"
        );
        for entry in &page.saved {
            let model = crate::escape(&entry.model);
            let id = entry.backend.id();
            let label = entry.backend.label();
            let selected = entry.backend == page.backend && entry.model == page.model;
            let marker = if selected { NEW_CHAT_MARK } else { "" };
            let capacity = entry.capacity;
            html.push_str(&format!("<section class='model-row'><form method='post' action='/providers'><input type='hidden' name='action' value='select'><input type='hidden' name='provider' value='{id}'><input type='hidden' name='model' value='{model}'><button class='model-choice' aria-pressed='{selected}'><span class='model-dot' aria-hidden='true'></span><span class='model-name'><span class='model-id' title='{model}'>{model}</span><span class='model-provider'>{label}</span></span>{marker}</button></form><details class='model-edit'><summary aria-label='Edit {label} model {model}'>Edit</summary><div class='model-edit-body'><form method='post' action='/providers'><input type='hidden' name='action' value='edit'><input type='hidden' name='provider' value='{id}'><input type='hidden' name='old_model' value='{model}'><label>Model ID<input name='model' required maxlength='100' value='{model}' spellcheck='false' autocapitalize='none'></label><button class='primary'>Save model</button></form>"));
            html.push_str(&format!("<form class='model-capacity' method='post' action='/providers'><input type='hidden' name='action' value='capacity'><input type='hidden' name='provider' value='{id}'><input type='hidden' name='model' value='{model}'><h4>Context capacity</h4><p class='provider-description'>Leave context tokens empty to use the provider policy. Instructions that cannot fit are reported, never truncated.</p><div class='provider-fields'><label>Context tokens<input name='context_tokens' type='number' min='1' placeholder='Unknown' value='{}'></label><label>Output token reserve<input name='output_tokens' type='number' min='1' value='{}'></label><label>Provider/tool token reserve<input name='overhead_tokens' type='number' min='0' value='{}'></label></div><p class='provider-description'>Input bytes conservatively count as tokens.</p><button class='primary'>Save capacity</button></form></div></details></section>",capacity.map(|c|c.context_tokens.to_string()).unwrap_or_default(),capacity.map_or(2048,|c|c.output_tokens),capacity.map_or(4096,|c|c.overhead_tokens)));
        }
        html.push_str("</div>");
        // Every local endpoint that serves tool calls runs agent turns too: it is
        // listed with the same one-click default, and its connection is edited here only.
        html.push_str("<h4 class='model-group'>Local</h4><div class='model-list' aria-label='Local models'>");
        let (agents, summaries): (Vec<_>, Vec<_>) = page.endpoints.iter().partition(|m| m.cli.is_none() && m.tools);
        if agents.is_empty() {
            html.push_str("<p class='provider-empty'>No local model serves tool calls yet.</p>");
        }
        for model in &agents {
            html.push_str(&endpoint_row(page, model));
        }
        // One form for every hosted backend, so the list does not grow with them.
        html.push_str("</div>");
        html.push_str(&local_model_setup(&page.endpoints));
        html.push_str("<details class='model-add'><summary>+ New model</summary><form method='post' action='/providers'><input type='hidden' name='action' value='add'><h4>Hosted model</h4><div class='provider-fields'><label>Provider<select name='provider'>");
        for backend in crate::backend::Backend::hosted() {
            html.push_str(&format!(
                "<option value='{}'>{}</option>",
                backend.id(),
                backend.label()
            ));
        }
        let examples = crate::backend::Backend::hosted()
            .map(|backend| crate::escape(&backend.default_model()))
            .collect::<Vec<_>>()
            .join(", ");
        html.push_str(&format!("</select></label><label>Model ID<input name='model' required maxlength='100' placeholder='{examples}' spellcheck='false' autocapitalize='none'></label></div><button class='primary'>Add model</button></form>"));
        html.push_str(&format!("<form method='post' action='/providers'><input type='hidden' name='action' value='text-add'><h4>Local endpoint</h4>{}<button class='primary'>Add local model</button></form></details></section>", text_fields(None, true)));
        // Entries that cannot run agent turns: summaries and text generation only.
        html.push_str(&format!("<section class='provider-section' aria-labelledby='summary-models-heading'><details class='model-add summary-models'><summary id='summary-models-heading'>Summary models ({})</summary><p class='provider-description'>Summaries and <code>control_model_generate</code> only; a local endpoint that serves tool calls is listed under Agent models.</p><div class='model-list' aria-label='Summary models'>", summaries.len()));
        for model in &summaries {
            html.push_str(&endpoint_row(page, model));
        }
        html.push_str(&format!("</div><form method='post' action='/providers'><input type='hidden' name='action' value='text-add'><h4>New summary model</h4>{}<button class='primary'>Add summary model</button></form></details></section>", text_fields(None, false)));
        html.push_str(&render_memory(page));
        html.push_str("</div>");
        html
    }
}

/// Provider account metadata copied under the state lock.
pub(crate) struct AccountPage {
    accounts: Vec<(Account, crate::accounts::AccountName)>,
    notes: Vec<accounts::Note>,
}

impl AccountPage {
    pub(crate) fn of(runtime: &crate::runtime::Runtime, now: crate::accounts::UnixSeconds) -> Self {
        Self {
            accounts: crate::backend::Backend::hosted()
                .flat_map(|backend| {
                    let default = runtime.accounts.default_name(backend);
                    runtime
                        .accounts
                        .of(backend)
                        .map(move |account| (account, default.clone()))
                })
                .collect(),
            notes: accounts::notes(runtime, now),
        }
    }
    /// Check sign-ins outside the state lock and show presence only.
    pub(crate) fn render(&self) -> String {
        self.render_with(|account| crate::logins::locate(account).is_ok())
    }

    fn render_with(&self, connected: impl Fn(&Account) -> bool) -> String {
        use crate::backend::Backend::{Claude, Codex};

        let claude_id = Claude.id();
        let rows: String = self.accounts.iter()
            .filter_map(|(account, default)| {
                use crate::accounts::AccountKind::{ApiKey, Cloud, Subscription};
                let name = &account.id.name;
                if !connected(account) {
                    return None;
                }
                let login = match account.kind {
                    ApiKey => {
                        let delivery = crate::ports::key_relay::decision(account.id.backend).describe();
                        format!("Key saved · {}", crate::escape(&delivery))
                    }
                    Subscription | Cloud => "Signed in".to_owned(),
                };
                let backend = account.id.backend;
                let id = backend.id();
                let kind = match account.kind {
                    Subscription => "Subscription",
                    ApiKey => "API key",
                    Cloud => "Cloud",
                };
                let sign_in = match (backend, account.kind) {
                    (Codex | Claude, ApiKey) => Some(format!("<a href='/providers/api-key?provider={id}&amp;account={name}'>Set API key</a>")),
                    (Codex, Subscription) => Some(format!("<a href='/providers/sign-in?account={name}'>Sign in</a>")),
                    _ => None,
                };
                let cooling = self.notes.iter().find(|note| note.backend == backend && note.account == *name).map(|note| {
                    format!("<form method='post' action='/providers'><input type='hidden' name='action' value='account-clear'><input type='hidden' name='provider' value='{id}'><input type='hidden' name='account' value='{name}'><span class='provider-description'>{}</span> <button class='provider-secondary'>Clear</button></form>", crate::escape(&note.note))
                });
                Some(format!(
                    "<tr><td><code>{id}+{name}</code>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
                    if name == default { " <span class='model-default'>Primary</span>" } else { "" },
                    kind,
                    login,
                    match (account.enabled, cooling) {
                        (false, _) => "Disabled".to_owned(),
                        (true, Some(cooling)) => cooling,
                        (true, None) => "Enabled".to_owned(),
                    } + &accounts::agent_use(account).map(|using| format!(" · {using}")).unwrap_or_default(),
                    sign_in.filter(|_| !name.is_implicit()).unwrap_or_else(|| crate::escape(&crate::logins::sign_in_command(account)))
                ))
            })
            .collect();
        let accounts = if rows.is_empty() {
            "<p class='provider-description'>No accounts connected yet.</p>".to_owned()
        } else {
            format!(
                "<p class='provider-description'>Each provider uses its primary account when you don’t specify one. In the model picker, use <code>{claude_id}:sonnet</code> or select a named account with <code>{claude_id}+work:sonnet</code>.</p><div class='provider-account-list'><table class='persona-table provider-accounts'><thead><tr><th>Account</th><th>Authentication</th><th>Login</th><th>State</th><th>Sign in with</th></tr></thead><tbody>{rows}</tbody></table></div>"
            )
        };
        let desktop = cfg!(target_os = "macos")
            && std::env::current_exe().is_ok_and(|path| {
                path.parent()
                    .is_some_and(|bin| bin.join("../Resources/setup-workers").is_file())
            });
        let runtimes = provider_runtimes(desktop, |backend| backend.image().is_some());
        format!(
            "<div class='providers-page'><h2>Providers</h2><p id='saved' class='provider-saved save-confirmation' role='status'>Saved.</p><div class='provider-fields provider-setup'><section><h3>Subscriptions</h3><p class='provider-description'>Connect your ChatGPT subscription to use Codex.</p><a class='provider-secondary' href='/providers/sign-in'>Connect a Codex subscription</a></section><section><h3>API keys</h3><p class='provider-description'>Use an API key to run Codex or Claude Code.</p><a class='provider-secondary' href='/providers/api-key'>Add an API key</a></section></div><h3>Accounts</h3>{accounts}{runtimes}</div>"
        )
    }
}

fn provider_runtimes(desktop: bool, pinned: impl Fn(crate::backend::Backend) -> bool) -> String {
    use crate::backend::Backend;

    let workers: String = Backend::hosted()
        .map(|backend| {
            let id = backend.id();
            let label = crate::escape(backend.label());
            let (status, setup) = if pinned(backend) {
                ("Image pinned", String::new())
            } else {
                let (command, separator) = if desktop {
                    ("\"/Applications/Control.app/Contents/Resources/setup-workers\"", "")
                } else {
                    ("nix run .#setup", " --")
                };
                let flag = if backend == Backend::Codex || (desktop && backend == Backend::Claude) {
                    String::new()
                } else {
                    format!("{separator} --{id}")
                };
                (
                    "Needs image setup",
                    format!(
                        "<dt>Build image</dt><dd><code>{}</code></dd>",
                        crate::escape(&format!("{command}{flag}"))
                    ),
                )
            };
            let sign_in = if backend == Backend::Codex {
                String::new()
            } else {
                let command = crate::logins::sign_in_command(&crate::accounts::default_for(backend));
                format!("<dt>Sign in</dt><dd><code>{}</code></dd>", crate::escape(&command))
            };
            let commands = if setup.is_empty() && sign_in.is_empty() {
                String::new()
            } else {
                format!("<dl class='provider-runtime-commands'>{setup}{sign_in}</dl>")
            };
            format!("<li><div><strong>{label}</strong><span>{status}</span></div>{commands}</li>")
        })
        .collect();
    format!(
        "<section class='provider-runtimes'><h3>Provider runtimes</h3><p class='provider-description'>Worker image status and setup commands. Run commands on the Control server.</p><ul>{workers}</ul></section>"
    )
}
const NEW_CHAT_MARK: &str = "<span class='model-default'>New chats</span>";
/// One endpoint entry as a compact row: an agent-capable local endpoint leads
/// with the default control, any other entry with its name; everything else
/// (statistics, limits, revision, connection, removal) is behind Edit.
fn endpoint_row(page: &Page, model: &crate::model_calls::Endpoint) -> String {
    let id = crate::escape(&model.id);
    let adapter = model.cli.map_or("Local endpoint", |backend| backend.label());
    let place = if model.cli.is_none() {
        crate::escape(&model.url)
    } else {
        crate::escape(&model.model)
    };
    let compactor = if page.settings.enabled && page.settings.model.as_deref() == Some(model.id.as_str()) {
        "<span class='model-default'>Compactor</span>"
    } else {
        ""
    };
    let name = format!(
        "<span class='model-name'><span class='model-id' title='{id}'>{id}</span><span class='model-provider'>{adapter} · {place}</span></span>"
    );
    let head = if model.cli.is_none() && model.tools {
        let selected = page.backend == crate::backend::Backend::Local && page.model == model.id;
        format!(
            "<form method='post' action='/providers'><input type='hidden' name='action' value='select'><input type='hidden' name='provider' value='{}'><input type='hidden' name='model' value='{id}'><button class='model-choice' aria-pressed='{selected}'><span class='model-dot' aria-hidden='true'></span>{name}{compactor}{}</button></form>",
            crate::backend::Backend::Local.id(),
            if selected { NEW_CHAT_MARK } else { "" }
        )
    } else {
        format!("<div class='model-choice model-static'>{name}{compactor}</div>")
    };
    format!(
        "<section class='model-row'>{head}<details class='model-edit'><summary aria-label='Edit model {id}'>Edit</summary><div class='model-edit-body'><dl class='model-metadata'><div><dt>Model</dt><dd>{}</dd></div><div><dt>Serves</dt><dd>{}</dd></div><div><dt>Context tokens</dt><dd>{}</dd></div><div><dt>Output reserve</dt><dd>{} tokens</dd></div></dl>{}<details class='model-revision'><summary>Weights / runtime revision</summary><code>{}</code></details><form method='post' action='/providers'><input type='hidden' name='action' value='text-edit'><input type='hidden' name='id' value='{id}'>{}<button class='primary'>Save model</button></form><form class='model-capacity' method='post' action='/providers'><input type='hidden' name='action' value='text-remove'><input type='hidden' name='id' value='{id}'><button class='provider-secondary' aria-label='Remove model {id}'>Remove</button></form></div></details></section>",
        crate::escape(&model.model),
        capabilities(model),
        model.limits.context_tokens,
        model.limits.output_tokens,
        live_slot(model),
        crate::escape(&model.revision),
        text_fields(Some(model), false)
    )
}

/// The Manage → Models page polls `/providers/live` while open: one live
/// server-statistics line per local endpoint, read outside the state lock.
/// Nothing polls when no page is open. `/providers/accounts` gives
/// `control accounts list` and `control BACKEND check` each cooling account's note.
/// `spawner` reads the endpoints' statistics in parallel.
pub fn live_http(
    stream: &mut impl std::io::Write,
    state: &crate::store::Store,
    spawner: &control_effect::spawn::Spawner,
    method: &str,
    path: &str,
) -> bool {
    let accounts = match path {
        "/providers/live" => false,
        "/providers/accounts" => true,
        _ => return false,
    };
    let view = state.read(|state| match method {
        "GET" if accounts => Some(Ok(
            serde_json::json!(accounts::notes(&state.runtime, accounts::now())).to_string()
        )),
        "GET" => Some(Err(local(&state.runtime).cloned().collect::<Vec<_>>())),
        _ => None,
    });
    let body = match view {
        Ok(Some(Ok(notes))) => Ok(notes),
        Ok(Some(Err(endpoints))) => {
            Ok(serde_json::Value::Object(crate::model_calls::stats::live(spawner, &endpoints)).to_string())
        }
        Err(_) if method == "GET" => Err("State unavailable"),
        Ok(None) | Err(_) => Err("Use GET"),
    };
    let _ = match body {
        Ok(body) => control_http::respond(
            stream,
            "200 OK",
            "application/json",
            body.as_bytes(),
            "",
            control_http::Policy::Page,
        ),
        Err(message) => control_http::respond(
            stream,
            "400 Bad Request",
            "text/plain",
            message.as_bytes(),
            "",
            control_http::Policy::Page,
        ),
    };
    true
}

/// Entries naming the same adapter, endpoint and model ID are one model.
fn same_target(a: &crate::model_calls::Endpoint, b: &crate::model_calls::Endpoint) -> bool {
    a.cli == b.cli && a.model == b.model && a.url.trim_end_matches('/') == b.url.trim_end_matches('/')
}
/// Older settings could hold one entry per role for the same model (for example
/// a text-only compactor and a tool-capable agent entry). Collapse each group into
/// one entry: a tool-capable entry's name survives (chats may select it), else the
/// first; it serves tool calls if any duplicate did, and the compactor follows it.
/// Returns the retired names with their replacements so references can follow.
fn merge_duplicates(
    models: &mut Vec<crate::model_calls::Endpoint>,
    settings: &mut crate::compaction::Settings,
) -> Vec<(String, String)> {
    let mut merged: Vec<crate::model_calls::Endpoint> = Vec::with_capacity(models.len());
    let mut renamed: Vec<(String, String)> = Vec::new();
    for model in models.drain(..) {
        match merged.iter_mut().find(|kept| same_target(kept, &model)) {
            None => merged.push(model),
            Some(kept) if model.tools && !kept.tools => {
                let retired = std::mem::replace(kept, model);
                renamed.push((retired.id, kept.id.clone()));
            }
            Some(kept) => renamed.push((model.id, kept.id.clone())),
        }
    }
    // A retired survivor's earlier replacements follow it to the final entry.
    for at in 0..renamed.len() {
        for _ in 0..renamed.len() {
            let Some((_, next)) = renamed.iter().find(|(from, _)| *from == renamed[at].1) else {
                break;
            };
            renamed[at].1 = next.clone();
        }
    }
    if let Some((_, to)) = renamed.iter().find(|(from, _)| Some(from) == settings.model.as_ref()) {
        settings.model = Some(to.clone());
    }
    *models = merged;
    renamed
}
/// Repoint chat selections of retired local names at their merged entry.
pub(crate) fn repoint(chats: &mut [Part<crate::chat::Session>], renamed: &[(String, String)]) -> bool {
    let mut changed = false;
    for model in chats
        .iter_mut()
        .filter_map(|c| c.model.as_mut())
        .filter(|m| m.backend == crate::backend::Backend::Local)
    {
        if let Some((_, to)) = renamed.iter().find(|(from, _)| *from == model.model) {
            model.model = to.clone();
            changed = true;
        }
    }
    changed
}
fn validate_text(
    models: &[crate::model_calls::Endpoint],
    settings: &crate::compaction::Settings,
) -> std::io::Result<()> {
    settings.validate()?;
    if models.len() > 64
        || models.iter().enumerate().any(|(at, m)| {
            models[..at]
                .iter()
                .any(|other| other.id == m.id || same_target(other, m))
        })
    {
        return Err(std::io::Error::other("Duplicate or too many text models"));
    }
    for model in models {
        model.validate()?;
    }
    if settings.enabled && !models.iter().any(|m| Some(&m.id) == settings.model.as_ref()) {
        return Err(std::io::Error::other(
            "Select a configured compactor model before enabling summaries",
        ));
    }
    Ok(())
}
/// The live server-statistics line on a local endpoint's card, filled by the
/// page client from `/providers/live`. CLI adapters have no server to read.
fn live_slot(model: &crate::model_calls::Endpoint) -> String {
    if model.cli.is_some() {
        return String::new();
    }
    format!(
        "<p class='model-stats provider-description' data-live='{}' data-live-fallback='Live statistics unavailable.' aria-live='polite'>Reading live statistics…</p>",
        crate::escape(&model.id)
    )
}
/// What one entry can do; roles (compactor, generation, agent turns) point at entries.
fn capabilities(model: &crate::model_calls::Endpoint) -> &'static str {
    if model.tools {
        "summaries · text generation · agent turns"
    } else {
        "summaries · text generation"
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct LocalPreset {
    id: &'static str,
    name: &'static str,
    file: &'static str,
    sha256: &'static str,
    bytes: u64,
    context_tokens: u32,
    port: u16,
}

impl LocalPreset {
    fn all() -> Vec<Self> {
        include_str!("../hosting/inference-presets.tsv")
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| {
                let fields: Vec<_> = line.split('\t').collect();
                let [id, name, _repo, _commit, file, sha256, bytes, context, port] = fields.as_slice() else {
                    panic!("invalid inference-presets.tsv row: {line}");
                };
                Self {
                    id,
                    name,
                    file,
                    sha256,
                    bytes: bytes.parse().expect("preset download size bytes"),
                    context_tokens: context.parse().expect("preset context tokens"),
                    port: port.parse().expect("preset default port"),
                }
            })
            .collect()
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}/v1", self.port)
    }

    fn revision(&self) -> String {
        format!("{} sha256:{}", self.file, self.sha256)
    }
}

fn local_model_setup(endpoints: &[crate::model_calls::Endpoint]) -> String {
    use std::fmt::Write;

    let mut html = String::from(
        "<details class='model-add'><summary>Install a local model</summary><p class='provider-description'>Run the command from the Control checkout on the machine running Control. It requires Nix and downloads the model separately. Once it is running, add the endpoint here. Use New model if you changed the alias, port, or context size.</p><div class='model-list'>",
    );
    for preset in LocalPreset::all() {
        let size = preset.bytes as f64 / 1e9;
        let id = crate::escape(preset.id);
        let name = crate::escape(preset.name);
        let url = preset.url();
        let revision = crate::escape(&preset.revision());
        let _ = write!(
            html,
            "<section class='model-row model-preset'><div class='model-name'><strong>{name} · {size:.1} GB</strong><code class='model-provider'>nix run .#inference -- --preset {id}</code></div>"
        );
        let already_added = endpoints
            .iter()
            .any(|model| model.id == preset.id || (model.url == url && model.model == preset.id));
        if already_added {
            html.push_str("<span class='model-provider'>Added</span>");
        } else {
            let _ = write!(
                html,
                "<form method='post' action='/providers'><input type='hidden' name='action' value='text-add'><input type='hidden' name='id' value='{id}'><input type='hidden' name='model' value='{id}'><input type='hidden' name='url' value='{}'><input type='hidden' name='revision' value='{revision}'><input type='hidden' name='context_tokens' value='{}'><input type='hidden' name='output_tokens' value='1024'><input type='hidden' name='input_bytes' value='28000'><input type='hidden' name='output_bytes' value='8192'><input type='hidden' name='timeout_seconds' value='1800'><input type='hidden' name='tools' value='on'><button class='provider-secondary'>Add running endpoint</button></form>",
                crate::escape(&url),
                preset.context_tokens,
            );
        }
        html.push_str("</section>");
    }
    html.push_str("</div></details>");
    html
}

/// Fields shared by the add and edit forms, so both are parsed and validated alike.
/// Editing keeps the name (chats and the compactor refer to it) and the adapter.
fn text_fields(model: Option<&crate::model_calls::Endpoint>, local: bool) -> String {
    let value = |f: fn(&crate::model_calls::Endpoint) -> String, default: &str| {
        model.map_or_else(|| default.to_owned(), |m| crate::escape(&f(m)))
    };
    let endpoint = model.is_none_or(|m| m.cli.is_none());
    let mut html = String::from("<div class='provider-fields'>");
    if model.is_none() {
        // A new local model is always an endpoint; a summary model may also be a hosted CLI.
        if local {
            html.push_str("<input type='hidden' name='adapter' value='endpoint'>");
        } else {
            html.push_str("<label>Adapter<select name='adapter'><option value='endpoint'>Local endpoint</option>");
            for backend in crate::backend::Backend::hosted() {
                html.push_str(&format!(
                    "<option value='{}'>{} CLI</option>",
                    backend.id(),
                    backend.agent().name()
                ));
            }
            html.push_str("</select></label>");
        }
        html.push_str("<label>Name<input name='id' required maxlength='100' placeholder='qwen-local'></label>");
    }
    html.push_str(&format!(
        "<label>Model ID or server alias<input name='model' required maxlength='100' value='{}'></label>",
        value(|m| m.model.clone(), "")
    ));
    if endpoint {
        html.push_str(&format!(
            "<label>Private endpoint{}<input name='url' placeholder='http://127.0.0.1:8081/v1' value='{}'></label>",
            if model.is_none() && !local {
                " (leave empty for CLI)"
            } else {
                ""
            },
            value(|m| m.url.clone(), "")
        ));
    }
    html.push_str(&format!(concat!("<label>Weights/runtime revision<input name='revision' required maxlength='256' value='{}'></label>",
        "<label>Declared context tokens<input name='context_tokens' type='number' min='1024' value='{}'></label><label>Output token reserve<input name='output_tokens' type='number' min='1' value='{}'></label>",
        "<label>Input byte ceiling<input name='input_bytes' type='number' min='1' max='1048576' value='{}'></label><label>Output byte ceiling<input name='output_bytes' type='number' min='1' max='65536' value='{}'></label>",
        "<label>Request timeout seconds<input name='timeout_seconds' type='number' min='1' max='86400' value='{}'></label></div>"),
        value(|m| m.revision.clone(), ""), value(|m| m.limits.context_tokens.to_string(), "32768"), value(|m| m.limits.output_tokens.to_string(), "1024"),
        value(|m| m.limits.input_bytes.to_string(), "28000"), value(|m| m.limits.output_bytes.to_string(), "8192"), value(|m| m.timeout_seconds.to_string(), "1800")));
    if endpoint {
        let current = model.map(|m| m.thinking).unwrap_or_default();
        html.push_str("<div class='provider-fields'><label>Thinking in agent turns<select name='thinking'>");
        for level in control_ai::model::Thinking::ALL {
            html.push_str(&format!(
                "<option value='{0}'{1}>{0}</option>",
                level.name(),
                if level == current { " selected" } else { "" }
            ));
        }
        html.push_str("</select><small>For reasoning models (Qwen3 family). Control adapts it per step around this level; at most half the output reserve goes to thinking. Summaries never think.</small></label></div>");
        html.push_str(&format!("<label class='summary-toggle'><input name='tools' type='checkbox'{}><span><strong>Serves tool calls</strong><small>Local endpoint only. Declares OpenAI-style tool calls (llama.cpp <code>--jinja</code>): the model is then listed under Agent models, can be the default, and is selectable as <code>local:NAME</code>.</small></span></label>", if local || model.is_some_and(|m| m.tools) { " checked" } else { "" }));
    }
    html
}
fn render_memory(page: &Page) -> String {
    let mut html = String::new();
    html.push_str("<section class='provider-section' aria-labelledby='compaction-heading'><h3 id='compaction-heading'>Memory Tree model</h3><p class='provider-description'>Zipper-style memory: recent turns stay verbatim at the focus, older history folds into fixed summary blocks that get coarser with distance. Opt in per DM; originals stay recallable in the Memory Tree.</p><form class='compaction-settings' method='post' action='/providers'><input type='hidden' name='action' value='compaction'>");
    html.push_str(&format!("<label class='summary-toggle'><input name='enabled' type='checkbox'{}><span><strong>Automatic summaries</strong><small>Use Control compaction for the DMs listed below.</small></span></label><div class='provider-fields'><label>Summary model<select name='model'><option value=''>Select a summary model</option>",if page.settings.enabled {" checked"}else{""}));
    for model in &page.endpoints {
        html.push_str(&format!(
            "<option value='{}'{}>{}</option>",
            crate::escape(&model.id),
            if Some(&model.id) == page.settings.model.as_ref() {
                " selected"
            } else {
                ""
            },
            crate::escape(&model.id)
        ));
    }
    html.push_str(&format!("</select></label><label>DMs to summarize<input name='chats' maxlength='8192' placeholder='c-example c-another' value='{}'><small>Space-separated DM IDs. Empty means none.</small></label></div>",crate::escape(&page.settings.chats.join(" "))));
    html.push_str(&format!("<details class='compaction-advanced'><summary>Advanced window settings</summary><div class='provider-fields'><label>Recent entries kept verbatim<input name='recent_entries' type='number' min='1' max='128' value='{}'></label><label>Leaf chunk entries (power of two)<input name='leaf_entries' type='number' min='1' max='64' value='{}'></label><label>History byte budget<input name='history_bytes' type='number' min='1024' max='262144' value='{}'></label></div><p class='provider-description'>Input is conservatively byte-bounded using declared context/output limits. Requests exceeding capacity fail visibly.</p></details><p class='provider-description'>Inspect and edit a DM's Memory Tree at <code>/dm/ID/memory</code>, or use <code>/compact</code> in the TUI.</p><div class='provider-actions'><button class='primary'>Save compaction settings</button></div></form></section>", page.settings.recent_entries,page.settings.leaf_entries,page.settings.history_bytes));
    html
}
fn save_text(
    runtime: &mut crate::runtime::Runtime,
    fields: &HashMap<String, String>,
    save: impl FnOnce(&crate::runtime::Runtime) -> std::io::Result<()>,
) -> Result<(), &'static str> {
    let mut models = runtime.compaction.models.clone();
    let mut settings = runtime.compaction.settings.clone();
    let get = |name| fields.get(name).map(String::as_str).unwrap_or("");
    // Add and edit parse the same fields; edit keeps the entry's name and adapter.
    let parse = |id: &str, cli| -> Result<crate::model_calls::Endpoint, &'static str> {
        Ok(crate::model_calls::Endpoint {
            id: id.into(),
            model: get("model").trim().into(),
            url: get("url").trim().into(),
            revision: get("revision").into(),
            cli,
            limits: control_ai::model::Limits {
                context_tokens: get("context_tokens").parse().map_err(|_| "Invalid context size")?,
                output_tokens: get("output_tokens").parse().map_err(|_| "Invalid output size")?,
                input_bytes: get("input_bytes").parse().map_err(|_| "Invalid input byte ceiling")?,
                output_bytes: get("output_bytes").parse().map_err(|_| "Invalid output byte ceiling")?,
            },
            timeout_seconds: get("timeout_seconds").parse().map_err(|_| "Invalid request timeout")?,
            tools: fields.contains_key("tools"),
            thinking: match get("thinking") {
                "" => Default::default(),
                name => control_ai::model::Thinking::parse(name).ok_or("Unknown thinking level")?,
            },
        })
    };
    match get("action") {
        "text-add" => {
            let cli = match get("adapter") {
                "" | "endpoint" => None,
                id => Some(hosted(id).ok_or("Unknown text adapter")?),
            };
            models.push(parse(get("id"), cli)?);
        }
        "text-edit" => {
            let index = models
                .iter()
                .position(|m| m.id == get("id"))
                .ok_or("This model changed. Reload the list.")?;
            models[index] = parse(get("id"), models[index].cli)?;
        }
        "text-remove" => {
            models.retain(|m| m.id != get("id"));
        }
        "compaction" => {
            let chats: Vec<String> = get("chats").split_whitespace().map(str::to_owned).collect();
            // `/memory off` opt-outs are kept unless the form now lists the DM.
            let opted_out = settings
                .opted_out
                .iter()
                .filter(|id| !chats.contains(id))
                .cloned()
                .collect();
            settings = crate::compaction::Settings {
                enabled: fields.contains_key("enabled"),
                model: (!get("model").is_empty()).then(|| get("model").to_owned()),
                chats,
                opted_out,
                recent_entries: get("recent_entries").parse().map_err(|_| "Invalid recent window")?,
                leaf_entries: get("leaf_entries").parse().map_err(|_| "Invalid leaf size")?,
                history_bytes: get("history_bytes").parse().map_err(|_| "Invalid history budget")?,
            };
        }
        _ => return Err("Unknown model action"),
    }
    if models.iter().enumerate().any(|(at, m)| {
        models[..at]
            .iter()
            .any(|other| other.id != m.id && same_target(other, m))
    }) {
        return Err(
            "Another entry already uses this endpoint and model ID. Edit that entry instead: one entry serves summaries, generation and agent turns.",
        );
    }
    let default = Model::captured(runtime.backend, runtime.configured_model());
    if default.backend == crate::backend::Backend::Local && !local_default(&models, &default) {
        return Err(LOCAL_DEFAULT);
    }
    apply_text(runtime, models, settings, save)
}
/// Compaction settings changed by a chat command (`/memory on|off`), through
/// the same validation, save and rollback as the Models page.
pub(crate) fn save_compaction(
    runtime: &mut crate::runtime::Runtime,
    settings: crate::compaction::Settings,
    save: impl FnOnce(&crate::runtime::Runtime) -> std::io::Result<()>,
) -> Result<(), &'static str> {
    let models = runtime.compaction.models.clone();
    apply_text(runtime, models, settings, save)
}
fn apply_text(
    runtime: &mut crate::runtime::Runtime,
    models: Vec<crate::model_calls::Endpoint>,
    settings: crate::compaction::Settings,
    save: impl FnOnce(&crate::runtime::Runtime) -> std::io::Result<()>,
) -> Result<(), &'static str> {
    validate_text(&models, &settings)
        .map_err(|_| "Invalid model/window settings: check endpoint, limits, unique names and selected model")?;
    let previous_models = std::mem::replace(&mut runtime.compaction.models, models);
    let previous_settings = std::mem::replace(&mut runtime.compaction.settings, settings);
    if save(runtime).is_err() {
        runtime.compaction.models = previous_models;
        runtime.compaction.settings = previous_settings;
        return Err("Could not confirm model settings were saved; reload before retrying");
    }
    runtime.compaction.changed();
    crate::worker::wake();
    Ok(())
}
pub fn save_with(
    runtime: &mut crate::runtime::Runtime,
    fields: &HashMap<String, String>,
    save: impl FnOnce(&crate::runtime::Runtime) -> std::io::Result<()>,
) -> Result<(), &'static str> {
    if fields
        .get("action")
        .is_some_and(|a| a.starts_with("text-") || a == "compaction")
    {
        return save_text(runtime, fields, save);
    }
    let action = fields.get("action").map(String::as_str).unwrap_or("use");
    let local = action == "select"
        && fields
            .get("provider")
            .is_some_and(|id| id == crate::backend::Backend::Local.id());
    let backend = if local {
        Some(crate::backend::Backend::Local)
    } else {
        fields.get("provider").and_then(|id| hosted(id))
    }
    .ok_or("This provider adapter is not connected. The model was not changed.")?;
    let model = fields.get("model").map(|s| s.trim()).unwrap_or("");
    if !crate::usage::valid_model(model) {
        return Err("Enter a model ID of 1–100 letters, digits, dots, hyphens, underscores, colons or slashes.");
    }
    let entry = Model {
        backend,
        model: model.to_owned(),
        ..Default::default()
    };
    let mut models = configured(runtime);
    let mut selected = Model {
        backend: runtime.backend,
        model: runtime.configured_model(),
        ..Default::default()
    };
    match action {
        "capacity" => {
            let index = models
                .iter()
                .position(|m| m.same(&entry))
                .ok_or("Model is not configured")?;
            let context = fields.get("context_tokens").map(|s| s.trim()).unwrap_or("");
            models[index].capacity = if context.is_empty() {
                None
            } else {
                let capacity = control_context::turn_context::Capacity {
                    context_tokens: context.parse().map_err(|_| "Invalid context size")?,
                    output_tokens: fields
                        .get("output_tokens")
                        .and_then(|s| s.parse().ok())
                        .ok_or("Invalid output reserve")?,
                    overhead_tokens: fields
                        .get("overhead_tokens")
                        .and_then(|s| s.parse().ok())
                        .ok_or("Invalid provider/tool reserve")?,
                };
                if capacity.input_bytes().is_none() {
                    return Err("Context capacity must exceed output and provider/tool reserves");
                }
                Some(capacity)
            };
        }
        "select" => {
            if local && !local_default(&runtime.compaction.models, &entry) {
                return Err("This local model no longer serves tool calls. Reload the list.");
            }
            if !local && !models.iter().any(|m| m.same(&entry)) {
                return Err("This model is no longer configured. Reload the list.");
            }
            selected = entry;
        }
        "add" => {
            if models.iter().any(|m| m.same(&entry)) {
                return Err("This model is already configured.");
            }
            models.push(entry);
        }
        "edit" => {
            let old = Model {
                backend,
                model: fields.get("old_model").cloned().unwrap_or_default(),
                ..Default::default()
            };
            let Some(index) = models.iter().position(|m| m.same(&old)) else {
                return Err("This model changed. Reload the list.");
            };
            if !old.same(&entry) && models.iter().any(|m| m.same(&entry)) {
                return Err("This model is already configured.");
            }
            if selected.same(&old) {
                selected = entry.clone();
            }
            models[index] = Model {
                capacity: if old.same(&entry) { models[index].capacity } else { None },
                ..entry
            };
        }
        "use" => {
            // Compatibility with existing local forms.
            if !models.iter().any(|m| m.same(&entry)) {
                models.push(entry.clone());
            }
            selected = entry;
        }
        _ => return Err("Unknown model action."),
    }
    if models.len() > 64 {
        return Err("At most 64 models can be configured.");
    }
    let previous = runtime.model.replace(selected.model);
    let previous_backend = std::mem::replace(&mut runtime.backend, selected.backend);
    let previous_models = std::mem::replace(&mut runtime.models, models);
    if save(runtime).is_err() {
        runtime.model = previous;
        runtime.backend = previous_backend;
        runtime.models = previous_models;
        return Err("Could not confirm the model setting was saved. Reload settings before retrying.");
    }
    Ok(())
}
#[cfg(test)]
mod tests;
/// Clears an account's cooldown from the page; its held turns may start.
pub(crate) fn clear_account(
    runtime: &mut crate::runtime::Runtime,
    fields: &HashMap<String, String>,
) -> Result<(), &'static str> {
    let backend = fields
        .get("provider")
        .and_then(|id| hosted(id))
        .ok_or("Unknown backend")?;
    let name = fields
        .get("account")
        .and_then(|name| crate::accounts::AccountName::try_from(name.as_str()).ok())
        .ok_or("Unknown account")?;
    accounts::clear(runtime, backend, &name);
    crate::worker::wake();
    Ok(())
}
