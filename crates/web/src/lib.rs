//! Control's standalone Web frontend and pure HTML/SVG rendering crate.
//!
//! Never depends on the `control` server crate, `State`, or `Store`.
//! - `html`: pure HTML escaping, form decoding, and error page.
//! - `navigation`: primary/secondary chrome and Bots tabs.
//! - `collective`: Knowledge review & Access request views.
//! - `tool_catalog`: Tool catalogue search view.
//! - `factory`: Factorio-style Factory Floor schematic SVG + HTML view.
//! - `proxy`: standalone local Web frontend (`control web --server ORIGIN`)
//!   that talks to a remote Control backend over LAN HTTP or verified HTTPS.
pub mod browser;
pub mod collective;
pub mod factory;
pub mod github;
pub mod graveyard;
pub mod html;
pub mod navigation;
pub mod permissions;
pub mod proxy;
pub mod routing;
pub mod tool_catalog;
pub mod tools;
pub mod usage;
