//! Standalone static GitHub Pages generator for Control.
//!
//! Reads the pinned `tests/fixtures/tool_catalogue.json` (verified byte-for-byte
//! against Control's compiled-in registries by `control`'s test suite) plus the
//! pure `control-context` metadata crate, copies static site assets (`index.html`,
//! `style.css`, `.nojekyll`), and emits zero-JS `tools.html` and machine-readable
//! `tools.json` into `--out`.

use control_context::tool_policy::{self, Bridge};
use control_context::{Judge, Mcp, Tool, roles};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::{fs, io};

const STATIC_FILES: [&str; 4] = ["index.html", "style.css", ".nojekyll", "factory.schema.json"];

struct Config {
    catalogue: PathBuf,
    static_dir: PathBuf,
    out_dir: PathBuf,
}

impl Config {
    fn parse(args: &[String]) -> io::Result<Self> {
        const USAGE: &str =
            "Usage: control-pages [--catalogue tests/fixtures/tool_catalogue.json] [--static docs] [--out _site]";
        let mut cfg = Self {
            catalogue: PathBuf::from("tests/fixtures/tool_catalogue.json"),
            static_dir: PathBuf::from("docs"),
            out_dir: PathBuf::from("_site"),
        };
        let mut i = 1;
        while i < args.len() {
            match args[i].as_str() {
                "--catalogue" => {
                    cfg.catalogue = PathBuf::from(args.get(i + 1).ok_or_else(|| io::Error::other(USAGE))?);
                    i += 2;
                }
                "--static" => {
                    cfg.static_dir = PathBuf::from(args.get(i + 1).ok_or_else(|| io::Error::other(USAGE))?);
                    i += 2;
                }
                "--out" => {
                    cfg.out_dir = PathBuf::from(args.get(i + 1).ok_or_else(|| io::Error::other(USAGE))?);
                    i += 2;
                }
                "--help" | "-h" => {
                    println!("{USAGE}");
                    std::process::exit(0);
                }
                _ => return Err(io::Error::other(USAGE)),
            }
        }
        Ok(cfg)
    }
}

struct OperatorTool {
    definition: Value,
    family: String,
    checkpoint: bool,
    http: bool,
    bridge: Bridge,
}

struct WorkerTool {
    definition: Value,
    family: String,
    mcp: Option<&'static Mcp>,
    improve_only: bool,
    room_judge_only: bool,
}

struct ChatBridgeTool {
    definition: Value,
    opt_in: bool,
}

struct SurfaceTool {
    anchor: String,
    name: String,
    family: String,
    description: String,
    badges: Vec<(&'static str, String)>,
    cli_hint: Option<String>,
    schema: Value,
}

fn anchor_id(prefix: &str, name: &str) -> String {
    let clean: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    format!("{prefix}-{clean}")
}

fn bridge_label(bridge: Bridge) -> &'static str {
    match bridge {
        Bridge::Hidden => "hidden",
        Bridge::Read => "read",
        Bridge::Forward => "forward",
        Bridge::Local => "local",
    }
}

fn judge_label(judge: Judge) -> &'static str {
    match judge {
        Judge::Denied => "denied",
        Judge::Allowed => "allowed",
        Judge::Advisor => "advisor",
    }
}

fn core_roles(core: u8) -> Vec<&'static str> {
    let mut out = Vec::new();
    if core & roles::MEMBER != 0 {
        out.push("member");
    }
    if core & roles::LEAD != 0 {
        out.push("lead");
    }
    if core & roles::JUDGE != 0 {
        out.push("judge");
    }
    out
}

fn catalog_meta(name: &str) -> (String, Option<&'static Mcp>) {
    let tool: Option<&'static Tool> = control_context::tool_for_mcp(name);
    let family = tool.map(|t| t.title.to_owned()).unwrap_or_else(|| "General".to_owned());
    let mcp = tool.and_then(|t| t.mcp_names.iter().find(|m| m.name == name));
    (family, mcp)
}

fn is_read_only(definition: &Value, checkpoint: Option<bool>) -> bool {
    if let Some(flag) = definition["annotations"]["readOnlyHint"].as_bool() {
        return flag;
    }
    checkpoint.map(|c| !c).unwrap_or(false)
}

fn array_field<'a>(catalogue: &'a Value, key: &str) -> io::Result<&'a [Value]> {
    catalogue
        .get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .ok_or_else(|| io::Error::other(format!("Catalogue missing array field '{key}'")))
}

fn collect_operator(catalogue: &Value) -> io::Result<Vec<OperatorTool>> {
    let mut out = Vec::new();
    for def in array_field(catalogue, "operator")? {
        let name = def["name"]
            .as_str()
            .ok_or_else(|| io::Error::other("Operator tool missing name"))?;
        let policy = tool_policy::lookup(name)
            .ok_or_else(|| io::Error::other(format!("Missing control-context policy for operator tool '{name}'")))?;
        let (family, _) = catalog_meta(name);
        out.push(OperatorTool {
            definition: def.clone(),
            family,
            checkpoint: policy.checkpoint,
            http: policy.http,
            bridge: policy.bridge,
        });
    }
    Ok(out)
}

