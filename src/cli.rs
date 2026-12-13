//! The command line: structured global option parsing, thin MCP-backed
//! operator subcommands (`status`, `gate`, `bots`, `rooms`, `knowledge`,
//! `runs`, `limits`, `tool`, `apply`, `package`, `google`, `mcp`, `tui`), and
//! local node administration (`serve`, `open`, `config`, `doctor`, `secrets`).
use crate::{
    access, backend, config, doctor, federation, github, identity, logins, mcp_stdio, model_calls, packages, providers,
    server, storage, worker,
};
use control_client::{Hive, ServerAddress};
use serde_json::{Value, json};
use std::io;

/// Global flags accepted before the subcommand name.
#[derive(Debug, Default, PartialEq, Eq)]
struct GlobalFlags {
    server: Option<String>,
    allow_lan: bool,
}
impl GlobalFlags {
    fn extract(args: &[String]) -> io::Result<(Self, &[String])> {
        let mut flags = Self::default();
        let mut rest = args.get(1..).unwrap_or(&[]);
        while let Some(first) = rest.first().map(String::as_str) {
            match first {
                "--server" => {
                    let value = rest
                        .get(1)
                        .ok_or_else(|| io::Error::other("Expected server origin after --server"))?;
                    flags.server = Some(value.clone());
                    rest = &rest[2..];
                }
                "--allow-lan" => {
                    flags.allow_lan = true;
                    rest = &rest[1..];
                }
                _ => break,
            }
        }
        Ok((flags, rest))
    }
    fn address(&self) -> io::Result<Option<ServerAddress>> {
        if self.server.is_none() && !self.allow_lan {
            return Ok(None);
        }
        ServerAddress::resolve_with_lan(self.server.as_deref(), self.allow_lan).map(Some)
    }
    fn connect(&self) -> io::Result<Hive> {
        match self.address()? {
            Some(addr) => Hive::connect(&addr),
            None => Hive::connect_configured(),
        }
    }
}

fn print_json(value: &Value) -> io::Result<()> {
    println!("{}", serde_json::to_string_pretty(value).map_err(io::Error::other)?);
    Ok(())
}

/// Runs the command `args` names (`std::env::args`, program name first).
pub fn run(args: &[String]) -> io::Result<()> {
    crate::secrets_cli::disable_core_dumps();
    // The one execution model: every concurrent start below runs on it.
    let spawner = control_effect::spawn::Spawner::new(std::sync::Arc::new(control_effect::threads::Threads));
    let (global, rest) = GlobalFlags::extract(args)?;
    let command = rest.first().map(String::as_str);
    let tail = rest.get(1..).unwrap_or(&[]);

    if let Some(sub) = command {
        let backend_command = [
            (
                backend::Backend::Codex,
                control_codex::command as fn(control_agent::Command<'_>) -> io::Result<()>,
            ),
            (backend::Backend::Claude, control_claude::command),
            (backend::Backend::Antigravity, control_antigravity::command),
            (backend::Backend::Grok, control_grok::command),
        ]
        .into_iter()
        .find(|(backend, _)| sub == backend.id());
        if let Some((backend, handler)) = backend_command {
            return logins::command(&spawner, backend, tail, handler);
        }
    }

    match command {
        Some("accounts") => providers::accounts::command(tail),
        Some("models") => match tail.first().map(String::as_str) {
            Some("list") => {
                let (tool, arguments) = parse_models_list_command(&tail[1..])?;
                let value = global.connect()?.tool(tool, arguments)?;
                print_json(&value)
            }
            _ => model_calls::command(&spawner, tail),
        },
        Some("--version") => {
            if tail.first().is_some_and(|s| s == "--json") {
                println!(
                    "{}",
                    serde_json::to_string(&crate::build_info::current()).map_err(io::Error::other)?
                );
            } else {
                println!(
                    "control {} · {}-{}",
                    env!("CARGO_PKG_VERSION"),
                    std::env::consts::ARCH,
                    std::env::consts::OS
                );
            }
            Ok(())
        }
        Some("secrets") => crate::secrets_cli::command(tail),
        Some("tools") => {
            let discovery = match tail {
                [] => ToolDiscovery::List { json: false },
                [flag] if flag == "--json" => ToolDiscovery::List { json: true },
                _ => return Err(io::Error::other("control tools [--json]")),
            };
            let tools = global.connect()?.rpc("tools/list", json!({}))?;
            println!("{}", discovery.render(&tools)?);
            Ok(())
        }
        Some("tool") => match ToolCommand::parse(tail)? {
            ToolCommand::Discover(discovery) => {
                let tools = global.connect()?.rpc("tools/list", json!({}))?;
                println!("{}", discovery.render(&tools)?);
                Ok(())
            }
            ToolCommand::Call { name, arguments } => {
                let value = global.connect()?.tool(name, arguments)?;
                print_json(&value)
            }
        },
        Some("status") => {
            let mut hive = global.connect()?;
            let status = json!({
                "chats": hive.tool("control_chats_list", json!({"limit": 20}))?,
                "bots": hive.tool("control_bots_list", json!({}))?,
                "gates": hive.tool("control_gates_list", json!({}))?,
                "runs": hive.tool("control_runs_list", json!({"limit": 10}))?,
                "limits": hive.tool("control_limits_read", json!({}))?,
                "accounts": hive.tool("control_accounts_list", json!({}))?,
            });
            print_json(&status)
        }
        Some("gate") => {
            let (tool, arguments) = parse_gate_command(tail)?;
            let value = global.connect()?.tool(tool, arguments)?;
            print_json(&value)
        }
        Some("bots") => {
            let (tool, arguments) = parse_bots_command(tail)?;
            let value = global.connect()?.tool(tool, arguments)?;
            print_json(&value)
        }
        Some("rooms") => {
            let (tool, arguments) = parse_rooms_command(tail)?;
            let value = global.connect()?.tool(tool, arguments)?;
            print_json(&value)
        }
        Some("knowledge") => {
            let (tool, arguments) = parse_knowledge_command(tail)?;
            let value = global.connect()?.tool(tool, arguments)?;
            print_json(&value)
        }
        Some("runs") => {
            let (tool, arguments) = parse_runs_command(tail)?;
            let value = global.connect()?.tool(tool, arguments)?;
            print_json(&value)
        }
        Some("limits") => {
            let (tool, arguments) = parse_limits_command(tail)?;
            let value = global.connect()?.tool(tool, arguments)?;
            print_json(&value)
        }
        Some("usage") => {
            let (tool, arguments) = parse_usage_command(tail)?;
            let value = global.connect()?.tool(tool, arguments)?;
            print_json(&value)
        }
        Some("channels") => {
            let (tool, arguments) = parse_channels_command(tail)?;
            let value = global.connect()?.tool(tool, arguments)?;
            print_json(&value)
        }
        Some("google") => {
            let (name, arguments) = control_client::integrations::request("google", &tail.join(" "))?;
            let value = global.connect()?.tool(name, arguments)?;
            print_json(&value)
        }
        Some("prune") => crate::cleanup::cli_prune(tail),
        Some("chat") => crate::cleanup::cli_chat(tail),
        Some("doctor") => match tail {
            [] => doctor::run(&spawner, false),
            [flag] if flag == "--json" => doctor::run(&spawner, true),
            _ => Err(io::Error::other("Usage: control doctor [--json]")),
        },
        #[cfg(feature = "standard")]
        Some("discord") => {
            control_discord::bridge::command(&spawner, rest);
            Ok(())
        }
        Some("federation") => federation::run(tail),
        Some("mcp") => {
            let addr = global.address()?;
            mcp_stdio::run(&spawner, tail, addr.as_ref())
        }
        Some("browser") => mcp_stdio::browser_cli(tail),
        Some("github") => match tail.first().map(String::as_str) {
            Some("open-pr") => {
                let (tool, arguments) = parse_github_open_pr_command(&tail[1..])?;
                let value = global.connect()?.tool(tool, arguments)?;
                print_json(&value)
            }
            Some("dispatch") => {
                let (tool, arguments) = parse_github_dispatch_command(&tail[1..])?;
                let value = global.connect()?.tool(tool, arguments)?;
                print_json(&value)
            }
            Some("issues") => {
                let (tool, arguments) = parse_github_issues_command(&tail[1..])?;
                let value = global.connect()?.tool(tool, arguments)?;
                print_json(&value)
            }
            Some("issue") => {
                let (tool, arguments) = parse_github_issue_command(&tail[1..])?;
                let value = global.connect()?.tool(tool, arguments)?;
                print_json(&value)
            }
            _ => github::cli(tail),
        },
        Some("package") => {
            let (tool, arguments) = packages::cli_request(tail)?;
            let result = global.connect()?.tool(tool, arguments)?;
            print_json(&result)
        }
        Some("lambda") => {
            let (tool, arguments) = parse_lambda_command(tail)?;
            let result = global.connect()?.tool(tool, arguments)?;
            print_json(&result)
        }
        Some("policy") => {
            let (tool, arguments) = parse_policy_command(tail)?;
            let result = global.connect()?.tool(tool, arguments)?;
            print_json(&result)
        }
        Some("hooks") => {
            let (tool, arguments) = parse_hooks_command(tail)?;
            let result = global.connect()?.tool(tool, arguments)?;
            print_json(&result)
        }
        Some("apply") => {
            let (path, dry_run, prune) = parse_apply_command(tail)?;
            let blueprint = crate::factory::bundle::load_blueprint_from_path(std::path::Path::new(path))?;
            let result = global.connect()?.tool(
                "control_factory_apply",
                json!({"dry_run": dry_run, "prune": prune, "blueprint": blueprint}),
            )?;
            print_json(&result)
        }
        Some("factory") => run_factory_command(&global, tail),
        Some("program") => {
            let (tool, arguments) = parse_program_command(tail)?;
            let result = global.connect()?.tool(tool, arguments)?;
            print_json(&result)
        }
        Some("--help" | "help") => {
            print_help();
            Ok(())
        }
        #[cfg(feature = "standard")]
        Some("tui") => control_tui::terminal::run(&spawner),
        #[cfg(not(feature = "standard"))]
        Some("tui" | "discord") => Err(io::Error::other("Use a standard Control build for this client.")),
        Some("web" | "open") if !cfg!(feature = "standard") => {
            Err(io::Error::other("Use a standard Control build for browser access."))
        }
        Some("web") => {
            let (listen, remote_flag, allow_lan) = parse_web_command(tail)?;
            let remote = ServerAddress::resolve_with_lan(
                remote_flag.or(global.server.as_deref()),
                allow_lan || global.allow_lan,
            )?;
            let cfg = control_web::proxy::Config::load(listen, remote)?;
            control_web::proxy::serve(&spawner, cfg)
        }
        Some("auth") => run_auth(tail, global.allow_lan),
        Some("config") => run_config(tail),
        Some("--check-worker") => {
            storage::initialize()?;
            worker::check(&spawner)
        }
        Some("--discord-channel") => Err(io::Error::other(
            "Use `control channels bind CHANNEL_ID --mode post_only|mention_only|respond_all` to bind a server channel.",
        )),
        Some("open") => access::command(tail),
        Some("--bind-discord") => {
            let result = (|| -> Result<(), &'static str> {
                let mut policy = identity::Policy::load()?;
                policy.bind(
                    tail.first().ok_or("Missing principal label")?,
                    tail.get(1).ok_or("Missing Discord ID")?.parse()?,
                )?;
                policy.save()
            })();
            result.map_err(io::Error::other)
        }
        None | Some("serve") => {
            let (addr, policy) = parse_serve_command(tail, global.allow_lan)?;
            server::serve(&spawner, &addr, policy)
        }
        Some(_) => Err(io::Error::other("Unknown command. Use control --help.")),
    }
}

