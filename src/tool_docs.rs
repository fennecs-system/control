//! Generates the static MCP tool reference (`docs/tools.json` and `docs/tools.html`)
//! directly from Control's compiled-in tool registries. Pure Rust + static HTML/CSS;
//! zero JavaScript. Pinned by unit test so published docs never drift from live schemas.

use crate::permissions::Approvals;
use crate::tool_registry::{Bridge, Entry};
use control_context::{Judge, Mcp, Tool, roles};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashSet};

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

fn normalize_worker_name(def: &mut Value) -> String {
    let raw = def["name"].as_str().unwrap_or_default().to_owned();
    let normalized = control_context::worker_name(&raw)
        .map(str::to_owned)
        .unwrap_or_else(|| raw.replace('.', "_"));
    def["name"] = json!(normalized);
    normalized
}

fn is_read_only(definition: &Value, checkpoint: Option<bool>) -> bool {
    if let Some(flag) = definition["annotations"]["readOnlyHint"].as_bool() {
        return flag;
    }
    checkpoint.map(|c| !c).unwrap_or(false)
}

fn collect_operator() -> Vec<(&'static Entry, String)> {
    crate::tool_registry::entries()
        .iter()
        .map(|entry| {
            let (family, _) = catalog_meta(entry.name());
            (entry, family)
        })
        .collect()
}

fn collect_worker() -> Vec<(Value, String, Option<&'static Mcp>, bool, bool)> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let non_improve: HashSet<String> = crate::tool_registry::worker_definitions(false)
        .into_iter()
        .map(|mut v| normalize_worker_name(&mut v))
        .collect();
    for mut def in crate::tool_registry::worker_definitions(true) {
        let name = normalize_worker_name(&mut def);
        if !seen.insert(name.clone()) {
            continue;
        }
        let (family, mcp) = catalog_meta(&name);
        let improve_only = !non_improve.contains(&name);
        out.push((def, family, mcp, improve_only, false));
    }
    let mut non_judge_rooms = HashSet::new();
    for mut def in crate::rooms::worker_definitions(false) {
        let name = normalize_worker_name(&mut def);
        non_judge_rooms.insert(name.clone());
        if !seen.insert(name.clone()) {
            continue;
        }
        let (family, mcp) = catalog_meta(&name);
        out.push((def, family, mcp, false, false));
    }
    for mut def in crate::rooms::worker_definitions(true) {
        let name = normalize_worker_name(&mut def);
        if !seen.insert(name.clone()) {
            continue;
        }
        let (family, mcp) = catalog_meta(&name);
        let room_judge_only = !non_judge_rooms.contains(&name);
        out.push((def, family, mcp, false, room_judge_only));
    }
    out
}

fn collect_chat_bridge() -> Vec<(Value, bool)> {
    let all = Approvals {
        folder: true,
        port: true,
        bot: true,
        question: true,
        knowledge: true,
    };
    let default_names: HashSet<String> = crate::mcp_chat::definitions(false, Approvals::default())
        .into_iter()
        .filter_map(|v| v["name"].as_str().map(str::to_owned))
        .collect();
    crate::mcp_chat::definitions(false, all)
        .into_iter()
        .map(|def| {
            let name = def["name"].as_str().unwrap_or_default();
            let opt_in = !default_names.contains(name) || name == "chat_schedule";
            (def, opt_in)
        })
        .collect()
}