fn collect_worker(catalogue: &Value) -> io::Result<Vec<WorkerTool>> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let non_improve: HashSet<String> = array_field(catalogue, "worker")?
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();

    for raw_def in array_field(catalogue, "worker_improve")? {
        let def = raw_def.clone();
        let name = def["name"].as_str().unwrap_or_default().to_owned();
        if !seen.insert(name.clone()) {
            continue;
        }
        let (family, mcp) = catalog_meta(&name);
        let improve_only = !non_improve.contains(&name);
        out.push(WorkerTool {
            definition: def,
            family,
            mcp,
            improve_only,
            room_judge_only: false,
        });
    }

    let mut non_judge_rooms = HashSet::new();
    for raw_def in array_field(catalogue, "worker_rooms")? {
        let def = raw_def.clone();
        let name = def["name"].as_str().unwrap_or_default().to_owned();
        non_judge_rooms.insert(name.clone());
        if !seen.insert(name.clone()) {
            continue;
        }
        let (family, mcp) = catalog_meta(&name);
        out.push(WorkerTool {
            definition: def,
            family,
            mcp,
            improve_only: false,
            room_judge_only: false,
        });
    }

    for raw_def in array_field(catalogue, "worker_rooms_judge")? {
        let def = raw_def.clone();
        let name = def["name"].as_str().unwrap_or_default().to_owned();
        if !seen.insert(name.clone()) {
            continue;
        }
        let (family, mcp) = catalog_meta(&name);
        let room_judge_only = !non_judge_rooms.contains(&name);
        out.push(WorkerTool {
            definition: def,
            family,
            mcp,
            improve_only: false,
            room_judge_only,
        });
    }

    Ok(out)
}

fn collect_chat_bridge(catalogue: &Value) -> io::Result<Vec<ChatBridgeTool>> {
    let mut out = Vec::new();
    for def in array_field(catalogue, "chat_bridge")? {
        let name = def["name"]
            .as_str()
            .ok_or_else(|| io::Error::other("Chat bridge tool missing name"))?;
        let opt_in = matches!(name, "chat_decide" | "chat_schedule");
        out.push(ChatBridgeTool {
            definition: def.clone(),
            opt_in,
        });
    }
    Ok(out)
}

fn build_spec(operator: &[OperatorTool], worker: &[WorkerTool], chat_bridge: &[ChatBridgeTool]) -> Value {
    let operator_http = operator.iter().filter(|e| e.http).count();
    let operator_stdio = operator.iter().filter(|e| e.bridge != Bridge::Hidden).count();

    let operator_json: Vec<Value> = operator
        .iter()
        .map(|entry| {
            let def = &entry.definition;
            let name = def["name"].as_str().unwrap_or_default();
            let read_only = is_read_only(def, Some(entry.checkpoint));
            let mut obj = json!({
                "name": name,
                "family": entry.family,
                "description": def["description"].as_str().unwrap_or_default(),
                "read_only": read_only,
                "checkpoint": entry.checkpoint,
                "http": entry.http,
                "bridge": bridge_label(entry.bridge),
                "inputSchema": def["inputSchema"],
            });
            if let Some(annotations) = def.get("annotations") {
                obj["annotations"] = annotations.clone();
            }
            obj
        })
        .collect();

    let worker_json: Vec<Value> = worker
        .iter()
        .map(|entry| {
            let def = &entry.definition;
            let name = def["name"].as_str().unwrap_or_default();
            let roles = entry.mcp.map(|m| core_roles(m.core)).unwrap_or_default();
            let mode = if roles.is_empty() { "deferred" } else { "core" };
            let judge = entry.mcp.map(|m| judge_label(m.judge)).unwrap_or("denied");
            let phrase = entry.mcp.map(|m| m.phrase).unwrap_or_default();
            let mut obj = json!({
                "name": name,
                "family": entry.family,
                "description": def["description"].as_str().unwrap_or_default(),
                "read_only": is_read_only(def, None),
                "exposure": {
                    "mode": mode,
                    "core_roles": roles,
                    "phrase": phrase,
                    "judge": judge,
                    "improve_only": entry.improve_only,
                    "room_judge_only": entry.room_judge_only,
                },
                "inputSchema": def["inputSchema"],
            });
            if let Some(annotations) = def.get("annotations") {
                obj["annotations"] = annotations.clone();
            }
            obj
        })
        .collect();

    let chat_json: Vec<Value> = chat_bridge
        .iter()
        .map(|entry| {
            let def = &entry.definition;
            let mut obj = json!({
                "name": def["name"].as_str().unwrap_or_default(),
                "description": def["description"].as_str().unwrap_or_default(),
                "read_only": is_read_only(def, None),
                "opt_in": entry.opt_in,
                "inputSchema": def["inputSchema"],
            });
            if let Some(annotations) = def.get("annotations") {
                obj["annotations"] = annotations.clone();
            }
            obj
        })
        .collect();

    json!({
        "spec": "control-mcp-tools/v1",
        "protocol": "Model Context Protocol (JSON-RPC 2.0)",
        "server": "control",
        "transports": {
            "operator_http": {
                "endpoint": "/mcp",
                "cli": "control tool NAME [JSON]",
                "discovery": "control tool --list [--json] | --schema NAME"
            },
            "operator_stdio": {
                "command": "control mcp",
                "description": "Read-only operator bridge plus local sandboxed tools and approval requests"
            },
            "chat_bridge": {
                "command": "control mcp --chat",
                "description": "Operator chat and knowledge stdio bridge"
            },
            "worker": {
                "description": "In-container worker MCP broker; deferred tools load on demand via control_tool_search"
            }
        },
        "counts": {
            "operator": operator.len(),
            "operator_http": operator_http,
            "operator_stdio": operator_stdio,
            "worker": worker.len(),
            "chat_bridge": chat_bridge.len()
        },
        "surfaces": {
            "operator": operator_json,
            "worker": worker_json,
            "chat_bridge": chat_json
        }
    })
}

fn push_escaped(out: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
}

fn short_summary(description: &str) -> String {
    let flat: String = description.split_whitespace().collect::<Vec<_>>().join(" ");
    let first = flat
        .split_once(". ")
        .map(|(head, _)| format!("{head}."))
        .unwrap_or(flat);
    if first.chars().count() > 120 {
        let mut clipped: String = first.chars().take(117).collect();
        clipped.push_str("...");
        clipped
    } else {
        first
    }
}

