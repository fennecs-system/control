//! Shared operator MCP client. No terminal, application state or server routing.
use reqwest::{
    Url,
    blocking::Client,
    header::{ACCEPT, AUTHORIZATION, COOKIE, HeaderMap, HeaderValue},
};
use serde_json::{Value, json};
use std::{
    fs, io,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};
const VERSION: &str = control_mcp::LATEST;
pub mod address;
pub mod channel;
pub mod chats;
pub mod integrations;
pub mod operator;
pub mod updates;
pub use address::ServerAddress;
pub use control_protocol::PortDecision;
use control_context::github;
pub struct Hive {
    client: Client,
    address: ServerAddress,
    endpoint: String,
    next: AtomicU64,
    operator_cookie: HeaderValue,
}

/// The refreshed projection is retained even when approval is not confirmed.
/// A transport failure is an outer error and must not be blindly retried.
pub struct ProjectApproval {
    pub detail: Value,
    pub result: Result<(), String>,
}
impl ProjectApproval {
    fn from_response(detail: Value, request: &str, redirected: bool) -> Self {
        let project = &detail["project"];
        let result = if project["request"] != request {
            Err("Project request changed. Use /open to review it.".into())
        } else if !redirected || project["pending"] == true || !project["grant"].is_string() {
            Err(project["error"]
                .as_str()
                .unwrap_or("Folder was not opened. Use /open to review it or /open /absolute/path to change it.")
                .into())
        } else {
            Ok(())
        };
        Self { detail, result }
    }
}
fn failure(message: impl std::fmt::Display) -> io::Error {
    io::Error::other(message.to_string())
}
/// Explains a refused request; the server's plain-text reason is short and never holds credentials.
fn rejection(status: u16, body: &str) -> String {
    match status {
        401 => "Control refused this machine's operator credential (HTTP 401). This command and `control serve` must use the same CONTROL_STATE_DIR; if the server's state was reset or moved, restart `control serve`.".into(),
        413 => "Control rejected the request as too large (HTTP 413).".into(),
        _ => {
            let reason: String = body.trim().chars().take(200).collect();
            if reason.is_empty() || reason.starts_with('<') {
                format!("Control rejected the request (HTTP {status}).")
            } else {
                format!("Control rejected the request (HTTP {status}): {reason}")
            }
        }
    }
}
/// The HTTP client that carries the operator credential. It follows no
/// redirect, so the credential reaches only the configured origin; an `https`
/// address refuses plain HTTP; TLS certificates are always verified (the
/// builder's default, never relaxed here).
fn operator_client(address: &ServerAddress, cookie: HeaderValue, bearer: Option<HeaderValue>) -> io::Result<Client> {
    let mut headers = HeaderMap::new();
    headers.insert(COOKIE, cookie);
    if let Some(bearer) = bearer {
        headers.insert(AUTHORIZATION, bearer);
    }
    headers.insert(ACCEPT, HeaderValue::from_static("application/json, text/event-stream"));
    headers.insert("mcp-protocol-version", HeaderValue::from_static(VERSION));
    Client::builder()
        .default_headers(headers)
        .redirect(reqwest::redirect::Policy::none())
        .https_only(matches!(address, ServerAddress::Tls { .. }))
        .timeout(Duration::from_secs(3))
        .build()
        .map_err(|_| failure("Cannot create the operator MCP client."))
}
impl Hive {
    /// Private value entry, outside MCP transcripts. The server returns only
    /// metadata and never reflects the request body on failure.
    pub fn save_secret(&self, name: &str, tier: &str, replace: bool, value: &[u8]) -> io::Result<Value> {
        let endpoint = Url::parse(&self.endpoint).map_err(failure)?;
        let mut url = endpoint.join("/secrets/value").map_err(failure)?;
        url.query_pairs_mut()
            .append_pair("name", name)
            .append_pair("tier", tier)
            .append_pair("replace", if replace { "yes" } else { "no" });
        let response = self
            .client
            .post(url)
            .timeout(Duration::from_secs(120))
            .header("Origin", endpoint.origin().ascii_serialization())
            .header("Content-Type", "application/octet-stream")
            .body(value.to_vec())
            .send()
            .map_err(|_| failure("Secret save was not confirmed. Check the vault metadata before retrying."))?;
        let status = response.status();
        let value: Value = response
            .json()
            .map_err(|_| failure("Secret save returned an invalid reply."))?;
        if !status.is_success() {
            return Err(failure(value["error"].as_str().unwrap_or("Secret save failed.")));
        }
        Ok(value)
    }
    pub fn github_write(&mut self, chat: &str, operation: github::Operation) -> io::Result<Value> {
        operation.validate().map_err(failure)?;
        self.tool("control_github_write", json!({"chat_id":chat,"operation":operation}))
    }
    pub fn github_read(&mut self, chat: &str, query: github::Query) -> io::Result<Value> {
        query.validate().map_err(failure)?;
        self.tool("control_github_read", json!({"chat_id":chat,"query":query}))
    }
    #[cfg(feature = "fixture")]
    pub fn fixture(client: Client, endpoint: String) -> Self {
        let origin = Url::parse(&endpoint)
            .and_then(|url| url.join("/"))
            .expect("fixture endpoint");
        Self {
            client,
            address: origin.as_str().parse().expect("fixture origin"),
            endpoint,
            next: AtomicU64::new(0),
            operator_cookie: HeaderValue::from_static("fixture"),
        }
    }
    #[cfg(feature = "fixture")]
    pub fn http(&self) -> &Client {
        &self.client
    }
    #[cfg(feature = "fixture")]
    pub fn operator_cookie(&self) -> &HeaderValue {
        &self.operator_cookie
    }
    /// Submit an operator port decision over `/mcp` (`control.gate.decide`).
    pub fn decide_port(&self, chat: &str, request: &str, decision: PortDecision, loopback: bool) -> io::Result<()> {
        let decision = match decision {
            PortDecision::Allow => "allow",
            PortDecision::Deny => "deny",
        };
        self.call_tool(
            "control.gate.decide",
            json!({
                "kind": "port",
                "chat": chat,
                "request": request,
                "decision": decision,
                "loopback": loopback,
                "seconds": -1,
            }),
        )
        .map(drop)
    }