/// Builds the machine-readable OpenAPI-style MCP tool specification JSON.
pub(crate) fn spec() -> Value {
    let operator = collect_operator();
    let worker = collect_worker();
    let chat_bridge = collect_chat_bridge();

    let operator_http = operator.iter().filter(|(e, _)| e.http).count();
    let operator_stdio = operator.iter().filter(|(e, _)| e.bridge != Bridge::Hidden).count();

    let operator_json: Vec<Value> = operator
        .iter()
        .map(|(entry, family)| {
            let def = &entry.definition;
            let read_only = is_read_only(def, Some(entry.checkpoint));
            let mut obj = json!({
                "name": entry.name(),
                "family": family,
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
        .map(|(def, family, mcp, improve_only, room_judge_only)| {
            let name = def["name"].as_str().unwrap_or_default();
            let roles = mcp.map(|m| core_roles(m.core)).unwrap_or_default();
            let mode = if roles.is_empty() { "deferred" } else { "core" };
            let judge = mcp.map(|m| judge_label(m.judge)).unwrap_or("denied");
            let phrase = mcp.map(|m| m.phrase).unwrap_or_default();
            let mut obj = json!({
                "name": name,
                "family": family,
                "description": def["description"].as_str().unwrap_or_default(),
                "read_only": is_read_only(def, None),
                "exposure": {
                    "mode": mode,
                    "core_roles": roles,
                    "phrase": phrase,
                    "judge": judge,
                    "improve_only": improve_only,
                    "room_judge_only": room_judge_only,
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
        .map(|(def, opt_in)| {
            let mut obj = json!({
                "name": def["name"].as_str().unwrap_or_default(),
                "description": def["description"].as_str().unwrap_or_default(),
                "read_only": is_read_only(def, None),
                "opt_in": opt_in,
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

pub(crate) fn render_json() -> String {
    serde_json::to_string_pretty(&spec()).expect("MCP tool spec serializes") + "\n"
}

fn push_escaped(out: &mut String, text: &str) {
    crate::escape_into(out, text);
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
    out.push_str("<table class=\"param-table\"><thead><tr><th>Parameter</th><th>Type</th><th>Req</th><th>Details</th></tr></thead><tbody>");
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

    // Group by family in deterministic sorted order.
    let mut grouped: BTreeMap<&str, Vec<&SurfaceTool>> = BTreeMap::new();
    for tool in tools {
        grouped.entry(tool.family.as_str()).or_default().push(tool);
    }

    // Compact jump index.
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

    // Detailed collapsible cards per family.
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

/// Canonicalizes object key ordering so rendered JSON Schema blocks stay stable.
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

/// Renders the static, zero-JS OpenAPI-style MCP tool reference HTML page.
pub(crate) fn render_html() -> String {
    let operator: Vec<SurfaceTool> = collect_operator()
        .into_iter()
        .map(|(entry, family)| {
            let def = &entry.definition;
            let name = entry.name().to_owned();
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
                family,
                description: def["description"].as_str().unwrap_or_default().to_owned(),
                badges,
                cli_hint,
                schema: def["inputSchema"].clone(),
            }
        })
        .collect();

    let worker: Vec<SurfaceTool> = collect_worker()
        .into_iter()
        .map(|(def, family, mcp, improve_only, room_judge_only)| {
            let name = def["name"].as_str().unwrap_or_default().to_owned();
            let read_only = is_read_only(&def, None);
            let mut badges = vec![if read_only {
                ("read", "read-only".to_owned())
            } else {
                ("write", "write".to_owned())
            }];
            let roles = mcp.map(|m| core_roles(m.core)).unwrap_or_default();
            if roles.is_empty() {
                badges.push(("muted", "deferred".to_owned()));
            } else {
                badges.push(("accent", format!("core:{}", roles.join("+"))));
            }
            if let Some(m) = mcp {
                match m.judge {
                    Judge::Allowed => badges.push(("transport", "judge".to_owned())),
                    Judge::Advisor => badges.push(("transport", "advisor".to_owned())),
                    Judge::Denied => {}
                }
            }
            if improve_only {
                badges.push(("warn", "improve-only".to_owned()));
            }
            if room_judge_only {
                badges.push(("transport", "judge-room".to_owned()));
            }
            SurfaceTool {
                anchor: anchor_id("wk", &name),
                name,
                family,
                description: def["description"].as_str().unwrap_or_default().to_owned(),
                badges,
                cli_hint: None,
                schema: def["inputSchema"].clone(),
            }
        })
        .collect();

    let chat_bridge: Vec<SurfaceTool> = collect_chat_bridge()
        .into_iter()
        .map(|(def, opt_in)| {
            let name = def["name"].as_str().unwrap_or_default().to_owned();
            let read_only = is_read_only(&def, None);
            let mut badges = vec![if read_only {
                ("read", "read-only".to_owned())
            } else {
                ("write", "write".to_owned())
            }];
            if opt_in {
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
        "    <nav aria-label=\"Main\"><a href=\"./\">Home</a><a href=\"tools.html\">MCP tools</a><a href=\"tools.json\">tools.json</a><a href=\"https://github.com/fennecs-system/control\">Source ↗</a></nav>\n",
        "  </header>\n",
        "  <main>\n",
        "    <section class=\"intro\" aria-labelledby=\"title\">\n",
        "      <p class=\"eyebrow\">Generated from inbuilt registry · JSON-RPC 2.0 / MCP</p>\n",
        "      <h1 id=\"title\">MCP tool reference</h1>\n",
        "      <p>Every tool schema compiled into Control, grouped by transport surface. Click any tool to inspect parameters and raw JSON Schema, or download the machine-readable specification at <a href=\"tools.json\">tools.json</a>.</p>\n",
        "      <div class=\"surface-nav\">\n",
        "        <a class=\"button\" href=\"#operator\">Operator tools (",
    ));
    out.push_str(&operator.len().to_string());
    out.push_str(")</a>\n        <a class=\"button\" href=\"#worker\">Worker tools (");
    out.push_str(&worker.len().to_string());
    out.push_str(")</a>\n        <a class=\"button\" href=\"#chat-bridge\">Chat MCP bridge (");
    out.push_str(&chat_bridge.len().to_string());
    out.push_str(concat!(
        ")</a>\n",
        "      </div>\n",
        "      <pre><code># Discover or invoke operator tools against a running node\n",
        "control tool --list\n",
        "control tool --schema control.lambda.run\n",
        "control tool control.policy.get '{}'\n\n",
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
        &operator,
    );

    render_surface_section(
        &mut out,
        "worker",
        "In-container worker MCP broker",
        "Worker MCP tools",
        "Tools available to agent turns inside isolated containers. Core tools load at turn start for the listed roles; deferred tools load on demand via control_tool_search.",
        &worker,
    );

    render_surface_section(
        &mut out,
        "chat-bridge",
        "stdio control mcp --chat",
        "Chat MCP bridge tools",
        "Operator chat and knowledge bridge for driving Control DMs from external harnesses. Opt-in tools require enabling the matching permission in Manage -> Permissions.",
        &chat_bridge,
    );

    out.push_str(concat!(
        "  </main>\n",
        "  <footer><span>control_</span><a href=\"./\">Home</a><a href=\"tools.json\">tools.json</a><a href=\"https://github.com/fennecs-system/control/blob/main/docs/LAMBDAS-AND-HOOKS.md\">Lambdas &amp; Hooks ↗</a><a href=\"https://github.com/fennecs-system/control#readme\">README ↗</a></footer>\n",
        "</body>\n",
        "</html>\n",
    ));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_pinned(pinned: &str, actual: &str, temp_name: &str, repo_rel: &str) {
        if actual != pinned {
            let path = std::env::temp_dir().join(temp_name);
            std::fs::write(&path, actual).unwrap();
            let (line, (want, got)) = pinned
                .lines()
                .chain(std::iter::repeat(""))
                .zip(actual.lines().chain(std::iter::repeat("")))
                .enumerate()
                .find(|(_, (want, got))| want != got)
                .unwrap();
            panic!(
                "Generated MCP docs drifted at {repo_rel}:{line}:\n  pinned: {want}\n  actual: {got}\n\
                 Full output: {}\nIf the tool catalogue changed intentionally: cp {} {repo_rel}",
                path.display(),
                path.display(),
                line = line + 1,
            );
        }
    }

    #[test]
    fn generated_mcp_docs_match_inbuilt_catalogue() {
        const PINNED_JSON: &str = include_str!("../docs/tools.json");
        const PINNED_HTML: &str = include_str!("../docs/tools.html");

        let actual_json = render_json();
        let actual_html = render_html();

        // Sanity checks on generated spec structure.
        let parsed: Value = serde_json::from_str(&actual_json).unwrap();
        assert_eq!(parsed["spec"], "control-mcp-tools/v1");
        assert!(parsed["counts"]["operator"].as_u64().unwrap() > 40);
        assert!(parsed["counts"]["worker"].as_u64().unwrap() > 40);
        assert!(parsed["counts"]["chat_bridge"].as_u64().unwrap() > 15);
        let workers = parsed["surfaces"]["worker"].as_array().unwrap();
        assert!(
            workers.iter().all(|w| !w["name"].as_str().unwrap().contains('.')),
            "Worker tools must use normalized underscore names"
        );
        let lambda = workers
            .iter()
            .find(|w| w["name"] == "control_lambda_run")
            .expect("control_lambda_run must be listed in worker surface");
        assert_eq!(lambda["exposure"]["judge"], "allowed");
        for room_tool in ["control_room_watch", "control_room_notifications", "control_room_ack"] {
            assert!(
                workers.iter().any(|w| w["name"] == room_tool),
                "Missing worker room tool {room_tool}"
            );
        }
        assert!(!actual_html.contains("<script"), "Generated HTML must stay zero-JS");
        let mut anchors = HashSet::new();
        for segment in actual_html.split("<details class=\"tool-card\" id=\"").skip(1) {
            let id = segment.split('"').next().unwrap();
            assert!(anchors.insert(id), "Duplicate HTML anchor id: {id}");
        }
        assert_eq!(
            anchors.len(),
            (parsed["counts"]["operator"].as_u64().unwrap()
                + parsed["counts"]["worker"].as_u64().unwrap()
                + parsed["counts"]["chat_bridge"].as_u64().unwrap()) as usize
        );

        if actual_json != PINNED_JSON {
            std::fs::write(std::env::temp_dir().join("control-tools.json"), &actual_json).unwrap();
        }
        if actual_html != PINNED_HTML {
            std::fs::write(std::env::temp_dir().join("control-tools.html"), &actual_html).unwrap();
        }

        assert_pinned(PINNED_JSON, &actual_json, "control-tools.json", "docs/tools.json");
        assert_pinned(PINNED_HTML, &actual_html, "control-tools.html", "docs/tools.html");
    }
}