fn schema_type(schema: &Value) -> String {
    if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
        return reference.rsplit('/').next().unwrap_or(reference).to_owned();
    }
    if let Some(t) = schema.get("type") {
        match t {
            Value::String(s) => {
                if s == "array"
                    && let Some(items) = schema.get("items")
                {
                    return format!("array<{}>", schema_type(items));
                }
                return s.clone();
            }
            Value::Array(arr) => {
                let parts: Vec<&str> = arr.iter().filter_map(Value::as_str).collect();
                if !parts.is_empty() {
                    return parts.join(" | ");
                }
            }
            _ => {}
        }
    }
    if let Some(c) = schema.get("const") {
        return format!("const({c})");
    }
    if let Some(variants) = schema
        .get("oneOf")
        .or_else(|| schema.get("anyOf"))
        .and_then(Value::as_array)
    {
        let parts: Vec<String> = variants.iter().map(schema_type).collect();
        if !parts.is_empty() {
            return parts.join(" | ");
        }
    }
    "any".to_owned()
}

fn schema_constraints(schema: &Value) -> Vec<String> {
    let mut parts = Vec::new();
    if let Some(values) = schema.get("enum").and_then(Value::as_array) {
        let items: Vec<String> = values
            .iter()
            .map(|v| v.as_str().map(str::to_owned).unwrap_or_else(|| v.to_string()))
            .collect();
        parts.push(format!("enum: {}", items.join(", ")));
    }
    if let Some(default) = schema.get("default") {
        parts.push(format!("default: {default}"));
    }
    if let (Some(min), Some(max)) = (schema.get("minimum"), schema.get("maximum")) {
        parts.push(format!("range: {min}..={max}"));
    } else if let Some(min) = schema.get("minimum") {
        parts.push(format!("min: {min}"));
    } else if let Some(max) = schema.get("maximum") {
        parts.push(format!("max: {max}"));
    }
    if let (Some(min), Some(max)) = (schema.get("minLength"), schema.get("maxLength")) {
        parts.push(format!("len: {min}..={max}"));
    } else if let Some(min) = schema.get("minLength") {
        parts.push(format!("minLen: {min}"));
    } else if let Some(max) = schema.get("maxLength") {
        parts.push(format!("maxLen: {max}"));
    }
    if let Some(one_of) = schema.get("oneOf").and_then(Value::as_array) {
        let alts: Vec<String> = one_of
            .iter()
            .map(|v| {
                if let Some(c) = v.get("const") {
                    c.to_string()
                } else if let (Some(min), Some(max)) = (v.get("minimum"), v.get("maximum")) {
                    format!("{min}..={max}")
                } else {
                    schema_type(v)
                }
            })
            .collect();
        if !alts.is_empty() {
            parts.push(format!("oneOf: {}", alts.join(" | ")));
        }
    }
    parts
}

fn render_param_table(out: &mut String, schema: &Value) {
    let Some(props) = schema.get("properties").and_then(Value::as_object) else {
        out.push_str("<p class=\"tool-empty\">No parameters.</p>");
        return;
    };
    if props.is_empty() {
        out.push_str("<p class=\"tool-empty\">No parameters.</p>");
        return;
    }
    let required: HashSet<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();

    let sorted: BTreeMap<&String, &Value> = props.iter().collect();
    out.push_str(
        "<table class=\"param-table\"><thead><tr><th>Parameter</th><th>Type</th><th>Req</th><th>Details</th></tr></thead><tbody>",
    );
    for (prop_name, prop_schema) in sorted {
        let is_req = required.contains(prop_name.as_str());
        let ty = schema_type(prop_schema);
        let desc = prop_schema
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let constraints = schema_constraints(prop_schema);
        out.push_str("<tr><td><code>");
        push_escaped(out, prop_name);
        out.push_str("</code></td><td><code>");
        push_escaped(out, &ty);
        out.push_str("</code></td><td>");
        out.push_str(if is_req { "yes" } else { "no" });
        out.push_str("</td><td>");
        if !desc.is_empty() {
            push_escaped(out, desc);
        }
        if !constraints.is_empty() {
            if !desc.is_empty() {
                out.push_str(" <span class=\"param-meta\">(");
            } else {
                out.push_str("<span class=\"param-meta\">");
            }
            push_escaped(out, &constraints.join("; "));
            out.push_str(if !desc.is_empty() { ")</span>" } else { "</span>" });
        }
        out.push_str("</td></tr>");
    }
    out.push_str("</tbody></table>");
}

fn canonicalize_json(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let sorted: BTreeMap<&String, &Value> = map.iter().collect();
            let mut out = Map::with_capacity(map.len());
            for (k, v) in sorted {
                out.insert(k.clone(), canonicalize_json(v));
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(canonicalize_json).collect()),
        other => other.clone(),
    }
}