fn parse_serve_command(args: &[String], global_allow_lan: bool) -> io::Result<(String, server::routes::Policy)> {
    let mut addr = config::server_addr();
    let mut allow_lan = global_allow_lan || ServerAddress::lan_env_enabled();
    let mut headless = !cfg!(feature = "standard");
    let mut allowed_origins: Vec<String> = std::env::var("CONTROL_ALLOWED_ORIGINS")
        .ok()
        .map(|raw| {
            raw.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--listen" => {
                addr = args
                    .get(i + 1)
                    .ok_or_else(|| io::Error::other("Expected IP:port after --listen"))?
                    .clone();
                i += 2;
            }
            "--allow-lan" => {
                allow_lan = true;
                i += 1;
            }
            "--headless" => {
                headless = true;
                i += 1;
            }
            "--allowed-origin" => {
                let origin = args
                    .get(i + 1)
                    .ok_or_else(|| io::Error::other("Expected origin URL after --allowed-origin"))?;
                allowed_origins.push(origin.clone());
                i += 2;
            }
            _ => {
                return Err(io::Error::other(
                    "Usage: control serve [--listen IP:PORT] [--allow-lan] [--allowed-origin ORIGIN] [--headless]",
                ));
            }
        }
    }
    let socket: std::net::SocketAddr = addr.parse().map_err(|_| {
        io::Error::other(format!(
            "CONTROL_ADDR / --listen must be an IP:port, such as 127.0.0.1:8080; got {addr:?}"
        ))
    })?;
    let ip = socket.ip();
    let valid_bind = if allow_lan {
        ip.is_loopback() || ip.is_unspecified() || control_client::address::is_private_lan_ip(ip)
    } else {
        ip.is_loopback()
    };
    if !valid_bind {
        return Err(io::Error::other(if allow_lan {
            "Refusing to bind plain HTTP to a public IP address. Bind to loopback, a private LAN IP, or 0.0.0.0 on a private network."
        } else {
            "Control requires a loopback bind address by default. Pass --allow-lan (or CONTROL_ALLOW_LAN=1) to serve on a private local network."
        }));
    }
    Ok((
        addr,
        server::routes::Policy {
            allow_lan,
            allowed_origins,
            headless,
        },
    ))
}

fn parse_web_command(args: &[String]) -> io::Result<(&str, Option<&str>, bool)> {
    let mut listen = "127.0.0.1:8081";
    let mut server: Option<&str> = None;
    let mut allow_lan = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--listen" => {
                listen = args
                    .get(i + 1)
                    .map(String::as_str)
                    .ok_or_else(|| io::Error::other("Expected IP:port after --listen"))?;
                i += 2;
            }
            "--server" => {
                server = Some(
                    args.get(i + 1)
                        .map(String::as_str)
                        .ok_or_else(|| io::Error::other("Expected server origin after --server"))?,
                );
                i += 2;
            }
            "--allow-lan" => {
                allow_lan = true;
                i += 1;
            }
            _ => {
                return Err(io::Error::other(
                    "Usage: control web [--listen 127.0.0.1:8081] [--server ORIGIN] [--allow-lan]",
                ));
            }
        }
    }
    Ok((listen, server, allow_lan))
}

fn connect_auth_in(
    config_dir: &std::path::Path,
    origin: &str,
    allow_lan: bool,
    token: &str,
) -> io::Result<ServerAddress> {
    let parsed = ServerAddress::parse_with_lan(origin, allow_lan).map_err(io::Error::other)?;
    let token = token.trim();
    if !control_client::credentials::valid_token(token) {
        return Err(io::Error::other(
            "Expected a 64-character hex operator session token on stdin.",
        ));
    }
    control_client::credentials::save_in(config_dir, &parsed, token)?;
    config::write_in(
        config_dir,
        control_client::address::CONFIG_FILE,
        parsed.to_string().as_bytes(),
    )
    .map_err(io::Error::other)?;
    Ok(parsed)
}

fn run_auth(args: &[String], global_allow_lan: bool) -> io::Result<()> {
    match args.first().map(String::as_str) {
        Some("connect") => {
            let origin = args
                .get(1)
                .ok_or_else(|| io::Error::other("Usage: control auth connect ORIGIN [--allow-lan]"))?;
            let allow_lan = global_allow_lan || args.iter().any(|a| a == "--allow-lan");
            let mut token = String::new();
            std::io::stdin().read_line(&mut token)?;
            let dir = config::directory().map_err(io::Error::other)?;
            let parsed = connect_auth_in(&dir, origin, allow_lan, &token)?;
            println!("Configured remote Control backend: {parsed}");
            Ok(())
        }
        _ => Err(io::Error::other(
            "Usage: control auth connect ORIGIN [--allow-lan] < operator-session",
        )),
    }
}

fn run_config(tail: &[String]) -> io::Result<()> {
    let directory = config::directory().map_err(io::Error::other)?;
    match tail {
        [cmd] if cmd == "path" => println!("{}", directory.display()),
        [cmd, flag] if cmd == "path" && flag == "--json" => {
            let state = config::state_directory().map_err(io::Error::other)?;
            print_json(&json!({
                "config": directory.display().to_string(),
                "state": state.display().to_string(),
            }))?;
        }
        [cmd, rest @ ..] if cmd == "init" => {
            let (provider, source_root) = providers::initialization_options(rest)?;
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
            return Err(io::Error::other(
                "Use control config init or control config path [--json]",
            ));
        }
    }
    Ok(())
}

fn parse_apply_command(args: &[String]) -> io::Result<(&str, bool, bool)> {
    const USAGE: &str = "Usage: control apply PATH [--dry-run] [--prune]";
    let mut path: Option<&str> = None;
    let mut dry_run = false;
    let mut prune = false;
    for arg in args {
        if arg == "--dry-run" {
            dry_run = true;
        } else if arg == "--prune" {
            prune = true;
        } else if !arg.starts_with('-') && path.is_none() {
            path = Some(arg.as_str());
        } else {
            return Err(io::Error::other(USAGE));
        }
    }
    let file = path.ok_or_else(|| io::Error::other(USAGE))?;
    Ok((file, dry_run, prune))
}