    /// Accept or reject proposal `claim:N` over `/mcp` (`control.gate.decide`).
    pub fn review_knowledge(&self, id: &str, accept: bool) -> io::Result<()> {
        if !id.starts_with("claim:") {
            return Err(failure("Knowledge proposal IDs look like claim:N"));
        }
        self.call_tool(
            "control.gate.decide",
            json!({
                "kind": "knowledge",
                "request": id,
                "decision": if accept { "accept" } else { "reject" },
            }),
        )
        .map(drop)
    }

    /// Confirm the exact displayed folder request over `/mcp` and read back its
    /// current result once background import finishes.
    pub fn approve_project(&mut self, chat: &str, request: &str) -> io::Result<ProjectApproval> {
        let accepted = self
            .call_tool(
                "control.gate.decide",
                json!({
                    "kind": "folder",
                    "chat": chat,
                    "request": request,
                    "decision": "approve",
                }),
            )
            .is_ok();
        // The server accepts at once and imports in the background; wait for
        // the recorded outcome rather than holding the request open.
        let started = std::time::Instant::now();
        loop {
            let detail = self.tool("control.chat.read", json!({"id":chat}))?;
            if detail["project_importing"] != true || detail["project"]["request"] != request {
                return Ok(ProjectApproval::from_response(detail, request, accepted));
            }
            if started.elapsed() > Duration::from_secs(1800) {
                return Err(failure("Folder import is still running; use /open to check it later."));
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    /// The accounts cooling down, over `/mcp` (`control.accounts.list`).
    pub fn account_notes(&self) -> io::Result<Value> {
        self.call_tool("control.accounts.list", json!({}))
    }
    /// Clear an account's cooldown over `/mcp` (`control.accounts.clear`).
    pub fn clear_account(&self, backend: &str, account: &str) -> io::Result<()> {
        self.call_tool(
            "control.accounts.clear",
            json!({"provider": backend, "account": account}),
        )
        .map(drop)
    }

    /// Dismiss the exact displayed folder request over `/mcp` (`control.gate.decide`).
    pub fn dismiss_project(&self, chat: &str, request: &str) -> io::Result<String> {
        let value = self.call_tool(
            "control.gate.decide",
            json!({
                "kind": "folder",
                "chat": chat,
                "request": request,
                "decision": "dismiss",
            }),
        )?;
        Ok(value["message"]
            .as_str()
            .unwrap_or("Folder request dismissed.")
            .to_owned())
    }

    pub fn address(&self) -> &ServerAddress {
        &self.address
    }
    /// Loads the local operator session token from `CONTROL_OPERATOR_FILE` or
    /// the node state directory, checking private `0600` file permissions.
    pub fn load_operator_token() -> io::Result<String> {
        let path = std::env::var_os("CONTROL_OPERATOR_FILE")
            .map(std::path::PathBuf::from)
            .map(Ok)
            .unwrap_or_else(|| control_config::state("operator-session"))
            .map_err(failure)?;
        let metadata = fs::symlink_metadata(&path)
            .map_err(|_| failure("Start the server first: control serve, then control open."))?;
        use std::os::unix::fs::PermissionsExt;
        if !metadata.is_file() || metadata.permissions().mode() & 0o077 != 0 {
            return Err(failure("Operator credential must be a private regular file."));
        }
        // Only this application consumes the local operator credential. It is never printed or placed in a URL.
        let token = fs::read_to_string(path).map_err(|_| failure("Cannot load operator credential."))?;
        if token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(failure("Invalid operator credential."));
        }
        Ok(token)
    }
    /// The configured server ([`ServerAddress::configured`]).
    pub fn connect_configured() -> io::Result<Self> {
        Self::connect(&ServerAddress::configured()?)
    }
    pub fn connect(address: &ServerAddress) -> io::Result<Self> {
        let token = Self::load_operator_token()?;
        let mut cookie = HeaderValue::from_str(&format!("control_operator={token}"))
            .map_err(|_| failure("Invalid operator credential."))?;
        cookie.set_sensitive(true);
        let mut bearer = HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| failure("Invalid operator credential."))?;
        bearer.set_sensitive(true);
        let mut hive = Self {
            client: operator_client(address, cookie.clone(), Some(bearer))?,
            address: address.clone(),
            endpoint: address.origin().join("mcp").unwrap().to_string(),
            next: AtomicU64::new(0),
            operator_cookie: cookie,
        };
        let init = hive.rpc("initialize", json!({"protocolVersion":VERSION,"capabilities":{},"clientInfo":{"name":"control-harness","version":env!("CARGO_PKG_VERSION")}}))?;
        if init["protocolVersion"] != VERSION {
            return Err(failure("Server negotiated an unsupported MCP version."));
        }
        let response = hive
            .client
            .post(&hive.endpoint)
            .json(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
            .send()
            .map_err(|_| failure("Could not initialize the MCP session."))?;
        if response.status().as_u16() != 202 {
            return Err(failure("Server rejected MCP initialization."));
        }
        Ok(hive)
    }
    pub fn rpc(&mut self, method: &str, params: Value) -> io::Result<Value> {
        self.call_rpc(method, params)
    }
    fn call_rpc(&self, method: &str, params: Value) -> io::Result<Value> {
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let response = self
            .client
            .post(&self.endpoint)
            .timeout(
                if method == "tools/call"
                    && control_context::tool_policy::lookup(params["name"].as_str().unwrap_or(""))
                        .is_some_and(|tool| tool.route == control_context::tool_policy::Route::Toolbox)
                {
                    Duration::from_secs(25)
                } else if method == "tools/call"
                    && matches!(
                        params["name"].as_str(),
                        Some(
                            "control_github_read"
                                | "control_github_write"
                                | "control.github.merge_pr"
                                | "control.google"
                                | "control.secrets"
                                | "control_google_doc"
                                | "control_google_sheet"
                        )
                    )
                {
                    // One PR lookup plus one page/mutation, at most 20 s each.
                    Duration::from_secs(50)
                } else if method == "tools/call"
                    && control_context::tool_policy::checkpoint(params["name"].as_str().unwrap_or(""))
                {
                    // A slow checkpoint must not look like a failure after the server committed it.
                    Duration::from_secs(30)
                } else {
                    Duration::from_secs(3)
                },
            )
            .json(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .send()
            .map_err(|_| failure("Control is unavailable. Reconnecting on the next refresh."))?;
        if !response.status().is_success() {
            let status = response.status().as_u16();
            let body = response.text().unwrap_or_default();
            return Err(failure(rejection(status, &body)));
        }
        let data: Value = response.json().map_err(|_| failure("Invalid MCP response."))?;
        if data["id"] != id || data.get("error").is_some() {
            return Err(failure("MCP request failed."));
        }
        Ok(data["result"].clone())
    }
    pub fn tool(&mut self, name: &str, arguments: Value) -> io::Result<Value> {
        self.call_tool(name, arguments)
    }
    fn call_tool(&self, name: &str, arguments: Value) -> io::Result<Value> {
        let result = self.call_rpc("tools/call", json!({"name":name,"arguments":arguments}))?;
        if result["isError"] == true {
            return Err(failure(
                result["content"][0]["text"].as_str().unwrap_or("Tool request failed."),
            ));
        }
        Ok(result["structuredContent"]["data"].clone())
    }
}

#[cfg(test)]
mod tests;