fn render_surface_section(
    out: &mut String,
    section_id: &str,
    eyebrow: &str,
    title: &str,
    intro: &str,
    tools: &[SurfaceTool],
) {
    out.push_str("<section id=\"");
    out.push_str(section_id);
    out.push_str("\" aria-labelledby=\"");
    out.push_str(section_id);
    out.push_str("-title\">\n<p class=\"eyebrow\">");
    push_escaped(out, eyebrow);
    out.push_str("</p>\n<h2 id=\"");
    out.push_str(section_id);
    out.push_str("-title\">");
    push_escaped(out, title);
    out.push_str(" (");
    out.push_str(&tools.len().to_string());
    out.push_str(")</h2>\n<p>");
    push_escaped(out, intro);
    out.push_str("</p>\n");

    let mut grouped: BTreeMap<&str, Vec<&SurfaceTool>> = BTreeMap::new();
    for tool in tools {
        grouped.entry(tool.family.as_str()).or_default().push(tool);
    }

    out.push_str("<div class=\"tool-index\">\n");
    for (family, group) in &grouped {
        out.push_str("<div class=\"tool-index-group\"><span class=\"tool-index-label\">");
        push_escaped(out, family);
        out.push_str("</span>");
        for tool in group {
            out.push_str("<a href=\"#");
            push_escaped(out, &tool.anchor);
            out.push_str("\">");
            push_escaped(out, &tool.name);
            out.push_str("</a>");
        }
        out.push_str("</div>\n");
    }
    out.push_str("</div>\n");

    for (family, group) in &grouped {
        out.push_str("<h3 class=\"tool-family\">");
        push_escaped(out, family);
        out.push_str("</h3>\n");
        for tool in group {
            out.push_str("<details class=\"tool-card\" id=\"");
            push_escaped(out, &tool.anchor);
            out.push_str("\"><summary><span class=\"tool-head\"><code class=\"tool-name\">");
            push_escaped(out, &tool.name);
            out.push_str("</code><span class=\"tool-badges\">");
            for (kind, label) in &tool.badges {
                out.push_str("<span class=\"badge badge-");
                push_escaped(out, kind);
                out.push_str("\">");
                push_escaped(out, label);
                out.push_str("</span>");
            }
            out.push_str("</span></span><span class=\"tool-summary\">");
            push_escaped(out, &short_summary(&tool.description));
            out.push_str("</span></summary><div class=\"tool-body\"><p>");
            push_escaped(out, &tool.description);
            out.push_str("</p>");
            if let Some(cli) = &tool.cli_hint {
                out.push_str("<p class=\"tool-cli\">CLI: <code>");
                push_escaped(out, cli);
                out.push_str("</code> · <a href=\"#");
                push_escaped(out, &tool.anchor);
                out.push_str("\">#link</a></p>");
            } else {
                out.push_str("<p class=\"tool-cli\"><a href=\"#");
                push_escaped(out, &tool.anchor);
                out.push_str("\">#link</a></p>");
            }
            render_param_table(out, &tool.schema);
            let pretty_schema =
                serde_json::to_string_pretty(&canonicalize_json(&tool.schema)).expect("tool schema serializes");
            out.push_str("<details class=\"schema-raw\"><summary>JSON Schema</summary><pre><code>");
            push_escaped(out, &pretty_schema);
            out.push_str("</code></pre></details></div></details>\n");
        }
    }
    out.push_str("</section>\n");
}