#[derive(Debug, PartialEq, Eq)]
enum FactoryCommand<'a> {
    Export { out: Option<&'a str>, dir: Option<&'a str> },
    Destroy { path: &'a str, dry_run: bool },
    Graph { search: Option<&'a str> },
}

fn parse_factory_command(args: &[String]) -> io::Result<FactoryCommand<'_>> {
    const USAGE: &str =
        "Usage: control factory export [--out FILE | --dir DIR] | destroy PATH [--dry-run] | graph [--search QUERY]";
    match args.first().map(String::as_str) {
        Some("export") => {
            let mut out = None;
            let mut dir = None;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--out" => {
                        out = Some(args.get(i + 1).ok_or_else(|| io::Error::other(USAGE))?.as_str());
                        i += 2;
                    }
                    "--dir" => {
                        dir = Some(args.get(i + 1).ok_or_else(|| io::Error::other(USAGE))?.as_str());
                        i += 2;
                    }
                    _ => return Err(io::Error::other(USAGE)),
                }
            }
            if out.is_some() && dir.is_some() {
                return Err(io::Error::other("Specify either --out FILE or --dir DIR, not both."));
            }
            Ok(FactoryCommand::Export { out, dir })
        }
        Some("destroy") => {
            let mut path = None;
            let mut dry_run = false;
            for arg in &args[1..] {
                if arg == "--dry-run" {
                    dry_run = true;
                } else if !arg.starts_with('-') && path.is_none() {
                    path = Some(arg.as_str());
                } else {
                    return Err(io::Error::other(USAGE));
                }
            }
            let path = path.ok_or_else(|| io::Error::other(USAGE))?;
            Ok(FactoryCommand::Destroy { path, dry_run })
        }
        Some("graph") => {
            let mut search = None;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--search" => {
                        search = Some(args.get(i + 1).ok_or_else(|| io::Error::other(USAGE))?.as_str());
                        i += 2;
                    }
                    _ => return Err(io::Error::other(USAGE)),
                }
            }
            Ok(FactoryCommand::Graph { search })
        }
        _ => Err(io::Error::other(USAGE)),
    }
}

fn parse_program_command(args: &[String]) -> io::Result<(&'static str, Value)> {
    const USAGE: &str = "Usage: control program submit FILE [--dry-run] | status [ID] | cancel ID [--node NODE] | splice ID SLOT FILE | signal ID NODE [--payload JSON] | remove ID";
    match args.first().map(String::as_str) {
        Some("submit") => {
            let mut file: Option<&str> = None;
            let mut dry_run = false;
            for arg in &args[1..] {
                if arg == "--dry-run" {
                    dry_run = true;
                } else if !arg.starts_with('-') && file.is_none() {
                    file = Some(arg.as_str());
                } else {
                    return Err(io::Error::other(USAGE));
                }
            }
            let file = file.ok_or_else(|| io::Error::other(USAGE))?;
            let bytes = control_config::read_regular(std::path::Path::new(file), 256 * 1024, false)
                .map_err(|err| io::Error::other(format!("Could not read program file '{file}': {err}")))?;
            let program: Value = serde_json::from_slice(&bytes)
                .map_err(|err| io::Error::other(format!("Invalid program JSON: {err}")))?;
            Ok((
                "control_program_submit",
                json!({"program": program, "dry_run": dry_run}),
            ))
        }
        Some("status") => match args.get(1) {
            None => Ok(("control_program_status", json!({}))),
            Some(id) if args.len() == 2 => Ok(("control_program_status", json!({"id": id}))),
            _ => Err(io::Error::other(USAGE)),
        },
        Some("cancel") => {
            let id = args.get(1).ok_or_else(|| io::Error::other(USAGE))?;
            let mut body = json!({"id": id, "action": "cancel"});
            let mut i = 2;
            while i < args.len() {
                if args[i] == "--node" {
                    let node = args.get(i + 1).ok_or_else(|| io::Error::other(USAGE))?;
                    body["node"] = json!(node);
                    i += 2;
                } else {
                    return Err(io::Error::other(USAGE));
                }
            }
            Ok(("control_program_control", body))
        }
        Some("splice") => {
            let id = args.get(1).ok_or_else(|| io::Error::other(USAGE))?;
            let slot = args.get(2).ok_or_else(|| io::Error::other(USAGE))?;
            let file = args.get(3).ok_or_else(|| io::Error::other(USAGE))?;
            if args.len() != 4 {
                return Err(io::Error::other(USAGE));
            }
            let bytes = control_config::read_regular(std::path::Path::new(file), 256 * 1024, false)
                .map_err(|err| io::Error::other(format!("Could not read splice subprogram '{file}': {err}")))?;
            let subprogram: Value = serde_json::from_slice(&bytes)
                .map_err(|err| io::Error::other(format!("Invalid splice subprogram JSON: {err}")))?;
            Ok((
                "control_program_control",
                json!({"id": id, "action": "splice", "slot": slot, "subprogram": subprogram}),
            ))
        }
        Some("signal") => {
            let id = args.get(1).ok_or_else(|| io::Error::other(USAGE))?;
            let node = args.get(2).ok_or_else(|| io::Error::other(USAGE))?;
            let mut payload = Value::Null;
            let mut i = 3;
            while i < args.len() {
                if args[i] == "--payload" {
                    let raw = args.get(i + 1).ok_or_else(|| io::Error::other(USAGE))?;
                    payload = serde_json::from_str(raw)
                        .map_err(|err| io::Error::other(format!("Invalid --payload JSON: {err}")))?;
                    i += 2;
                } else {
                    return Err(io::Error::other(USAGE));
                }
            }
            Ok((
                "control_program_control",
                json!({"id": id, "action": "signal", "node": node, "payload": payload}),
            ))
        }
        Some("remove") => {
            let id = args.get(1).ok_or_else(|| io::Error::other(USAGE))?;
            if args.len() != 2 {
                return Err(io::Error::other(USAGE));
            }
            Ok(("control_program_control", json!({"id": id, "action": "remove"})))
        }
        _ => Err(io::Error::other(USAGE)),
    }
}

fn run_factory_command(global: &GlobalFlags, args: &[String]) -> io::Result<()> {
    match parse_factory_command(args)? {
        FactoryCommand::Export { out, dir } => {
            let blueprint = global.connect()?.tool("control_factory_export", json!({}))?;
            if let Some(dir) = dir {
                let files = crate::factory::bundle::write_bundle_to_dir(std::path::Path::new(dir), &blueprint)?;
                print_json(&json!({"dir": dir, "files": files}))
            } else if let Some(out) = out {
                crate::factory::bundle::write_manifest_file(std::path::Path::new(out), &blueprint)?;
                print_json(&json!({"file": out}))
            } else {
                print_json(&blueprint)
            }
        }
        FactoryCommand::Destroy { path, dry_run } => {
            let blueprint = crate::factory::bundle::load_blueprint_from_path(std::path::Path::new(path))?;
            let result = global.connect()?.tool(
                "control_factory_destroy",
                json!({"dry_run": dry_run, "blueprint": blueprint}),
            )?;
            print_json(&result)
        }
        FactoryCommand::Graph { search } => {
            let body = match search {
                Some(q) => json!({"search": q}),
                None => json!({}),
            };
            let result = global.connect()?.tool("control_factory_graph", body)?;
            print_json(&result)
        }
    }
}

fn parse_gate_command(args: &[String]) -> io::Result<(&'static str, Value)> {
    match args.first().map(String::as_str) {
        None | Some("list") => Ok(("control_gates_list", json!({}))),
        Some("decide") => {
            let kind = args
                .get(1)
                .ok_or_else(|| {
                    io::Error::other(
                        "Usage: control gate decide <port|folder|knowledge|bot|grant|question|factory> <request> [decision] [--chat ID] [--loopback] [--answer TEXT]",
                    )
                })?;
            let request = args
                .get(2)
                .ok_or_else(|| io::Error::other("Missing request ID for control gate decide"))?;
            let mut body = serde_json::Map::new();
            body.insert("kind".into(), json!(kind));
            body.insert("request".into(), json!(request));
            let mut i = 3;
            if let Some(next) = args.get(i)
                && !next.starts_with('-')
            {
                body.insert("decision".into(), json!(next));
                i += 1;
            }
            while i < args.len() {
                match args[i].as_str() {
                    "--chat" => {
                        let value = args
                            .get(i + 1)
                            .ok_or_else(|| io::Error::other("Expected chat ID after --chat"))?;
                        body.insert("chat".into(), json!(value));
                        i += 2;
                    }
                    "--loopback" => {
                        body.insert("loopback".into(), json!(true));
                        i += 1;
                    }
                    "--answer" => {
                        let value = args
                            .get(i + 1)
                            .ok_or_else(|| io::Error::other("Expected text after --answer"))?;
                        body.insert("answer".into(), json!(value));
                        i += 2;
                    }
                    "--seconds" => {
                        let value = args
                            .get(i + 1)
                            .ok_or_else(|| io::Error::other("Expected integer seconds after --seconds"))?
                            .parse::<i64>()
                            .map_err(|_| io::Error::other("Expected integer seconds after --seconds"))?;
                        body.insert("seconds".into(), json!(value));
                        i += 2;
                    }
                    "--standing" => {
                        body.insert("seconds".into(), json!(-1));
                        i += 1;
                    }
                    _ => return Err(io::Error::other("Unknown option for control gate decide")),
                }
            }
            Ok(("control_gate_decide", Value::Object(body)))
        }
        _ => Err(io::Error::other("Usage: control gate list | decide ...")),
    }
}

