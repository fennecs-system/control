//! The command line: each subcommand, or `serve`.
use crate::{
    access, backend, config, doctor, federation, github, identity, logins, mcp_stdio, model_calls, packages, providers,
    server, storage, worker,
};
use control_discord::bridge as discord_bridge;

/// Runs the command `args` names (`std::env::args`, program name first).
pub fn run(args: &[String]) -> std::io::Result<()> {
    crate::secrets_cli::disable_core_dumps();
    // The one execution model: every concurrent start below runs on it.
    let spawner = control_effect::spawn::Spawner::new(std::sync::Arc::new(control_effect::threads::Threads));
    if args.get(1).is_some_and(|s| s == "accounts") {
        return providers::accounts::command(&args[2..]);
    }
    if args.get(1).is_some_and(|s| s == "models") {
        return model_calls::command(&spawner, &args[2..]);
    }
    // `control codex|claude|grok|antigravity login|check [--account NAME]`.
    let backend_command = [
        (
            backend::Backend::Codex,
            control_codex::command as fn(control_agent::Command<'_>) -> std::io::Result<()>,
        ),
        (backend::Backend::Claude, control_claude::command),
        (backend::Backend::Antigravity, control_antigravity::command),
        (backend::Backend::Grok, control_grok::command),
    ]
    .into_iter()
    .find(|(backend, _)| args.get(1).is_some_and(|s| s == backend.id()));
    if let Some((backend, command)) = backend_command {
        return logins::command(&spawner, backend, &args[2..], command);
    }
    if args.get(1).is_some_and(|s| s == "--version") {
        if args.get(2).is_some_and(|s| s == "--json") {
            println!(
                "{}",
                serde_json::to_string(&crate::build_info::current()).map_err(std::io::Error::other)?
            );
            return Ok(());
        }
        println!(
            "control {} · {}-{}",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::ARCH,
            std::env::consts::OS
        );
        return Ok(());
    }
    if args.get(1).is_some_and(|s| s == "secrets") {
        return crate::secrets_cli::command(&args[2..]);
    }
    if args.get(1).is_some_and(|s| s == "tool") {
        match ToolCommand::parse(&args[2..])? {
            ToolCommand::Discover(discovery) => {
                let tools = control_client::Hive::connect_configured()?.rpc("tools/list", serde_json::json!({}))?;
                println!("{}", discovery.render(&tools)?);
            }
            ToolCommand::Call { name, arguments } => {
                let value = control_client::Hive::connect_configured()?.tool(name, arguments)?;
                println!(
                    "{}",
                    serde_json::to_string_pretty(&value).map_err(std::io::Error::other)?
                );
            }
        }
        return Ok(());
    }
    if args.get(1).is_some_and(|s| s == "google") {
        let (name, arguments) = control_client::integrations::request("google", &args[2..].join(" "))?;
        let value = control_client::Hive::connect_configured()?.tool(name, arguments)?;
        println!(
            "{}",
            serde_json::to_string_pretty(&value).map_err(std::io::Error::other)?
        );
        return Ok(());
    }
    if args.get(1).is_some_and(|s| s == "prune") {
        return crate::cleanup::cli_prune(&args[2..]);
    }
    if args.get(1).is_some_and(|s| s == "chat") {
        return crate::cleanup::cli_chat(&args[2..]);
    }
    if args.get(1).is_some_and(|s| s == "doctor") {
        return doctor::run(&spawner);
    }
    if args.get(1).is_some_and(|s| s == "discord") {
        discord_bridge::command(&spawner, &args[1..]);
        return Ok(());
    }
    if args.get(1).is_some_and(|s| s == "federation") {
        return federation::run(&args[2..]);
    }
    if args.get(1).is_some_and(|s| s == "mcp") {
        return mcp_stdio::run(&spawner, &args[2..]);
    }
    if args.get(1).is_some_and(|s| s == "browser") {
        return mcp_stdio::browser_cli(&args[2..]);
    }
    if args.get(1).is_some_and(|s| s == "github") {
        return github::cli(&args[2..]);
    }
    if args.get(1).is_some_and(|s| s == "package") {
        // A client of the running server, so it lives with the other client entry points.
        let (tool, arguments) = packages::cli_request(&args[2..])?;
        let result = control_client::Hive::connect_configured()?.tool(tool, arguments)?;
        println!("{}", serde_json::to_string_pretty(&result).unwrap_or_default());
        return Ok(());
    }
    if args.get(1).is_some_and(|s| s == "apply") {
        let mut path: Option<&str> = None;
        let mut dry_run = false;
        for arg in &args[2..] {
            if arg == "--dry-run" {
                dry_run = true;
            } else if !arg.starts_with('-') && path.is_none() {
                path = Some(arg.as_str());
            } else {
                return Err(std::io::Error::other("Usage: control apply FILE [--dry-run]"));
            }
        }
        let file = path.ok_or_else(|| std::io::Error::other("Usage: control apply FILE [--dry-run]"))?;
        let meta = std::fs::metadata(file)?;
        if meta.len() > 256 * 1024 {
            return Err(std::io::Error::other("Blueprint file exceeds 256 KiB limit."));
        }
        let text = std::fs::read_to_string(file)?;
        let blueprint: serde_json::Value = serde_json::from_str(&text)
            .map_err(|err| std::io::Error::other(format!("Invalid blueprint JSON: {err}")))?;
        let args = serde_json::json!({"dry_run": dry_run, "blueprint": blueprint});
        let result = control_client::Hive::connect_configured()?.tool("control.factory.apply", args)?;
        println!(
            "{}",
            serde_json::to_string_pretty(&result).map_err(std::io::Error::other)?
        );
        return Ok(());
    }
    if args.get(1).is_some_and(|s| s == "--help" || s == "help") {
        println!(
            "control [serve | tui | mcp | discord | doctor | config | open | browser | federation | package]\nserve: local web/MCP server on CONTROL_ADDR (default 127.0.0.1:8080)\ntui: Rust terminal client\nmcp [--root DIRECTORY]: local tools for an external harness\nmcp --chat: drive chats as the local operator from an external harness\ndiscord --enable: listen to this node's configured DMs\ndoctor: offline prerequisites; no model calls\nconfig init | path: initialize or locate personal configuration\nopen: sign in to the local website\nbrowser capture FILE [WIDTH HEIGHT]: offline Nix Firefox capture\nfederation help: signed offline lens exchange\npackage import | revoke | list | show: admit and inspect reusable tool packages
apply FILE [--dry-run]: plan or apply a declarative factory blueprint of rooms and bots\n--check-worker: one authenticated sandbox test (uses model usage)\n--version [--json]: version, platform and optional build identification"
        );
        println!(
            "codex login --account NAME | check: container device login for a named Codex account, or the offline isolation check and each account's sign-in\nclaude login | check [--account NAME]: container login or offline tool isolation check\ngrok login | check [--account NAME]: the same for Grok Build\nantigravity login | check [--account NAME]: the same for the Antigravity CLI\naccounts list | add BACKEND NAME [--kind K] [--cap N] [--label TEXT] [--disabled] | remove BACKEND NAME | default BACKEND NAME | clear BACKEND NAME: a backend's named accounts (accounts.json)\nconfig init [--provider codex|claude|grok|antigravity] [--source-root PATH]: initialize private configuration without replacing saved choices\nconfig path: show the node configuration directory\n--bind-discord LABEL ID: bind a configured principal locally"
        );
        println!("open --link: print a one-use local browser sign-in link");
        println!(
            "tool NAME [JSON]: call a tool; tool --list [--json]: discover tools; tool --schema NAME: print a tool's JSON schema"
        );
        println!(
            "secrets init --recovery-out PATH | add NAME --tier TIER [--replace] | list | remove NAME | retier NAME --tier TIER | rekey: the encrypted vault; values come from stdin or a hidden prompt and are never printed"
        );
        println!("github configure: bind improvement PR publication to a repository and private credential reference");
        println!("github allow-checkout OWNER/REPO --secret NAME: bind private checkout to a vault entry");
        println!(
            "prune [--delete-chats] [--dry-run]: reclaim orphaned run workspaces, artifacts, checkpoints and history (preserves knowledge & images)"
        );
        println!("chat delete CHAT_ID [--keep-children]: delete a non-active DM and reclaim its unused disk files");
        println!("{}", control_client::integrations::USAGE);
        return Ok(());
    }
    let addr = config::server_addr();
    let socket: std::net::SocketAddr = addr.parse().map_err(|_| {
        std::io::Error::other(format!(
            "CONTROL_ADDR must be a loopback IP:port, such as 127.0.0.1:8080; got {addr:?}"
        ))
    })?;
    if !socket.ip().is_loopback() {
        return Err(std::io::Error::other(
            "Control currently requires a loopback bind address.",
        ));
    }
    if args.get(1).is_some_and(|s| s == "tui") {
        #[cfg(feature = "tui")]
        return control_tui::terminal::run(&spawner);
        #[cfg(not(feature = "tui"))]
        return Err(std::io::Error::other(
            "This server build excludes the terminal UI; use a Control build with the tui feature.",
        ));
    }
    if args.get(1).is_some_and(|s| s == "config") {
        let directory = config::directory().map_err(std::io::Error::other)?;
        match args.get(2).map(String::as_str) {
            Some("path") => println!("{}", directory.display()),
            Some("init") => {
                let (provider, source_root) = providers::initialization_options(&args[3..])?;
                config::initialize(include_bytes!("../assets/discord-access.example.json"))?;
                storage::initialize()?;
                if let Some(source_root) = source_root {
                    config::initialize_source_root(&source_root)?;
                }
                if let Some(provider) = provider {
                    providers::initialize(provider)?;
                }
                println!("Private node configuration ready in {}", directory.display());
            }
            _ => {
                return Err(std::io::Error::other("Use control config init or control config path"));
            }
        }
        return Ok(());
    }
    if args
        .get(1)
        .is_some_and(|s| s != "serve" && s != "open" && !s.starts_with("--"))
    {
        return Err(std::io::Error::other("Unknown command. Use control --help."));
    }
    if args.get(1).is_some_and(|s| s == "--check-worker") {
        storage::initialize()?;
        return worker::check(&spawner);
    }
    if args.get(1).is_some_and(|a| a == "--discord-channel") {
        return Err(std::io::Error::other(
            "Server-channel access is disabled. Control is DM-only.",
        ));
    }
    if args.get(1).is_some_and(|s| s == "open") {
        return access::command(&args[2..]);
    }
    if args.get(1).is_some_and(|s| s == "--bind-discord") {
        let result = (|| -> Result<(), &'static str> {
            let mut policy = identity::Policy::load()?;
            policy.bind(
                args.get(2).ok_or("Missing principal label")?,
                args.get(3).ok_or("Missing Discord ID")?.parse()?,
            )?;
            policy.save()
        })();
        return result.map_err(std::io::Error::other);
    }
    if args.get(1).is_some_and(|s| s != "serve") {
        return Err(std::io::Error::other("Unknown command. Use control --help."));
    }
    server::serve(&spawner, &addr)
}