fn render_html(operator: &[OperatorTool], worker: &[WorkerTool], chat_bridge: &[ChatBridgeTool]) -> String {
    let operator_cards: Vec<SurfaceTool> = operator
        .iter()
        .map(|entry| {
            let def = &entry.definition;
            let name = def["name"].as_str().unwrap_or_default().to_owned();
            let read_only = is_read_only(def, Some(entry.checkpoint));
            let mut badges = vec![if read_only {
                ("read", "read-only".to_owned())
            } else {
                ("write", "write".to_owned())
            }];
            if entry.http {
                badges.push(("transport", "http".to_owned()));
            }
            if entry.bridge != Bridge::Hidden {
                badges.push(("transport", format!("stdio:{}", bridge_label(entry.bridge))));
            }
            if def["annotations"]["destructiveHint"].as_bool() == Some(true) {
                badges.push(("warn", "destructive".to_owned()));
            }
            let cli_hint = entry.http.then(|| format!("control tool {name} '{{}}'"));
            SurfaceTool {
                anchor: anchor_id("op", &name),
                name,
                family: entry.family.clone(),
                description: def["description"].as_str().unwrap_or_default().to_owned(),
                badges,
                cli_hint,
                schema: def["inputSchema"].clone(),
            }
        })
        .collect();

    let worker_cards: Vec<SurfaceTool> = worker
        .iter()
        .map(|entry| {
            let def = &entry.definition;
            let name = def["name"].as_str().unwrap_or_default().to_owned();
            let read_only = is_read_only(def, None);
            let mut badges = vec![if read_only {
                ("read", "read-only".to_owned())
            } else {
                ("write", "write".to_owned())
            }];
            let roles = entry.mcp.map(|m| core_roles(m.core)).unwrap_or_default();
            if roles.is_empty() {
                badges.push(("muted", "deferred".to_owned()));
            } else {
                badges.push(("accent", format!("core:{}", roles.join("+"))));
            }
            if let Some(m) = entry.mcp {
                match m.judge {
                    Judge::Allowed => badges.push(("transport", "judge".to_owned())),
                    Judge::Advisor => badges.push(("transport", "advisor".to_owned())),
                    Judge::Denied => {}
                }
            }
            if entry.improve_only {
                badges.push(("warn", "improve-only".to_owned()));
            }
            if entry.room_judge_only {
                badges.push(("transport", "judge-room".to_owned()));
            }
            SurfaceTool {
                anchor: anchor_id("wk", &name),
                name,
                family: entry.family.clone(),
                description: def["description"].as_str().unwrap_or_default().to_owned(),
                badges,
                cli_hint: None,
                schema: def["inputSchema"].clone(),
            }
        })
        .collect();

    let chat_cards: Vec<SurfaceTool> = chat_bridge
        .iter()
        .map(|entry| {
            let def = &entry.definition;
            let name = def["name"].as_str().unwrap_or_default().to_owned();
            let read_only = is_read_only(def, None);
            let mut badges = vec![if read_only {
                ("read", "read-only".to_owned())
            } else {
                ("write", "write".to_owned())
            }];
            if entry.opt_in {
                badges.push(("warn", "opt-in".to_owned()));
            }
            let family = if name.starts_with("knowledge_") {
                "Knowledge".to_owned()
            } else if name.starts_with("control_design_") {
                "Design decisions".to_owned()
            } else {
                "Chats & requests".to_owned()
            };
            SurfaceTool {
                anchor: anchor_id("cb", &name),
                name,
                family,
                description: def["description"].as_str().unwrap_or_default().to_owned(),
                badges,
                cli_hint: None,
                schema: def["inputSchema"].clone(),
            }
        })
        .collect();

    let mut out = String::with_capacity(160 * 1024);
    out.push_str(concat!(
        "<!doctype html>\n",
        "<html lang=\"en\">\n",
        "<head>\n",
        "  <meta charset=\"utf-8\">\n",
        "  <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n",
        "  <meta name=\"color-scheme\" content=\"dark\">\n",
        "  <meta name=\"description\" content=\"Generated MCP tool reference for Control: operator HTTP/CLI tools, worker tools, and chat bridge schemas.\">\n",
        "  <title>Control · MCP tool reference</title>\n",
        "  <link rel=\"stylesheet\" href=\"style.css\">\n",
        "</head>\n",
        "<body>\n",
        "  <header>\n",
        "    <a class=\"wordmark\" href=\"./\">control<span aria-hidden=\"true\">_</span></a>\n",
        "    <nav aria-label=\"Main\"><a href=\"./\">Home</a><a href=\"factory.html\">Factory spec</a><a href=\"tools.html\">MCP tools</a><a href=\"tools.json\">tools.json</a><a href=\"https://github.com/fennecs-system/control\">Source ↗</a></nav>\n",
        "  </header>\n",
        "  <main>\n",
        "    <section class=\"intro\" aria-labelledby=\"title\">\n",
        "      <p class=\"eyebrow\">Generated from inbuilt registry · JSON-RPC 2.0 / MCP</p>\n",
        "      <h1 id=\"title\">MCP tool reference</h1>\n",
        "      <p>Every tool schema compiled into Control, grouped by transport surface. Click any tool to inspect parameters and raw JSON Schema, or download the machine-readable specification at <a href=\"tools.json\">tools.json</a>.</p>\n",
        "      <div class=\"surface-nav\">\n",
        "        <a class=\"button\" href=\"#operator\">Operator tools (",
    ));
    out.push_str(&operator_cards.len().to_string());
    out.push_str(")</a>\n        <a class=\"button\" href=\"#worker\">Worker tools (");
    out.push_str(&worker_cards.len().to_string());
    out.push_str(")</a>\n        <a class=\"button\" href=\"#chat-bridge\">Chat MCP bridge (");
    out.push_str(&chat_cards.len().to_string());
    out.push_str(concat!(
        ")</a>\n",
        "      </div>\n",
        "      <pre><code># Discover or invoke operator tools against a running node\n",
        "control tool --list\n",
        "control tool --schema control_lambda_run\n",
        "control tool control_policy_get '{}'\n\n",
        "# Register stdio bridges with Claude Code or Codex\n",
        "control mcp          # read-only + local sandboxed tools\n",
        "control mcp --chat   # chat &amp; knowledge bridge</code></pre>\n",
        "    </section>\n",
    ));

    render_surface_section(
        &mut out,
        "operator",
        "HTTP /mcp · CLI control tool · stdio control mcp",
        "Operator MCP tools",
        "Authenticated operator operations served at POST /mcp and via control tool NAME [JSON]. Tools marked stdio:* are also exposed by control mcp.",
        &operator_cards,
    );

    render_surface_section(
        &mut out,
        "worker",
        "In-container worker MCP broker",
        "Worker MCP tools",
        "Tools available to agent turns inside isolated containers. Core tools load at turn start for the listed roles; deferred tools load on demand via control_tool_search.",
        &worker_cards,
    );

    render_surface_section(
        &mut out,
        "chat-bridge",
        "stdio control mcp --chat",
        "Chat MCP bridge tools",
        "Operator chat and knowledge bridge for driving Control DMs from external harnesses. Opt-in tools require enabling the matching permission in Manage -> Permissions.",
        &chat_cards,
    );

    out.push_str(concat!(
        "  </main>\n",
        "  <footer><span>control_</span><a href=\"./\">Home</a><a href=\"factory.html\">Factory spec</a><a href=\"tools.json\">tools.json</a><a href=\"https://github.com/fennecs-system/control/blob/main/docs/LAMBDAS-AND-HOOKS.md\">Lambdas &amp; Hooks ↗</a><a href=\"https://github.com/fennecs-system/control#readme\">README ↗</a></footer>\n",
        "</body>\n",
        "</html>\n",
    ));
    out
}

