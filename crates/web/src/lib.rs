//! Control's standalone Web frontend and pure HTML rendering primitives.
//!
//! Never depends on the `control` server crate, `State`, or `Store`.
//! - `html`: pure HTML escaping, form decoding, and minimal error pages shared
//!   across pages and views.
//! - `proxy`: standalone local Web frontend (`control web --server ORIGIN`)
//!   that serves the browser on loopback while talking to a remote Control
//!   backend over LAN HTTP or verified HTTPS (including live SSE `/events`).
pub mod html;
pub mod proxy;
