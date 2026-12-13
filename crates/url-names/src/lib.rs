//! Canonical DM links shared by Control and its clients.

pub fn dm(id: &str) -> String {
    format!("/dm/{id}")
}

/// The ID and optional subpage after the DM prefix.
pub fn dm_route(text: &str) -> Option<&str> {
    text.strip_prefix("/dm/")
}

#[cfg(test)]
mod tests;
