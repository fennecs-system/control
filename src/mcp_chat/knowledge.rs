//! The knowledge tools of the chat bridge: each checks its arguments, calls
//! the operator endpoint's `control_knowledge_*` tool of the same purpose and
//! formats its answer as bounded text. Proposing writes only a pending
//! proposal; nothing here reviews one (that stays with the operator, or
//! `control_chat_decide` when Manage → Permissions enables knowledge decisions).
use super::{Remote, clip, number, text};
use serde_json::{Value, json};
use std::io;

/// Copies the optional arguments `keys` that are present.
fn pass(args: &Value, keys: &[&str]) -> Value {
    Value::Object(
        keys.iter()
            .filter_map(|key| {
                args.get(*key)
                    .filter(|v| !v.is_null())
                    .map(|v| ((*key).to_owned(), v.clone()))
            })
            .collect(),
    )
}
fn string<'a>(args: &'a Value, key: &str) -> io::Result<&'a str> {
    args[key]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| io::Error::other(format!("Specify {key}.")))
}
/// `type/name · title — description [revision, saved, links]`.
fn row(entry: &Value) -> String {
    let mut notes = vec![format!("rev {}", entry["revision"].as_u64().unwrap_or(0))];
    if let Some(saved) = entry["updated"].as_u64() {
        notes.push(format!("saved {}", crate::usage::day_label(saved)));
    }
    for (key, label) in [("links", "links"), ("backlinks", "backlinks")] {
        if let Some(n) = entry[key].as_u64().filter(|n| *n > 0) {
            notes.push(format!("{n} {label}"));
        }
    }
    if let Some(missing) = entry["unresolved"].as_array().filter(|m| !m.is_empty()) {
        let names = missing.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ");
        notes.push(format!("unresolved: {}", clip(&names, 200)));
    }
    let description = entry["description"]
        .as_str()
        .map(|d| format!(" — {}", clip(d, 200)))
        .unwrap_or_default();
    format!(
        "{} · {}{description} [{}] ({})",
        text(entry, "path"),
        clip(&text(entry, "title"), 80),
        notes.join(", "),
        text(entry, "id")
    )
}
fn proposal(p: &Value) -> String {
    let why = p["reason"].as_str().or(p["evidence"].as_str()).unwrap_or("");
    format!(
        "{} [{}] {}: {} — {}",
        text(p, "id"),
        text(p, "status"),
        text(p, "kind"),
        clip(&text(p, "title"), 200),
        clip(why, 200)
    )
}