fn render_factory_spec_html(schema: &Value) -> io::Result<String> {
    let spec_id = schema["x-spec"].as_str().unwrap_or("control-factory/v1");
    let description = schema["description"].as_str().unwrap_or_default();
    let defs = schema["$defs"]
        .as_object()
        .ok_or_else(|| io::Error::other("factory.schema.json missing $defs object"))?;
    let top_props = schema["properties"]
        .as_object()
        .ok_or_else(|| io::Error::other("factory.schema.json missing top-level properties"))?;
    let examples = schema["examples"]
        .as_array()
        .ok_or_else(|| io::Error::other("factory.schema.json missing examples array"))?;

    let mut out = String::with_capacity(64 * 1024);
    out.push_str(concat!(
        "<!doctype html>\n",
        "<html lang=\"en\">\n",
        "<head>\n",
        "  <meta charset=\"utf-8\">\n",
        "  <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n",
        "  <meta name=\"color-scheme\" content=\"dark\">\n",
        "  <meta name=\"description\" content=\"Open Factory Spec for Control (control-factory/v1): declarative JSON blueprints for named lambdas, verified harness policy, hooks, rooms, and scheduled bots.\">\n",
        "  <title>Control · Open Factory Spec</title>\n",
        "  <link rel=\"stylesheet\" href=\"style.css\">\n",
        "</head>\n",
        "<body>\n",
        "  <header>\n",
        "    <a class=\"wordmark\" href=\"./\">control<span aria-hidden=\"true\">_</span></a>\n",
        "    <nav aria-label=\"Main\"><a href=\"./\">Home</a><a href=\"factory.html\">Factory spec</a><a href=\"tools.html\">MCP tools</a><a href=\"factory.schema.json\">factory.schema.json</a><a href=\"https://github.com/fennecs-system/control\">Source ↗</a></nav>\n",
        "  </header>\n",
        "  <main>\n",
        "    <section class=\"intro\" aria-labelledby=\"title\">\n",
        "      <p class=\"eyebrow\">Open Factory Spec · ",
    ));
    push_escaped(&mut out, spec_id);
    out.push_str(" · JSON Schema Draft 2020-12</p>\n      <h1 id=\"title\">Open Factory Spec</h1>\n      <p>");
    push_escaped(&mut out, description);
    out.push_str(concat!(
        "</p>\n",
        "      <div class=\"surface-nav\">\n",
        "        <a class=\"button\" href=\"#schema\">Top-level resources</a>\n",
        "        <a class=\"button\" href=\"#definitions\">Resource schemas</a>\n",
        "        <a class=\"button\" href=\"#contracts\">Hook &amp; HTTP contracts</a>\n",
        "        <a class=\"button\" href=\"#examples\">Examples</a>\n",
        "        <a class=\"button\" href=\"factory.schema.json\">factory.schema.json</a>\n",
        "      </div>\n",
        "      <pre><code># Preview and apply a factory blueprint (operator)\n",
        "control apply factory.json --dry-run\n",
        "control apply factory.json\n\n",
        "# Review agent-proposed factories (control_factory_propose)\n",
        "control gate list\n",
        "control gate decide factory PROPOSAL_ID allow</code></pre>\n",
        "    </section>\n",
        "    <section class=\"features\" aria-label=\"Core invariants\">\n",
        "      <article><h2>Policy-free core</h2><p>Schedules, active windows, turn hooks, ephemeral lambdas, and rooms compose cleanly. Quota, pricing, and anti-affinity logic stay in blueprints, not hardcoded in Control.</p></article>\n",
        "      <article><h2>Vault boundary</h2><p>Containers stay <code>--network none</code> and credential-free. Vault <code>secret_headers</code> are operator-only, injected strictly on the host side, and refused from worker proposals.</p></article>\n",
        "      <article><h2>Atomic &amp; verified</h2><p>All fields validate before mutation, Tier A <code>policy</code> passes Control's exact TCB safety verifier, and any failure rolls back node state cleanly.</p></article>\n",
        "    </section>\n",
        "    <section id=\"schema\" aria-labelledby=\"schema-title\">\n",
        "      <p class=\"eyebrow\">Root object · additionalProperties: false · max 64 total items · max 256 KiB CLI file</p>\n",
        "      <h2 id=\"schema-title\">Top-level blueprint resources</h2>\n",
        "      <p>Apply order is deterministic: <code>lambdas</code> → <code>policy</code> / <code>policy_bounds</code> → <code>defaults</code> → <code>rooms</code> → <code>bots</code>. Re-applying an unchanged blueprint is a no-op.</p>\n",
    ));
    render_param_table(&mut out, schema);
    out.push_str(concat!(
        "      <h3>Operator vs worker trust boundary</h3>\n",
        "      <table class=\"param-table\">\n",
        "        <thead><tr><th>Capability</th><th>Operator (<code>control apply</code> / <code>control_factory_apply</code>)</th><th>Worker (<code>control_factory_propose</code>)</th></tr></thead>\n",
        "        <tbody>\n",
        "          <tr><td>Validate &amp; plan (<code>dry_run: true</code>)</td><td>Allowed</td><td>Allowed</td></tr>\n",
        "          <tr><td>Mutate node state</td><td>Direct atomic apply</td><td>Queues operator gate (<code>kind: &quot;factory&quot;</code>)</td></tr>\n",
        "          <tr><td>Bind vault <code>secret_headers</code></td><td>Allowed (host-only resolution)</td><td>Refused outright</td></tr>\n",
        "          <tr><td>Approval path</td><td>Direct</td><td><code>control_gate_decide</code> / <code>control gate decide factory ID allow|deny</code></td></tr>\n",
        "        </tbody>\n",
        "      </table>\n",
        "    </section>\n",
        "    <section id=\"definitions\" aria-labelledby=\"definitions-title\">\n",
        "      <p class=\"eyebrow\">Generated from docs/factory.schema.json · verified against Rust Blueprint types</p>\n",
        "      <h2 id=\"definitions-title\">Resource schemas ($defs)</h2>\n",
        "      <div class=\"tool-index\">\n",
        "        <div class=\"tool-index-group\"><span class=\"tool-index-label\">Top-level</span>",
    ));
    for key in top_props.keys() {
        out.push_str("<a href=\"#schema\">");
        push_escaped(&mut out, key);
        out.push_str("</a>");
    }
    out.push_str("</div>\n        <div class=\"tool-index-group\"><span class=\"tool-index-label\">$defs</span>");
    for name in defs.keys() {
        let anchor = anchor_id("def", name);
        out.push_str("<a href=\"#");
        push_escaped(&mut out, &anchor);
        out.push_str("\">");
        push_escaped(&mut out, name);
        out.push_str("</a>");
    }
    out.push_str("</div>\n      </div>\n");

    let primary_defs = [
        "LambdaSpec",
        "SecretHeader",
        "DefaultsSpec",
        "RoomSpec",
        "BotSpec",
        "PolicyBundle",
        "SafetyBounds",
    ];
    let mut ordered_defs: Vec<&str> = primary_defs
        .iter()
        .copied()
        .filter(|name| defs.contains_key(*name))
        .collect();
    for name in defs.keys() {
        if !ordered_defs.contains(&name.as_str()) {
            ordered_defs.push(name.as_str());
        }
    }

    for name in ordered_defs {
        let def = &defs[name];
        let anchor = anchor_id("def", name);
        let desc = def["description"].as_str().unwrap_or("");
        let kind = schema_type(def);
        let is_open = matches!(name, "LambdaSpec" | "BotSpec");
        out.push_str("      <details class=\"tool-card\" id=\"");
        push_escaped(&mut out, &anchor);
        if is_open {
            out.push_str("\" open>\n");
        } else {
            out.push_str("\">\n");
        }
        out.push_str("        <summary><div class=\"tool-head\"><span class=\"tool-name\">");
        push_escaped(&mut out, name);
        out.push_str("</span><span class=\"tool-badges\"><span class=\"badge badge-accent\">");
        push_escaped(&mut out, &kind);
        out.push_str("</span>");
        if name == "SecretHeader" {
            out.push_str("<span class=\"badge badge-warn\">operator-only</span>");
        }
        if def.get("additionalProperties").and_then(Value::as_bool) == Some(false) {
            out.push_str("<span class=\"badge badge-read\">strict</span>");
        }
        out.push_str("</span></div>");
        if !desc.is_empty() {
            out.push_str("<span class=\"tool-summary\">");
            push_escaped(&mut out, &short_summary(desc));
            out.push_str("</span>");
        }
        out.push_str("</summary>\n        <div class=\"tool-body\">\n");
        if !desc.is_empty() {
            out.push_str("          <p>");
            push_escaped(&mut out, desc);
            out.push_str("</p>\n");
        }
        if def.get("properties").is_some() {
            render_param_table(&mut out, def);
        }
        let raw_json = serde_json::to_string_pretty(def).map_err(io::Error::other)?;
        out.push_str("          <details class=\"schema-raw\"><summary>Raw JSON Schema</summary><pre><code>");
        push_escaped(&mut out, &raw_json);
        out.push_str("</code></pre></details>\n        </div>\n      </details>\n");
    }

    out.push_str(concat!(
        "    </section>\n",
        "    <section id=\"contracts\" aria-labelledby=\"contracts-title\">\n",
        "      <p class=\"eyebrow\">Runtime contracts</p>\n",
        "      <h2 id=\"contracts-title\">Turn hooks and host-brokered HTTP</h2>\n",
        "      <h3>pre_turn hook contract (stdin → stdout)</h3>\n",
        "      <p>Input JSON includes <code>chat_id</code>, <code>run_id</code>, <code>attempt_index</code>, <code>objective</code>, <code>current_model</code>, <code>role</code>, <code>persona</code>, <code>parent_model</code>, <code>team_models[]</code>, <code>lenses[]</code>, <code>is_bot</code>, <code>retry_count</code>, <code>unix_seconds</code>, <code>local_hour</code>, <code>local_minute</code>, <code>available_models[]</code>, <code>usage</code> (<code>unknown</code>, <code>window_1h_tokens</code>, <code>window_24h_tokens</code>), and <code>signals[]</code> from <code>defaults.signal_room</code>.</p>\n",
        "      <pre><code>{\n",
        "  \"model\": \"claude:sonnet\",\n",
        "  \"note\": \"Optional context prepended to the turn (max 4,000 chars)\",\n",
        "  \"skip_reason\": null,\n",
        "  \"defer_seconds\": 120,\n",
        "  \"defer_reason\": \"Hold turn in Queued without burning a tick\"\n",
        "}</code></pre>\n",
        "      <h3>post_turn hook contract (stdin → stdout)</h3>\n",
        "      <p>Receives turn status, timing, model, reply preview, and token counts; returns optional <code>{\"metrics\": {\"score\": 1.0}, \"note\": \"...\"}</code> (up to 32 finite numeric metrics).</p>\n",
        "      <h3>Host-brokered lambda HTTP(S) mailbox</h3>\n",
        "      <p>Containers with <code>allowed_origins</code> stay <code>--network none</code> with <code>--read-only</code> rootfs. Write one newline-terminated JSON request to <code>$CONTROL_HTTP_REQ_FILE</code> (<code>/run/control-http/req.json</code>, kernel-bounded by <code>RLIMIT_FSIZE</code>) and read the host response from read-only <code>$CONTROL_HTTP_RES_DIR/res-&lt;id&gt;.json</code> (<code>/run/control-http/res</code>). Hard caps: 16 requests/run, 1 MiB request body, 2 MiB response body, 3 redirects, public unicast DNS only, exact-origin vault headers stripped on cross-origin redirects.</p>\n",
        "      <pre><code># Request written to /run/control-http/req.json (newline-terminated)\n",
        "{\"id\":\"1\",\"method\":\"POST\",\"url\":\"https://api.example.com/v1/ocr\",\"headers\":{},\"body\":\"...\"}\n\n",
        "# Response written atomically by host to /run/control-http/res/res-1.json\n",
        "{\"ok\":true,\"status\":200,\"url\":\"https://api.example.com/v1/ocr\",\"headers\":{},\"body\":\"...\",\"truncated\":false}</code></pre>\n",
        "    </section>\n",
        "    <section id=\"examples\" aria-labelledby=\"examples-title\">\n",
        "      <p class=\"eyebrow\">Test-verified examples from factory.schema.json</p>\n",
        "      <h2 id=\"examples-title\">Complete blueprint examples</h2>\n",
    ));
    let labels = [
        (
            "Operator blueprint (lambdas + secret_headers + Tier A policy + defaults + room + daily bot)",
            "Apply directly with control apply factory.json --dry-run / control apply factory.json.",
        ),
        (
            "Worker-proposable blueprint (no secret_headers)",
            "Valid for control_factory_propose (dry_run=true to validate, dry_run=false to queue operator approval gate).",
        ),
    ];
    for (idx, example) in examples.iter().enumerate() {
        let (heading, note) = labels
            .get(idx)
            .copied()
            .unwrap_or(("Example blueprint", "Valid against control-factory/v1."));
        let pretty = serde_json::to_string_pretty(example).map_err(io::Error::other)?;
        out.push_str("      <h3>");
        push_escaped(&mut out, heading);
        out.push_str("</h3>\n      <p>");
        push_escaped(&mut out, note);
        out.push_str("</p>\n      <pre><code>");
        push_escaped(&mut out, &pretty);
        out.push_str("</code></pre>\n");
    }
    out.push_str(concat!(
        "    </section>\n",
        "  </main>\n",
        "  <footer><span>control_</span><a href=\"./\">Home</a><a href=\"tools.html\">MCP tools</a><a href=\"factory.schema.json\">factory.schema.json</a><a href=\"https://github.com/fennecs-system/control/blob/main/docs/FACTORY-SPEC.md\">FACTORY-SPEC.md ↗</a><a href=\"https://github.com/fennecs-system/control#readme\">README ↗</a></footer>\n",
        "</body>\n",
        "</html>\n",
    ));
    Ok(out)
}

