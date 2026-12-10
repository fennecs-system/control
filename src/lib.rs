//! The Control server: application state, operations and the HTTP server.
//! `src/main.rs` only hands the command line to [`run`].
pub mod build_info;
pub mod permissions;

mod access;
mod accounts;
mod agent_host;
mod agent_message;
mod application;
mod approvals;
mod artifacts;
mod auto_approval;
mod backend;
mod bots;
#[path = "../tools/browser/main.rs"]
mod browser;
mod browser_ui;
mod build_environment;
mod callsigns;
mod channel_settings;
mod channel_tools;
mod chat;
mod cleanup;
mod collective;
mod command_jobs;
mod conversation;
mod conversations;
mod delegated_results;
mod delegation;
mod design;
mod history;
mod history_view;
mod hooks;
mod host_shell;
mod ids;
mod inference;
mod observe;
mod operator_integrations;
mod operator_tools;
mod pagination;
mod turn_context;
#[path = "../tools/service-runner/frame.rs"]
#[allow(dead_code)]
mod watch_frame;
mod watches;
use control_agent::child;
use control_config as config;
use control_identity as identity;
use control_ingress as discord;
use control_url_names as url_names;
mod attempt_control;
mod cli;
mod compaction;
mod desktop_setup;
mod doctor;
mod engine;
mod factory;
mod federation;
mod github;
mod goal;
mod google_connect;
mod google_tools;
mod grants;
mod graph_search;
mod graveyard;
mod guidance;
mod integrations;
mod intel;
mod knowledge;
mod knowledge_tools;
mod lambdas;
mod lens_library;
mod lens_ui;
mod lifecycle;
mod live_updates;
mod local_agent;
mod logins;
mod mcp_chat;
mod mcp_http;
mod mcp_stdio;
mod model_calls;
mod navigation;
mod node_secrets;
mod packages;
mod pages;
#[cfg(test)]
#[path = "server/tests/performance.rs"]
mod performance;
mod permissions_page;
mod personas;
mod ports;
#[path = "server/posts.rs"]
mod posts;
mod previews;
mod process_tree;
mod projects;
mod provider_sign_in;
mod providers;
mod recovery;
mod rooms;
mod runtime;
mod rust_bench;
mod scheduler;
mod scores;
mod secrets_cli;
mod secrets_web;
mod server;
mod services;
mod session_http;
mod shutdown;
mod solver;
mod spawning;
mod state;
mod storage;
mod store;
#[cfg(test)]
mod test_support;
mod texts;
mod tool_catalog;
#[cfg(test)]
mod tool_docs;
mod tool_registry;
mod toolbox;
mod tools_http;
mod usage;
mod vault_gate;
mod web_access;
mod web_assets;
mod worker;
mod worker_profile;
mod worker_tools;

pub use cli::run;
pub(crate) use pages::{
    Sidebar, dm_shell, error_page, escape, escape_into, fields, legacy_session_location, public_page_with, render_with,
    shell_with_dms, shell_with_heading, stylesheet,
};
#[cfg(test)]
pub(crate) use pages::{public_page, render};
pub(crate) use server::routes::{Read, Reply, unavailable};
pub(crate) use state::State;
use store::Store;

#[cfg(test)]
#[path = "server/tests/responsiveness_tests.rs"]
mod responsiveness_tests;

#[cfg(test)]
#[path = "server/tests/url_names_tests.rs"]
mod url_names_tests;

#[cfg(test)]
#[path = "server/tests/ui_previews.rs"]
mod ui_previews;

#[cfg(test)]
#[path = "server/tests/cancel.rs"]
mod cancel_tests;
#[cfg(test)]
#[path = "server/tests/page_bytes.rs"]
mod page_bytes;
#[cfg(test)]
#[path = "server/tests/snapshots.rs"]
mod snapshots;
#[cfg(test)]
#[path = "server/tests/write_release.rs"]
mod write_release;