fn parse_bots_command(args: &[String]) -> io::Result<(&'static str, Value)> {
    match args.first().map(String::as_str) {
        None | Some("list") => Ok(("control_bots_list", json!({}))),
        Some(action @ ("pause" | "resume" | "stop")) => {
            let id = args
                .get(1)
                .ok_or_else(|| io::Error::other("Usage: control bots pause|resume|stop|run-now CHAT_ID"))?;
            Ok(("control_bot_manage", json!({"id": id, "action": action})))
        }
        Some("run-now" | "run_now") => {
            let id = args
                .get(1)
                .ok_or_else(|| io::Error::other("Usage: control bots pause|resume|stop|run-now CHAT_ID"))?;
            Ok(("control_bot_manage", json!({"id": id, "action": "run_now"})))
        }
        Some(action @ ("priority" | "threshold")) => {
            let id = args
                .get(1)
                .ok_or_else(|| io::Error::other("Usage: control bots priority|threshold CHAT_ID VALUE"))?;
            let value = args
                .get(2)
                .ok_or_else(|| io::Error::other("Usage: control bots priority|threshold CHAT_ID VALUE"))?;
            Ok((
                "control_bot_manage",
                json!({"id": id, "action": action, "value": value}),
            ))
        }
        _ => Err(io::Error::other(
            "Usage: control bots list | pause|resume|stop|run-now ID | priority|threshold ID VALUE",
        )),
    }
}

fn parse_rooms_command(args: &[String]) -> io::Result<(&'static str, Value)> {
    match args.first().map(String::as_str) {
        None | Some("list") => Ok(("control_rooms_list", json!({}))),
        Some("read") => {
            let room = args
                .get(1)
                .ok_or_else(|| io::Error::other("Usage: control rooms read ROOM"))?;
            Ok(("control_room_read", json!({"room": room})))
        }
        Some("post") => {
            let room = args
                .get(1)
                .ok_or_else(|| io::Error::other("Usage: control rooms post ROOM MESSAGE"))?;
            let message = args.get(2..).unwrap_or(&[]).join(" ");
            if message.trim().is_empty() {
                return Err(io::Error::other("Usage: control rooms post ROOM MESSAGE"));
            }
            Ok(("control_room_post", json!({"room": room, "message": message})))
        }
        Some("claims") => {
            let room = args
                .get(1)
                .ok_or_else(|| io::Error::other("Usage: control rooms claims ROOM"))?;
            Ok(("control_room_claims", json!({"room": room})))
        }
        Some("plan") => {
            let room = args
                .get(1)
                .ok_or_else(|| io::Error::other("Usage: control rooms plan ROOM"))?;
            Ok(("control_room_plan", json!({"room": room})))
        }
        Some("release") => {
            let room = args
                .get(1)
                .ok_or_else(|| io::Error::other("Usage: control rooms release ROOM KEY REVISION"))?;
            let key = args
                .get(2)
                .ok_or_else(|| io::Error::other("Usage: control rooms release ROOM KEY REVISION"))?;
            let revision: u64 = args
                .get(3)
                .ok_or_else(|| io::Error::other("Usage: control rooms release ROOM KEY REVISION"))?
                .parse()
                .map_err(|_| io::Error::other("Revision must be a positive integer"))?;
            Ok((
                "control_room_claim_release",
                json!({"room": room, "key": key, "revision": revision}),
            ))
        }
        _ => Err(io::Error::other(
            "Usage: control rooms list | read ROOM | post ROOM MESSAGE | claims ROOM | plan ROOM | release ROOM KEY REV",
        )),
    }
}

fn parse_knowledge_command(args: &[String]) -> io::Result<(&'static str, Value)> {
    match args.first().map(String::as_str) {
        None | Some("list") => Ok(("control_knowledge_list", json!({}))),
        Some("graph") => Ok(("control_knowledge_graph", json!({}))),
        Some("neighbors") => parse_knowledge_neighbors(args.get(1..).unwrap_or(&[])),
        Some("subgraph") => parse_knowledge_subgraph(args.get(1..).unwrap_or(&[])),
        Some("stale") => {
            if args.len() > 1 {
                return Err(io::Error::other("Usage: control knowledge stale"));
            }
            Ok(("control_knowledge_stale", json!({})))
        }
        Some("search") => {
            let query = args.get(1..).unwrap_or(&[]).join(" ");
            if query.trim().is_empty() {
                return Err(io::Error::other("Usage: control knowledge search QUERY"));
            }
            Ok(("control_knowledge_search", json!({"query": query})))
        }
        Some("read") => {
            let name = args
                .get(1)
                .ok_or_else(|| io::Error::other("Usage: control knowledge read NAME"))?;
            Ok(("control_knowledge_read", json!({"name": name})))
        }
        Some("save") => parse_knowledge_save(args.get(1..).unwrap_or(&[])),
        _ => Err(io::Error::other(
            "Usage: control knowledge list | graph | neighbors TARGET [--depth N] [--kind KIND]... | subgraph SEED... [--max-nodes N] | stale | search QUERY | read NAME | save NAME [--type T] [--folder F] [--description D] [--base-revision N] [--body TEXT]",
        )),
    }
}

fn parse_knowledge_neighbors(args: &[String]) -> io::Result<(&'static str, Value)> {
    let mut target: Option<String> = None;
    let mut depth: Option<u64> = None;
    let mut kinds: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--depth" => {
                let value: u64 = args
                    .get(i + 1)
                    .ok_or_else(|| io::Error::other("Expected depth (1..=3)"))?
                    .parse()
                    .map_err(|_| io::Error::other("Depth must be a positive integer"))?;
                if value == 0 {
                    return Err(io::Error::other("Depth must be a positive integer"));
                }
                depth = Some(value);
                i += 2;
            }
            "--kind" => {
                let raw = args.get(i + 1).ok_or_else(|| io::Error::other("Expected edge kind"))?;
                let parsed = control_knowledge::EdgeKind::parse(raw).ok_or_else(|| {
                    io::Error::other(
                        "Unknown edge kind. Use link, supersedes, depends_on, contradicts, verified_by, or applies_to.",
                    )
                })?;
                let label = parsed.as_str().to_owned();
                if !kinds.contains(&label) {
                    kinds.push(label);
                }
                i += 2;
            }
            flag if flag.starts_with("--") => {
                return Err(io::Error::other(
                    "Usage: control knowledge neighbors TARGET [--depth N] [--kind KIND]...",
                ));
            }
            positional => {
                if target.is_some() {
                    return Err(io::Error::other(
                        "Usage: control knowledge neighbors TARGET [--depth N] [--kind KIND]...",
                    ));
                }
                target = Some(positional.to_owned());
                i += 1;
            }
        }
    }
    let target = target
        .ok_or_else(|| io::Error::other("Usage: control knowledge neighbors TARGET [--depth N] [--kind KIND]..."))?;
    let mut map = serde_json::Map::new();
    map.insert("target".into(), json!(target));
    if let Some(d) = depth {
        map.insert("depth".into(), json!(d));
    }
    if !kinds.is_empty() {
        map.insert("kinds".into(), json!(kinds));
    }
    Ok(("control_knowledge_neighbors", Value::Object(map)))
}

fn parse_knowledge_subgraph(args: &[String]) -> io::Result<(&'static str, Value)> {
    let mut seeds: Vec<String> = Vec::new();
    let mut max_nodes: Option<u64> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--max-nodes" => {
                let value: u64 = args
                    .get(i + 1)
                    .ok_or_else(|| io::Error::other("Expected max node count (1..=100)"))?
                    .parse()
                    .map_err(|_| io::Error::other("max-nodes must be a positive integer"))?;
                if value == 0 {
                    return Err(io::Error::other("max-nodes must be a positive integer"));
                }
                max_nodes = Some(value);
                i += 2;
            }
            flag if flag.starts_with("--") => {
                return Err(io::Error::other(
                    "Usage: control knowledge subgraph SEED... [--max-nodes N]",
                ));
            }
            positional => {
                seeds.push(positional.to_owned());
                i += 1;
            }
        }
    }
    if seeds.is_empty() {
        return Err(io::Error::other(
            "Usage: control knowledge subgraph SEED... [--max-nodes N]",
        ));
    }
    let mut map = serde_json::Map::new();
    map.insert("seeds".into(), json!(seeds));
    if let Some(limit) = max_nodes {
        map.insert("max_nodes".into(), json!(limit));
    }
    Ok(("control_knowledge_subgraph", Value::Object(map)))
}

fn parse_knowledge_save(args: &[String]) -> io::Result<(&'static str, Value)> {
    let mut body = parse_knowledge_save_args(args)?;
    if !body.contains_key("body") {
        use std::io::Read as _;
        let mut stdin_text = String::new();
        std::io::stdin().read_to_string(&mut stdin_text)?;
        if stdin_text.is_empty() {
            return Err(io::Error::other("Provide note text via --body TEXT or standard input."));
        }
        body.insert("body".into(), json!(stdin_text));
    }
    Ok(("control_knowledge_save", Value::Object(body)))
}

fn parse_knowledge_save_args(args: &[String]) -> io::Result<serde_json::Map<String, Value>> {
    let name = args.first().ok_or_else(|| {
        io::Error::other(
            "Usage: control knowledge save NAME [--type T] [--folder F] [--description D] [--base-revision N] [--body TEXT]",
        )
    })?;
    let mut map = serde_json::Map::new();
    map.insert("name".into(), json!(name));
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--type" => {
                let v = args.get(i + 1).ok_or_else(|| io::Error::other("Expected type"))?;
                map.insert("type".into(), json!(v));
                i += 2;
            }
            "--folder" => {
                let v = args.get(i + 1).ok_or_else(|| io::Error::other("Expected folder"))?;
                map.insert("folder".into(), json!(v));
                i += 2;
            }
            "--description" => {
                let v = args
                    .get(i + 1)
                    .ok_or_else(|| io::Error::other("Expected description"))?;
                map.insert("description".into(), json!(v));
                i += 2;
            }
            "--body" => {
                let v = args.get(i + 1).ok_or_else(|| io::Error::other("Expected body"))?;
                map.insert("body".into(), json!(v));
                i += 2;
            }
            "--base-revision" => {
                let v: u64 = args
                    .get(i + 1)
                    .ok_or_else(|| io::Error::other("Expected base revision"))?
                    .parse()
                    .map_err(|_| io::Error::other("Base revision must be a positive integer"))?;
                map.insert("base_revision".into(), json!(v));
                i += 2;
            }
            _ => {
                return Err(io::Error::other(
                    "Usage: control knowledge save NAME [--type T] [--folder F] [--description D] [--base-revision N] [--body TEXT]",
                ));
            }
        }
    }
    Ok(map)
}