enum ToolCommand<'a> {
    Discover(ToolDiscovery<'a>),
    Call {
        name: &'a str,
        arguments: serde_json::Value,
    },
}
impl<'a> ToolCommand<'a> {
    fn parse(args: &'a [String]) -> std::io::Result<Self> {
        if args.first().is_some_and(|s| s.starts_with("--")) {
            return ToolDiscovery::parse(args).map(Self::Discover);
        }
        match args {
            [name] => Ok(Self::Call {
                name,
                arguments: serde_json::json!({}),
            }),
            [name, raw] => {
                let arguments: serde_json::Value =
                    serde_json::from_str(raw).map_err(|_| std::io::Error::other("Expected a JSON object."))?;
                if !arguments.is_object() {
                    return Err(std::io::Error::other("Expected a JSON object."));
                }
                Ok(Self::Call { name, arguments })
            }
            _ => Err(std::io::Error::other(
                "control tool NAME [JSON] | --list [--json] | --schema NAME",
            )),
        }
    }
}

enum ToolDiscovery<'a> {
    List { json: bool },
    Schema(&'a str),
}
impl<'a> ToolDiscovery<'a> {
    fn parse(args: &'a [String]) -> std::io::Result<Self> {
        match args {
            [list] if list == "--list" => Ok(Self::List { json: false }),
            [list, json] if list == "--list" && json == "--json" => Ok(Self::List { json: true }),
            [schema, name] if schema == "--schema" => Ok(Self::Schema(name)),
            _ => Err(std::io::Error::other("control tool --list [--json] | --schema NAME")),
        }
    }
    fn render(&self, result: &serde_json::Value) -> std::io::Result<String> {
        let tools = result["tools"]
            .as_array()
            .ok_or_else(|| std::io::Error::other("Missing tools list."))?;
        match self {
            Self::List { json: true } => serde_json::to_string_pretty(tools).map_err(std::io::Error::other),
            Self::List { json: false } => Ok(tools
                .iter()
                .map(|tool| {
                    let name = tool["name"].as_str().unwrap_or_default();
                    let description = tool["description"]
                        .as_str()
                        .unwrap_or_default()
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ");
                    format!("{name}\t{description}")
                })
                .collect::<Vec<_>>()
                .join("\n")),
            Self::Schema(name) => {
                let tool = tools
                    .iter()
                    .find(|tool| tool["name"].as_str() == Some(*name))
                    .ok_or_else(|| std::io::Error::other(format!("Unknown tool: {name}")))?;
                let schema = tool
                    .get("inputSchema")
                    .ok_or_else(|| std::io::Error::other("Missing tool schema."))?;
                serde_json::to_string_pretty(schema).map_err(std::io::Error::other)
            }
        }
    }
}

#[cfg(test)]
mod tests;