fn generate_from_catalogue(catalogue: &Value) -> io::Result<(String, String)> {
    let operator = collect_operator(catalogue)?;
    let worker = collect_worker(catalogue)?;
    let chat_bridge = collect_chat_bridge(catalogue)?;
    let spec = build_spec(&operator, &worker, &chat_bridge);
    let json_text = serde_json::to_string_pretty(&spec).map_err(io::Error::other)? + "\n";
    let html_text = render_html(&operator, &worker, &chat_bridge);
    Ok((json_text, html_text))
}

fn build_site(catalogue_path: &Path, static_dir: &Path, out_dir: &Path) -> io::Result<()> {
    let raw = fs::read_to_string(catalogue_path)?;
    let catalogue: Value = serde_json::from_str(&raw).map_err(io::Error::other)?;
    let (json_text, html_text) = generate_from_catalogue(&catalogue)?;
    let raw_factory = fs::read_to_string(static_dir.join("factory.schema.json"))?;
    let factory_schema: Value = serde_json::from_str(&raw_factory).map_err(io::Error::other)?;
    let factory_html = render_factory_spec_html(&factory_schema)?;

    fs::create_dir_all(out_dir)?;
    for file in STATIC_FILES {
        fs::copy(static_dir.join(file), out_dir.join(file))?;
    }
    fs::write(out_dir.join("tools.json"), json_text)?;
    fs::write(out_dir.join("tools.html"), html_text)?;
    fs::write(out_dir.join("factory.html"), factory_html)?;
    Ok(())
}