pub(super) fn list(remote: &mut impl Remote, args: &Value) -> io::Result<String> {
    let listed = remote.tool(
        "control_knowledge_list",
        pass(args, &["type", "folder", "offset", "limit"]),
    )?;
    let entries = listed["entries"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let offset = listed["offset"].as_u64().unwrap_or(0);
    let mut out = vec![format!(
        "Notes {}–{} of {}{}",
        offset + u64::from(!entries.is_empty()),
        offset + entries.len() as u64,
        listed["total"].as_u64().unwrap_or(0),
        listed["next_offset"]
            .as_u64()
            .map(|n| format!("; more: offset={n}"))
            .unwrap_or_default()
    )];
    out.extend(entries.iter().map(row));
    let pending = listed["pending"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    if !pending.is_empty() {
        out.push(String::new());
        out.push("Pending note proposals:".into());
        out.extend(pending.iter().map(proposal));
    }
    Ok(out.join("\n"))
}

pub(super) fn read(remote: &mut impl Remote, args: &Value) -> io::Result<String> {
    let read = remote.tool("control_knowledge_read", pass(args, &["id", "name", "offset", "limit"]))?;
    let mut out = vec![format!(
        "{} · {}{}",
        text(&read, "id"),
        clip(&text(&read, "title"), 280),
        if read["admitted"] == true {
            " · admitted claim".to_owned()
        } else {
            format!(" · revision {}", read["revision"].as_u64().unwrap_or(0))
        }
    )];
    for (key, label) in [("path", "Path"), ("type", "Type"), ("description", "Description")] {
        if let Some(value) = read[key].as_str() {
            out.push(format!("{label}: {value}"));
        }
    }
    for (key, label) in [
        ("evidence", "Evidence"),
        ("scope", "Scope"),
        ("validity", "Recheck when"),
    ] {
        if let Some(value) = read[key].as_str() {
            out.push(format!("{label}: {value}"));
        }
    }
    out.push(String::new());
    out.push(text(&read, "body"));
    if let Some(next) = read["next_offset"].as_u64() {
        out.push(format!("… continues: offset={next}"));
    }
    Ok(out.join("\n"))
}

pub(super) fn search(remote: &mut impl Remote, args: &Value) -> io::Result<String> {
    let found = remote.tool("control_knowledge_search", pass(args, &["query", "limit"]))?;
    let results = found["results"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    if results.is_empty() {
        return Ok("No matches. Every word must appear in a note's title, description or body.".into());
    }
    Ok(results
        .iter()
        .map(|r| {
            format!(
                "{} · {} (score {}{})\n  {}",
                text(r, "id"),
                clip(&text(r, "title"), 120),
                r["score"].as_u64().unwrap_or(0),
                if r["admitted"] == true { ", admitted claim" } else { "" },
                text(r, "excerpt")
            )
        })
        .collect::<Vec<_>>()
        .join("\n"))
}

pub(super) fn lookup(remote: &mut impl Remote, args: &Value) -> io::Result<String> {
    let found = remote.tool("control_knowledge_lookup", json!({"name":string(args, "name")?}))?;
    let name = |v: &Value| match v["id"].as_str() {
        Some(id) => format!("{} ({id})", text(v, "name")),
        None => format!("{} (unresolved)", text(v, "name")),
    };
    let names = |key: &str| {
        found[key]
            .as_array()
            .map(|items| items.iter().map(name).collect::<Vec<_>>().join(", "))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "none".into())
    };
    let mut out = vec![match found["found"].as_object() {
        Some(_) => row(&found["found"]),
        None => format!("No note named {} yet.", text(&found, "name")),
    }];
    out.push(format!("Links: {}", clip(&names("links"), 2000)));
    out.push(format!("Backlinks: {}", clip(&names("backlinks"), 2000)));
    if let Some(pending) = found["pending_proposals"].as_array().filter(|p| !p.is_empty()) {
        let ids = pending.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ");
        out.push(format!("Pending proposals: {ids}"));
    }
    Ok(out.join("\n"))
}

pub(super) fn propose(remote: &mut impl Remote, args: &Value) -> io::Result<String> {
    let mut arguments = pass(args, &["reason", "base_revision", "chat"]);
    arguments["note"] = pass(args, &["name", "body", "description", "type", "folder"]);
    let proposed = remote.tool("control_knowledge_propose", arguments)?;
    Ok(format!(
        "Proposed {} [{}] in chat {}. Nothing is written until the operator accepts it in Control (Knowledge → Review, that DM's requests, the TUI or Discord). Follow it with control_knowledge_proposals.",
        text(&proposed, "id"),
        text(&proposed, "status"),
        text(&proposed, "chat")
    ))
}

pub(super) fn proposals(remote: &mut impl Remote, args: &Value) -> io::Result<String> {
    number(args, "limit", 20, 1, 50)?;
    let listed = remote.tool(
        "control_knowledge_proposals",
        pass(args, &["status", "offset", "limit"]),
    )?;
    let items = listed["proposals"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    if items.is_empty() {
        return Ok("No proposals from this caller.".into());
    }
    let mut out = vec![format!(
        "{} of {} proposals, newest first:",
        items.len(),
        listed["total"].as_u64().unwrap_or(0)
    )];
    out.extend(items.iter().map(proposal));
    Ok(out.join("\n"))
}