fn parse_usage_command(args: &[String]) -> io::Result<(&'static str, Value)> {
    let mut map = serde_json::Map::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--window" => {
                let v = args
                    .get(i + 1)
                    .ok_or_else(|| io::Error::other("Expected window (1h|24h|7d|30d|all)"))?;
                map.insert("window".into(), json!(v));
                i += 2;
            }
            "--chat" => {
                let v = args.get(i + 1).ok_or_else(|| io::Error::other("Expected chat ID"))?;
                map.insert("chat".into(), json!(v));
                i += 2;
            }
            "--provider" => {
                let v = args
                    .get(i + 1)
                    .ok_or_else(|| io::Error::other("Expected provider name"))?;
                map.insert("provider".into(), json!(v));
                i += 2;
            }
            _ => {
                return Err(io::Error::other(
                    "Usage: control usage [--window 1h|24h|7d|30d|all] [--chat ID] [--provider NAME]",
                ));
            }
        }
    }
    Ok(("control_usage_stats", Value::Object(map)))
}

fn parse_runs_command(args: &[String]) -> io::Result<(&'static str, Value)> {
    match args.first().map(String::as_str) {
        None | Some("list") => {
            let mut body = serde_json::Map::new();
            let mut i = if args.first().is_some_and(|s| s == "list") {
                1
            } else {
                0
            };
            while i < args.len() {
                match args[i].as_str() {
                    "--chat" => {
                        let v = args.get(i + 1).ok_or_else(|| io::Error::other("Expected chat ID"))?;
                        body.insert("chat".into(), json!(v));
                        i += 2;
                    }
                    "--status" => {
                        let v = args.get(i + 1).ok_or_else(|| io::Error::other("Expected status"))?;
                        body.insert("status".into(), json!(v));
                        i += 2;
                    }
                    "--limit" => {
                        let v: u64 = args
                            .get(i + 1)
                            .ok_or_else(|| io::Error::other("Expected limit"))?
                            .parse()
                            .map_err(|_| io::Error::other("Limit must be an integer"))?;
                        body.insert("limit".into(), json!(v));
                        i += 2;
                    }
                    _ => {
                        return Err(io::Error::other(
                            "Usage: control runs list [--chat ID] [--status S] [--limit N]",
                        ));
                    }
                }
            }
            Ok(("control_runs_list", Value::Object(body)))
        }
        Some("cancel") => {
            let id = args
                .get(1)
                .ok_or_else(|| io::Error::other("Usage: control runs cancel CHAT_ID [all|RUN_ID]"))?;
            let mut body = json!({"id": id});
            if let Some(scope) = args.get(2) {
                body["scope"] = json!(scope);
            }
            Ok(("control_run_cancel", body))
        }
        Some("retry") => {
            let id = args
                .get(1)
                .ok_or_else(|| io::Error::other("Usage: control runs retry RUN_ID"))?;
            Ok(("control_run_retry", json!({"id": id})))
        }
        _ => Err(io::Error::other(
            "Usage: control runs list [--chat ID] [--status S] [--limit N] | cancel CHAT_ID [scope] | retry RUN_ID",
        )),
    }
}

fn parse_limits_command(args: &[String]) -> io::Result<(&'static str, Value)> {
    match args.first().map(String::as_str) {
        None | Some("read" | "show") => Ok(("control_limits_read", json!({}))),
        Some("set") => {
            let mut body = serde_json::Map::new();
            let mut i = 1;
            while i < args.len() {
                let key = match args[i].as_str() {
                    "--max-parallel" => "max_parallel_runs",
                    "--max-agents" => "max_agents_per_root",
                    "--max-intents" => "max_pending_agent_intents",
                    "--max-advisors" => "max_advisors_per_root",
                    "--steps" => "local_agent_steps",
                    "--notices" => "operator_notices_per_hour",
                    _ => {
                        return Err(io::Error::other(
                            "Usage: control limits set [--max-parallel N] [--max-agents N] [--max-advisors N] [--steps N] [--notices N]",
                        ));
                    }
                };
                let v: u64 = args
                    .get(i + 1)
                    .ok_or_else(|| io::Error::other("Expected integer value"))?
                    .parse()
                    .map_err(|_| io::Error::other("Limit value must be a non-negative integer"))?;
                body.insert(key.into(), json!(v));
                i += 2;
            }
            if body.is_empty() {
                return Err(io::Error::other("Provide at least one limit flag to set."));
            }
            Ok(("control_limits_set", Value::Object(body)))
        }
        _ => Err(io::Error::other("Usage: control limits [show | set ...]")),
    }
}

fn parse_models_list_command(args: &[String]) -> io::Result<(&'static str, Value)> {
    if !args.is_empty() {
        return Err(io::Error::other("Usage: control models list"));
    }
    Ok(("control_models_list", json!({})))
}

fn parse_channels_command(args: &[String]) -> io::Result<(&'static str, Value)> {
    const USAGE: &str = "Usage: control channels bindings [--adapter NAME] | bind CHANNEL_ID --mode post_only|mention_only|respond_all [--chat CHAT_ID] [--label NAME] [--adapter NAME] [--allow-sender ID]... | unbind CHANNEL_ID [--adapter NAME]";
    match args.first().map(String::as_str) {
        Some("bindings") => {
            let mut body = serde_json::Map::new();
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--adapter" => {
                        let value = args.get(i + 1).ok_or_else(|| io::Error::other(USAGE))?;
                        body.insert("adapter".into(), json!(value));
                        i += 2;
                    }
                    _ => return Err(io::Error::other(USAGE)),
                }
            }
            Ok(("control_channels_bindings", Value::Object(body)))
        }
        Some("bind") => {
            let channel_id = args
                .get(1)
                .filter(|s| !s.is_empty() && !s.starts_with('-'))
                .ok_or_else(|| io::Error::other(USAGE))?;
            let mut body = serde_json::Map::new();
            body.insert("channel_id".into(), json!(channel_id));
            let mut mode: Option<&str> = None;
            let mut allowed_senders: Vec<String> = Vec::new();
            let mut i = 2;
            while i < args.len() {
                match args[i].as_str() {
                    "--mode" => {
                        let value = args.get(i + 1).ok_or_else(|| io::Error::other(USAGE))?;
                        if control_protocol::channel::BindingMode::parse(value).is_none() {
                            return Err(io::Error::other(
                                "Mode must be post_only, mention_only, or respond_all.",
                            ));
                        }
                        mode = Some(value.as_str());
                        i += 2;
                    }
                    "--chat" => {
                        let value = args.get(i + 1).ok_or_else(|| io::Error::other(USAGE))?;
                        body.insert("chat_id".into(), json!(value));
                        i += 2;
                    }
                    "--label" => {
                        let value = args.get(i + 1).ok_or_else(|| io::Error::other(USAGE))?;
                        body.insert("label".into(), json!(value));
                        i += 2;
                    }
                    "--adapter" => {
                        let value = args.get(i + 1).ok_or_else(|| io::Error::other(USAGE))?;
                        body.insert("adapter".into(), json!(value));
                        i += 2;
                    }
                    "--allow-sender" => {
                        let value = args.get(i + 1).ok_or_else(|| io::Error::other(USAGE))?;
                        allowed_senders.push(value.clone());
                        i += 2;
                    }
                    _ => return Err(io::Error::other(USAGE)),
                }
            }
            let mode = mode.ok_or_else(|| io::Error::other(USAGE))?;
            body.insert("mode".into(), json!(mode));
            if !allowed_senders.is_empty() {
                body.insert("allowed_senders".into(), json!(allowed_senders));
            }
            Ok(("control_channel_bind", Value::Object(body)))
        }
        Some("unbind") => {
            let channel_id = args
                .get(1)
                .filter(|s| !s.is_empty() && !s.starts_with('-'))
                .ok_or_else(|| io::Error::other(USAGE))?;
            let mut body = serde_json::Map::new();
            body.insert("channel_id".into(), json!(channel_id));
            let mut i = 2;
            while i < args.len() {
                match args[i].as_str() {
                    "--adapter" => {
                        let value = args.get(i + 1).ok_or_else(|| io::Error::other(USAGE))?;
                        body.insert("adapter".into(), json!(value));
                        i += 2;
                    }
                    _ => return Err(io::Error::other(USAGE)),
                }
            }
            Ok(("control_channel_unbind", Value::Object(body)))
        }
        _ => Err(io::Error::other(USAGE)),
    }
}