fn main() -> io::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let cfg = Config::parse(&args)?;
    build_site(&cfg.catalogue, &cfg.static_dir, &cfg.out_dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf()
    }

    #[test]
    fn generates_valid_zero_js_mcp_spec_from_pinned_catalogue() {
        let root = repo_root();
        let raw = fs::read_to_string(root.join("tests/fixtures/tool_catalogue.json")).unwrap();
        let catalogue: Value = serde_json::from_str(&raw).unwrap();
        let (json_text, html_text) = generate_from_catalogue(&catalogue).unwrap();

        let parsed: Value = serde_json::from_str(&json_text).unwrap();
        assert_eq!(parsed["spec"], "control-mcp-tools/v1");
        assert_eq!(
            parsed["counts"]["operator"].as_u64().unwrap() as usize,
            tool_policy::POLICIES.len()
        );
        for surface in ["operator", "worker", "chat_bridge"] {
            let tools = parsed["surfaces"][surface].as_array().unwrap();
            assert!(
                tools.iter().all(|t| !t["name"].as_str().unwrap().contains('.')),
                "All tools on surface '{surface}' must use unified underscore names"
            );
        }
        let workers = parsed["surfaces"]["worker"].as_array().unwrap();
        let lambda = workers
            .iter()
            .find(|w| w["name"] == "control_lambda_run")
            .expect("control_lambda_run must be present");
        assert_eq!(lambda["exposure"]["judge"], "allowed");
        for room_tool in ["control_room_watch", "control_room_notifications", "control_room_ack"] {
            assert!(
                workers.iter().any(|w| w["name"] == room_tool),
                "Missing worker room tool {room_tool}"
            );
        }

        assert!(!html_text.contains("<script"), "Generated HTML must stay zero-JS");
        let mut anchors = HashSet::new();
        for segment in html_text.split("<details class=\"tool-card\" id=\"").skip(1) {
            let id = segment.split('"').next().unwrap();
            assert!(anchors.insert(id), "Duplicate HTML anchor id: {id}");
        }
        let total = parsed["counts"]["operator"].as_u64().unwrap()
            + parsed["counts"]["worker"].as_u64().unwrap()
            + parsed["counts"]["chat_bridge"].as_u64().unwrap();
        assert_eq!(anchors.len(), total as usize);
    }

    #[test]
    fn build_site_emits_complete_pages_bundle() {
        let root = repo_root();
        let out = std::env::temp_dir().join(format!("control-pages-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&out);
        build_site(
            &root.join("tests/fixtures/tool_catalogue.json"),
            &root.join("docs"),
            &out,
        )
        .unwrap();
        for file in [
            "index.html",
            "style.css",
            ".nojekyll",
            "tools.html",
            "tools.json",
            "factory.html",
            "factory.schema.json",
        ] {
            assert!(out.join(file).is_file(), "Missing generated site file: {file}");
        }
        let factory_html = fs::read_to_string(out.join("factory.html")).unwrap();
        assert!(!factory_html.contains("<script"), "factory.html must stay zero-JS");
        for section in [
            "control-factory/v1",
            "LambdaSpec",
            "BotSpec",
            "PolicyBundle",
            "SecretHeader",
        ] {
            assert!(factory_html.contains(section), "factory.html missing {section}");
        }
        let _ = fs::remove_dir_all(&out);
    }
}