fn parse_github_open_pr_command(args: &[String]) -> io::Result<(&'static str, Value)> {
    const USAGE: &str = "Usage: control github open-pr --head BRANCH --title TITLE [--body TEXT] [--base BRANCH] [--draft] [--repo OWNER/REPO]";
    let mut head: Option<String> = None;
    let mut title: Option<String> = None;
    let mut body: Option<String> = None;
    let mut base: Option<String> = None;
    let mut draft = false;
    let mut repository: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--head" => {
                head = Some(args.get(i + 1).ok_or_else(|| io::Error::other(USAGE))?.clone());
                i += 2;
            }
            "--title" => {
                title = Some(args.get(i + 1).ok_or_else(|| io::Error::other(USAGE))?.clone());
                i += 2;
            }
            "--body" => {
                body = Some(args.get(i + 1).ok_or_else(|| io::Error::other(USAGE))?.clone());
                i += 2;
            }
            "--base" => {
                base = Some(args.get(i + 1).ok_or_else(|| io::Error::other(USAGE))?.clone());
                i += 2;
            }
            "--draft" => {
                draft = true;
                i += 1;
            }
            "--repo" | "--repository" => {
                repository = Some(args.get(i + 1).ok_or_else(|| io::Error::other(USAGE))?.clone());
                i += 2;
            }
            _ => return Err(io::Error::other(USAGE)),
        }
    }
    let head = head.filter(|s| !s.is_empty()).ok_or_else(|| io::Error::other(USAGE))?;
    let title = title
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| io::Error::other(USAGE))?;
    let mut map = serde_json::Map::new();
    map.insert("head".into(), json!(head));
    map.insert("title".into(), json!(title));
    if let Some(body) = body {
        map.insert("body".into(), json!(body));
    }
    if let Some(base) = base {
        map.insert("base".into(), json!(base));
    }
    if draft {
        map.insert("draft".into(), json!(true));
    }
    if let Some(repository) = repository {
        map.insert("repository".into(), json!(repository));
    }
    Ok(("control_github_create_pr", Value::Object(map)))
}

fn parse_github_dispatch_command(args: &[String]) -> io::Result<(&'static str, Value)> {
    const USAGE: &str = "Usage: control github dispatch WORKFLOW [--repo OWNER/REPO] [--ref REF] [--input KEY=VAL]...";
    let workflow = args
        .first()
        .filter(|s| !s.is_empty() && !s.starts_with('-'))
        .ok_or_else(|| io::Error::other(USAGE))?;
    let mut map = serde_json::Map::new();
    map.insert("workflow".into(), json!(workflow));
    let mut inputs = serde_json::Map::new();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--repo" | "--repository" => {
                let value = args.get(i + 1).ok_or_else(|| io::Error::other(USAGE))?;
                map.insert("repository".into(), json!(value));
                i += 2;
            }
            "--ref" => {
                let value = args.get(i + 1).ok_or_else(|| io::Error::other(USAGE))?;
                map.insert("ref".into(), json!(value));
                i += 2;
            }
            "--input" => {
                let pair = args.get(i + 1).ok_or_else(|| io::Error::other(USAGE))?;
                let (key, val) = pair
                    .split_once('=')
                    .filter(|(k, _)| !k.is_empty())
                    .ok_or_else(|| io::Error::other("Expected --input KEY=VAL with non-empty key"))?;
                inputs.insert(key.to_owned(), json!(val));
                i += 2;
            }
            _ => return Err(io::Error::other(USAGE)),
        }
    }
    if !inputs.is_empty() {
        map.insert("inputs".into(), Value::Object(inputs));
    }
    Ok(("control_github_workflow_dispatch", Value::Object(map)))
}

fn parse_secret_header_spec(raw: &str) -> io::Result<crate::lambdas::SecretHeader> {
    // Syntax: ORIGIN|HEADER=SECRET[|PREFIX] (pipe avoids ambiguity with https:// and ports).
    let mut parts = raw.splitn(3, '|');
    let origin_str = parts.next().map(str::trim).unwrap_or("");
    let binding = parts.next().unwrap_or("");
    let prefix = parts.next().unwrap_or("").to_owned();
    let (header, secret) = binding
        .split_once('=')
        .ok_or_else(|| io::Error::other("Expected --secret-header 'ORIGIN|HEADER=SECRET[|PREFIX]'"))?;
    let origin = crate::web_access::Origin::try_from(origin_str.to_owned()).map_err(io::Error::other)?;
    let header_binding = crate::lambdas::SecretHeader {
        origin,
        header: header.trim().to_owned(),
        secret: secret.trim().to_owned(),
        prefix,
    };
    header_binding.validate()?;
    Ok(header_binding)
}

fn parse_github_issues_command(args: &[String]) -> io::Result<(&'static str, Value)> {
    use control_context::github::{IssueState, Query, Section};
    const USAGE: &str = "Usage: control github issues [--state open|closed|all] [--page N]";
    let mut query = Query {
        pull_request: None,
        issue: None,
        section: Section::Issues,
        page: 1,
        state: None,
    };
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--state" => {
                let raw = args.get(i + 1).ok_or_else(|| io::Error::other(USAGE))?;
                query.state = Some(
                    IssueState::parse(raw).ok_or_else(|| io::Error::other("State must be open, closed, or all."))?,
                );
                i += 2;
            }
            "--page" => {
                query.page = args
                    .get(i + 1)
                    .ok_or_else(|| io::Error::other(USAGE))?
                    .parse()
                    .map_err(|_| io::Error::other("Page must be an integer in 1..=1000."))?;
                i += 2;
            }
            _ => return Err(io::Error::other(USAGE)),
        }
    }
    query.validate().map_err(io::Error::other)?;
    Ok((
        "control_github_read",
        json!({"query": serde_json::to_value(&query).map_err(io::Error::other)?}),
    ))
}

fn parse_github_issue_command(args: &[String]) -> io::Result<(&'static str, Value)> {
    use control_context::github::{Query, Section};
    const USAGE: &str = "Usage: control github issue NUMBER [--comments] [--page N]";
    let number: u32 = args
        .first()
        .ok_or_else(|| io::Error::other(USAGE))?
        .parse()
        .map_err(|_| io::Error::other("Issue number must be a positive integer."))?;
    let mut query = Query {
        pull_request: None,
        issue: Some(number),
        section: Section::Issue,
        page: 1,
        state: None,
    };
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--comments" => {
                query.section = Section::IssueComments;
                i += 1;
            }
            "--page" => {
                query.page = args
                    .get(i + 1)
                    .ok_or_else(|| io::Error::other(USAGE))?
                    .parse()
                    .map_err(|_| io::Error::other("Page must be an integer in 1..=1000."))?;
                i += 2;
            }
            _ => return Err(io::Error::other(USAGE)),
        }
    }
    query.validate().map_err(io::Error::other)?;
    Ok((
        "control_github_read",
        json!({"query": serde_json::to_value(&query).map_err(io::Error::other)?}),
    ))
}

fn parse_lambda_command(args: &[String]) -> io::Result<(&'static str, Value)> {
    const USAGE: &str = "Usage: control lambda run (--list-named | --named NAME | --runtime sh|python|node|rust --code CODE|@FILE) [--input JSON|@FILE] [--timeout S] [--memory-mb M] [--allow-origin ORIGIN]... [--secret-header 'ORIGIN|HEADER=SECRET[|PREFIX]']...";
    if args.first().map(String::as_str) != Some("run") {
        return Err(io::Error::other(USAGE));
    }
    let mut list_named = false;
    let mut named: Option<String> = None;
    let mut runtime: Option<crate::lambdas::Runtime> = None;
    let mut code: Option<String> = None;
    let mut input: Option<Value> = None;
    let mut timeout_seconds: Option<u64> = None;
    let mut memory_mb: Option<u64> = None;
    let mut origins: Vec<String> = Vec::new();
    let mut secret_headers: Vec<crate::lambdas::SecretHeader> = Vec::new();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--list-named" => {
                list_named = true;
                i += 1;
            }
            "--named" => {
                named = Some(args.get(i + 1).ok_or_else(|| io::Error::other(USAGE))?.clone());
                i += 2;
            }
            "--runtime" => {
                let raw = args.get(i + 1).ok_or_else(|| io::Error::other(USAGE))?;
                runtime = Some(
                    crate::lambdas::Runtime::parse(raw)
                        .ok_or_else(|| io::Error::other("Runtime must be sh, python, node, or rust."))?,
                );
                i += 2;
            }
            "--code" => {
                let raw = args.get(i + 1).ok_or_else(|| io::Error::other(USAGE))?;
                code = Some(if let Some(path) = raw.strip_prefix('@') {
                    let meta = std::fs::metadata(path)?;
                    if meta.len() > crate::lambdas::MAX_CODE_BYTES as u64 {
                        return Err(io::Error::other("Lambda code file exceeds 32 KiB limit."));
                    }
                    std::fs::read_to_string(path)?
                } else {
                    raw.clone()
                });
                i += 2;
            }
            "--input" => {
                let raw = args.get(i + 1).ok_or_else(|| io::Error::other(USAGE))?;
                let text = if let Some(path) = raw.strip_prefix('@') {
                    let meta = std::fs::metadata(path)?;
                    if meta.len() > crate::lambdas::MAX_INPUT_BYTES as u64 {
                        return Err(io::Error::other("Lambda input file exceeds 256 KiB limit."));
                    }
                    std::fs::read_to_string(path)?
                } else {
                    raw.clone()
                };
                input = Some(
                    serde_json::from_str(&text)
                        .map_err(|err| io::Error::other(format!("Invalid lambda input JSON: {err}")))?,
                );
                i += 2;
            }
            "--timeout" => {
                let v: u64 = args
                    .get(i + 1)
                    .ok_or_else(|| io::Error::other(USAGE))?
                    .parse()
                    .map_err(|_| io::Error::other("Timeout must be a positive integer in seconds."))?;
                timeout_seconds = Some(v);
                i += 2;
            }
            "--memory-mb" => {
                let v: u64 = args
                    .get(i + 1)
                    .ok_or_else(|| io::Error::other(USAGE))?
                    .parse()
                    .map_err(|_| io::Error::other("Memory limit must be an integer in MiB."))?;
                memory_mb = Some(v);
                i += 2;
            }
            "--allow-origin" => {
                let raw = args.get(i + 1).ok_or_else(|| io::Error::other(USAGE))?;
                origins.push(raw.clone());
                i += 2;
            }
            "--secret-header" => {
                let raw = args.get(i + 1).ok_or_else(|| io::Error::other(USAGE))?;
                secret_headers.push(parse_secret_header_spec(raw)?);
                i += 2;
            }
            _ => return Err(io::Error::other(USAGE)),
        }
    }
    let mut map = serde_json::Map::new();
    if list_named {
        if named.is_some()
            || runtime.is_some()
            || code.is_some()
            || input.is_some()
            || !origins.is_empty()
            || !secret_headers.is_empty()
        {
            return Err(io::Error::other(USAGE));
        }
        map.insert("list_named".into(), json!(true));
        return Ok((crate::lambdas::TOOL_NAME, Value::Object(map)));
    }
    if let Some(name) = named {
        if runtime.is_some() || code.is_some() || !origins.is_empty() || !secret_headers.is_empty() {
            return Err(io::Error::other(USAGE));
        }
        map.insert("named".into(), json!(name));
    } else {
        let runtime = runtime.ok_or_else(|| io::Error::other(USAGE))?;
        let code = code.ok_or_else(|| io::Error::other(USAGE))?;
        if !origins.is_empty() || !secret_headers.is_empty() {
            crate::lambdas::NetworkPolicy::validate(&origins, secret_headers.clone())?;
        }
        map.insert("runtime".into(), json!(runtime.as_str()));
        map.insert("code".into(), json!(code));
        if !origins.is_empty() {
            map.insert("origins".into(), json!(origins));
        }
        if !secret_headers.is_empty() {
            map.insert(
                "secret_headers".into(),
                serde_json::to_value(&secret_headers).map_err(io::Error::other)?,
            );
        }
    }
    if let Some(input) = input {
        map.insert("input".into(), input);
    }
    if let Some(timeout) = timeout_seconds {
        map.insert("timeout_seconds".into(), json!(timeout));
    }
    if let Some(memory) = memory_mb {
        map.insert("memory_mb".into(), json!(memory));
    }
    Ok((crate::lambdas::TOOL_NAME, Value::Object(map)))
}

fn parse_policy_command(args: &[String]) -> io::Result<(&'static str, Value)> {
    const USAGE: &str = "Usage: control policy show | set FILE [--bounds FILE] | clear";
    match args.first().map(String::as_str) {
        None | Some("show" | "get") if args.len() <= 1 => Ok(("control_policy_get", json!({}))),
        Some("clear") if args.len() == 1 => Ok(("control_policy_set", json!({"policy": null}))),
        Some("set") => {
            let file = args.get(1).ok_or_else(|| io::Error::other(USAGE))?;
            let meta = std::fs::metadata(file)?;
            if meta.len() > 256 * 1024 {
                return Err(io::Error::other("Policy file exceeds 256 KiB limit."));
            }
            let policy: Value = serde_json::from_str(&std::fs::read_to_string(file)?)
                .map_err(|err| io::Error::other(format!("Invalid policy JSON: {err}")))?;
            let mut map = serde_json::Map::new();
            map.insert("policy".into(), policy);
            let mut i = 2;
            while i < args.len() {
                match args[i].as_str() {
                    "--bounds" => {
                        let bfile = args.get(i + 1).ok_or_else(|| io::Error::other(USAGE))?;
                        let bounds: Value = serde_json::from_str(&std::fs::read_to_string(bfile)?)
                            .map_err(|err| io::Error::other(format!("Invalid bounds JSON: {err}")))?;
                        map.insert("bounds".into(), bounds);
                        i += 2;
                    }
                    _ => return Err(io::Error::other(USAGE)),
                }
            }
            Ok(("control_policy_set", Value::Object(map)))
        }
        _ => Err(io::Error::other(USAGE)),
    }
}

fn parse_hooks_command(args: &[String]) -> io::Result<(&'static str, Value)> {
    const USAGE: &str = "Usage: control hooks list | set-lambda NAME --runtime R --code CODE|@FILE [--timeout S] [--memory-mb M] [--description TEXT] [--allow-origin ORIGIN]... [--secret-header 'ORIGIN|HEADER=SECRET[|PREFIX]']... | remove-lambda NAME | defaults [--pre NAME|none] [--post NAME|none] [--signal-room ROOM|none] | bind CHAT_ID [--pre NAME|none] [--post NAME|none]";
    match args.first().map(String::as_str) {
        None | Some("list") if args.len() <= 1 => Ok(("control_hooks_list", json!({}))),
        Some("remove-lambda") => {
            let name = args
                .get(1)
                .filter(|s| !s.is_empty() && !s.starts_with('-'))
                .ok_or_else(|| io::Error::other(USAGE))?;
            if args.len() != 2 {
                return Err(io::Error::other(USAGE));
            }
            Ok(("control_hooks_lambda_set", json!({"name": name, "code": null})))
        }
        Some("set-lambda") => {
            let name = args
                .get(1)
                .filter(|s| !s.is_empty() && !s.starts_with('-'))
                .ok_or_else(|| io::Error::other(USAGE))?;
            let mut map = serde_json::Map::new();
            map.insert("name".into(), json!(name));
            let mut origins: Vec<String> = Vec::new();
            let mut secret_headers: Vec<crate::lambdas::SecretHeader> = Vec::new();
            let mut i = 2;
            while i < args.len() {
                match args[i].as_str() {
                    "--runtime" => {
                        let raw = args.get(i + 1).ok_or_else(|| io::Error::other(USAGE))?;
                        let rt = crate::lambdas::Runtime::parse(raw)
                            .ok_or_else(|| io::Error::other("Runtime must be sh, python, node, or rust."))?;
                        map.insert("runtime".into(), json!(rt.as_str()));
                        i += 2;
                    }
                    "--code" => {
                        let raw = args.get(i + 1).ok_or_else(|| io::Error::other(USAGE))?;
                        let code = if let Some(path) = raw.strip_prefix('@') {
                            let meta = std::fs::metadata(path)?;
                            if meta.len() > crate::lambdas::MAX_CODE_BYTES as u64 {
                                return Err(io::Error::other("Lambda code file exceeds 32 KiB limit."));
                            }
                            std::fs::read_to_string(path)?
                        } else {
                            raw.clone()
                        };
                        map.insert("code".into(), json!(code));
                        i += 2;
                    }
                    "--timeout" => {
                        let v: u64 = args
                            .get(i + 1)
                            .ok_or_else(|| io::Error::other(USAGE))?
                            .parse()
                            .map_err(|_| io::Error::other("Timeout must be a positive integer in seconds."))?;
                        map.insert("timeout_seconds".into(), json!(v));
                        i += 2;
                    }
                    "--memory-mb" => {
                        let v: u64 = args
                            .get(i + 1)
                            .ok_or_else(|| io::Error::other(USAGE))?
                            .parse()
                            .map_err(|_| io::Error::other("Memory limit must be an integer in MiB."))?;
                        map.insert("memory_mb".into(), json!(v));
                        i += 2;
                    }
                    "--description" => {
                        let v = args.get(i + 1).ok_or_else(|| io::Error::other(USAGE))?;
                        map.insert("description".into(), json!(v));
                        i += 2;
                    }
                    "--allow-origin" => {
                        let raw = args.get(i + 1).ok_or_else(|| io::Error::other(USAGE))?;
                        origins.push(raw.clone());
                        i += 2;
                    }
                    "--secret-header" => {
                        let raw = args.get(i + 1).ok_or_else(|| io::Error::other(USAGE))?;
                        secret_headers.push(parse_secret_header_spec(raw)?);
                        i += 2;
                    }
                    _ => return Err(io::Error::other(USAGE)),
                }
            }
            if !map.contains_key("runtime") || !map.contains_key("code") {
                return Err(io::Error::other(USAGE));
            }
            if !origins.is_empty() || !secret_headers.is_empty() {
                crate::lambdas::NetworkPolicy::validate(&origins, secret_headers.clone())?;
            }
            if !origins.is_empty() {
                map.insert("allowed_origins".into(), json!(origins));
            }
            if !secret_headers.is_empty() {
                map.insert(
                    "secret_headers".into(),
                    serde_json::to_value(&secret_headers).map_err(io::Error::other)?,
                );
            }
            Ok(("control_hooks_lambda_set", Value::Object(map)))
        }
        Some("defaults") => {
            let mut map = serde_json::Map::new();
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--pre" => {
                        let v = args.get(i + 1).ok_or_else(|| io::Error::other(USAGE))?;
                        map.insert("pre_turn".into(), if v == "none" { Value::Null } else { json!(v) });
                        i += 2;
                    }
                    "--post" => {
                        let v = args.get(i + 1).ok_or_else(|| io::Error::other(USAGE))?;
                        map.insert("post_turn".into(), if v == "none" { Value::Null } else { json!(v) });
                        i += 2;
                    }
                    "--signal-room" => {
                        let v = args.get(i + 1).ok_or_else(|| io::Error::other(USAGE))?;
                        map.insert("signal_room".into(), if v == "none" { Value::Null } else { json!(v) });
                        i += 2;
                    }
                    _ => return Err(io::Error::other(USAGE)),
                }
            }
            if map.is_empty() {
                return Err(io::Error::other(USAGE));
            }
            Ok(("control_hooks_defaults", Value::Object(map)))
        }
        Some("bind") => {
            let chat_id = args
                .get(1)
                .filter(|s| !s.is_empty() && !s.starts_with('-'))
                .ok_or_else(|| io::Error::other(USAGE))?;
            let mut map = serde_json::Map::new();
            map.insert("id".into(), json!(chat_id));
            let mut i = 2;
            while i < args.len() {
                match args[i].as_str() {
                    "--pre" => {
                        let v = args.get(i + 1).ok_or_else(|| io::Error::other(USAGE))?;
                        map.insert("pre_turn".into(), if v == "none" { Value::Null } else { json!(v) });
                        i += 2;
                    }
                    "--post" => {
                        let v = args.get(i + 1).ok_or_else(|| io::Error::other(USAGE))?;
                        map.insert("post_turn".into(), if v == "none" { Value::Null } else { json!(v) });
                        i += 2;
                    }
                    _ => return Err(io::Error::other(USAGE)),
                }
            }
            if !map.contains_key("pre_turn") && !map.contains_key("post_turn") {
                return Err(io::Error::other(USAGE));
            }
            Ok(("control_chat_hooks", Value::Object(map)))
        }
        _ => Err(io::Error::other(USAGE)),
    }
}

fn print_help() {
    if !cfg!(feature = "standard") {
        println!("Headless server build. The web, open, tui and discord commands require the standard build.");
    }
    println!(
        "control [--server ORIGIN] [--allow-lan] [serve | web | tui | auth | mcp | status | usage | gate | bots | rooms | knowledge | runs | limits | channels | tool | apply | factory | lambda | policy | hooks | discord | doctor | config | open | browser | federation | package]\n\
serve [--listen IP:PORT] [--allow-lan] [--allowed-origin ORIGIN] [--headless]: run Control backend (default loopback 127.0.0.1:8080)\n\
web [--listen 127.0.0.1:8081] [--server ORIGIN] [--allow-lan]: run local Web frontend against a remote Control backend\n\
auth connect ORIGIN [--allow-lan]: configure a remote server address and save its operator session token from stdin\n\
tui [--server ORIGIN] [--allow-lan]: Rust terminal client\n\
mcp [--scope read|chat|operator] [--root DIRECTORY] [--server ORIGIN]: stdio MCP bridge (--chat aliases --scope chat)\n\
status: JSON snapshot of chats, bots, gates, runs, limits and accounts\n\
usage [--window 1h|24h|7d|30d|all] [--chat ID] [--provider NAME]: token and attempt telemetry by provider, model, account and chat\n\
gate list | decide KIND REQUEST [DECISION] [--chat ID] [--loopback] [--answer TEXT]: inspect or decide operator gates\n\
bots list | pause|resume|stop|run-now ID | priority|threshold ID VALUE: inspect or manage bots\n\
rooms list | read ROOM | post ROOM MSG | claims ROOM | plan ROOM | release ROOM KEY REV: inspect and coordinate rooms\n\
knowledge list | graph | neighbors TARGET [--depth N] [--kind KIND]... | subgraph SEED... [--max-nodes N] | stale | search QUERY | read NAME | save NAME [--body TEXT]: inspect, query and save knowledge notes and typed graph\n\
runs list [--chat ID] [--status S] [--limit N] | cancel CHAT_ID [scope] | retry RUN_ID: inspect and control runs\n\
limits [show | set --max-parallel N ...]: read or adjust live scheduling limits\n\
channels bindings [--adapter NAME] | bind CHANNEL_ID --mode post_only|mention_only|respond_all [--chat ID] [--label NAME] [--adapter NAME] | unbind CHANNEL_ID [--adapter NAME]: manage external channel bindings\n\
tool NAME [JSON] | --list [--json] | --schema NAME: discover or invoke any canonical MCP primitive\n\
tools [--json]: shorthand for control tool --list [--json]\n\
apply PATH [--dry-run] [--prune]: plan or apply a factory JSON file or directory bundle (inlines code_file/policy_file)\n\
factory export [--out FILE | --dir DIR] | destroy PATH [--dry-run] | graph [--search QUERY]: export, tear down, or inspect a factory\n\
program submit FILE [--dry-run] | status [ID] | cancel ID [--node NODE] | splice ID SLOT FILE | signal ID NODE [--payload JSON] | remove ID: run and inspect typed port-graph workflows\n\
lambda run --runtime sh|python|node|rust --code CODE|@FILE [--input JSON|@FILE] [--timeout S] [--memory-mb M]: run an ephemeral offline lambda\n\
policy show | set FILE [--bounds FILE] | clear: inspect or install a verified Control eBPF harness policy\n\
hooks list | set-lambda NAME ... | remove-lambda NAME | defaults [--pre NAME|none] [--post NAME|none] [--signal-room ROOM|none] | bind CHAT_ID [--pre NAME|none] [--post NAME|none]: manage named hook lambdas, node defaults and per-chat bindings\n\
discord --enable: listen to this node's configured DMs\n\
doctor [--json]: offline prerequisites; no model calls\n\
config init | path [--json]: initialize or locate personal configuration\n\
open [--link | --desktop-setup]: sign in to the local website\n\
browser capture FILE [WIDTH HEIGHT]: offline Nix Firefox capture\n\
federation help: signed offline lens exchange\n\
package import | revoke | list | show: admit and inspect reusable tool packages\n\
--check-worker: one authenticated sandbox test (uses model usage)\n\
--version [--json]: version, platform and optional build identification"
    );
    println!(
        "codex login --account NAME | check: container device login for a named Codex account, or the offline isolation check and each account's sign-in\n\
claude login | check [--account NAME]: container login or offline tool isolation check\n\
grok login | check [--account NAME]: the same for Grok Build\n\
antigravity login | check [--account NAME]: the same for the Antigravity CLI\n\
accounts list [--json] | add BACKEND NAME [--kind K] [--cap N] [--label TEXT] [--disabled] | remove BACKEND NAME | default BACKEND NAME | clear BACKEND NAME: a backend's named accounts (accounts.json)\n\
config init [--provider codex|claude|grok|antigravity] [--source-root PATH]: initialize private configuration without replacing saved choices\n\
--bind-discord LABEL ID: bind a configured principal locally\n\
secrets init --recovery-out PATH | add NAME --tier TIER [--replace] | list [--json] | remove NAME | retier NAME --tier TIER | rekey: the encrypted vault\n\
github configure | add-repo | remove-repo | open-pr | merge | dispatch | allow-checkout: bind GitHub repositories, open or merge PRs, dispatch workflows or authorize checkout\n\
models list | test | generate | bench | stats | compare: list configured models or inspect local text endpoints\n\
prune [--delete-chats] [--dry-run]: reclaim orphaned run workspaces, artifacts, checkpoints and history\n\
chat delete CHAT_ID [--keep-children]: delete a non-active DM and reclaim its unused disk files"
    );
    println!("{}", control_client::integrations::USAGE);
}

enum ToolCommand<'a> {
    Discover(ToolDiscovery<'a>),
    Call { name: &'a str, arguments: Value },
}
impl<'a> ToolCommand<'a> {
    fn parse(args: &'a [String]) -> io::Result<Self> {
        if args.first().is_some_and(|s| s.starts_with("--")) {
            return ToolDiscovery::parse(args).map(Self::Discover);
        }
        match args {
            [name] => Ok(Self::Call {
                name,
                arguments: json!({}),
            }),
            [name, raw] => {
                let arguments: Value =
                    serde_json::from_str(raw).map_err(|_| io::Error::other("Expected a JSON object."))?;
                if !arguments.is_object() {
                    return Err(io::Error::other("Expected a JSON object."));
                }
                Ok(Self::Call { name, arguments })
            }
            _ => Err(io::Error::other(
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
    fn parse(args: &'a [String]) -> io::Result<Self> {
        match args {
            [list] if list == "--list" => Ok(Self::List { json: false }),
            [list, json] if list == "--list" && json == "--json" => Ok(Self::List { json: true }),
            [schema, name] if schema == "--schema" => Ok(Self::Schema(name)),
            _ => Err(io::Error::other("control tool --list [--json] | --schema NAME")),
        }
    }
    fn render(&self, result: &Value) -> io::Result<String> {
        let tools = result["tools"]
            .as_array()
            .ok_or_else(|| io::Error::other("Missing tools list."))?;
        match self {
            Self::List { json: true } => serde_json::to_string_pretty(tools).map_err(io::Error::other),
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
                    .ok_or_else(|| io::Error::other(format!("Unknown tool: {name}")))?;
                let schema = tool
                    .get("inputSchema")
                    .ok_or_else(|| io::Error::other("Missing tool schema."))?;
                serde_json::to_string_pretty(schema).map_err(io::Error::other)
            }
        }
    }
}

#[cfg(test)]
mod tests;
