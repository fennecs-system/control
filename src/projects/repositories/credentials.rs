//! The GitHub checkout capability uses an operator-selected vault name for an
//! exact repository, separate from the improvement PR integration.
use base64::Engine as _;
use control_secrets::{Secret, SecretName, Store, Tier, UnixSeconds, Unlock};
use serde::{Deserialize, Serialize};
use std::{io, process::Command, time::Duration};
use zeroize::Zeroizing;

const CONFIG: &str = "github-checkout.json";
const CONFIG_LIMIT: usize = 1024;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    repository: String,
    secret: String,
}

impl Binding {
    fn secret_for(&self, repository: &str) -> io::Result<SecretName> {
        if !self.repository.eq_ignore_ascii_case(repository) {
            return Err(io::Error::other(
                "This repository has no vault-backed GitHub checkout binding.",
            ));
        }
        SecretName::try_from(self.secret.as_str()).map_err(|_| io::Error::other("Invalid GitHub checkout vault name."))
    }
}

pub(crate) fn configure(repository: &str, secret: &str) -> io::Result<()> {
    let repository = super::github_repository(repository).map_err(io::Error::other)?;
    let binding = Binding {
        repository: repository.to_owned(),
        secret: secret.to_owned(),
    };
    binding.secret_for(repository)?;
    crate::config::write_private(CONFIG, &serde_json::to_vec(&binding)?)?;
    println!("GitHub checkout authorized for {repository} using vault entry {secret}.");
    Ok(())
}

/// Reads the binding before unlocking the vault so a request for any other
/// repository cannot cause a credential read or prompt.
pub(super) fn with_secret<T>(repository: &str, use_secret: impl FnOnce(&Secret) -> io::Result<T>) -> io::Result<T> {
    let path = crate::config::directory().map_err(io::Error::other)?.join(CONFIG);
    let bytes = crate::config::read_regular(&path, CONFIG_LIMIT, true).map_err(|_| {
        io::Error::other("Set up this repository with control github allow-checkout OWNER/REPO --secret NAME.")
    })?;
    let binding: Binding =
        serde_json::from_slice(&bytes).map_err(|_| io::Error::other("Invalid GitHub checkout binding."))?;
    let secret = binding.secret_for(repository)?;
    crate::secrets_cli::with_factor(|factor| {
        let vault = Store::unlock(crate::secrets_cli::node_paths()?).map_err(io::Error::other)?;
        let tier = vault
            .list()
            .map_err(io::Error::other)?
            .into_iter()
            .find(|(name, _)| *name == secret)
            .map(|(_, entry)| entry.tier)
            .ok_or_else(|| io::Error::other("Add the bound GitHub checkout secret to the vault."))?;
        let now = || UnixSeconds(crate::config::unix_seconds());
        let session;
        let unlock = match tier {
            Tier::Everyday => Unlock::Everyday,
            Tier::Standard => {
                session = vault
                    .unlock_standard_with_clock(factor, Duration::from_secs(60), now)
                    .map_err(io::Error::other)?;
                Unlock::Standard(&session)
            }
            Tier::Guarded => {
                return Err(io::Error::other(
                    "Private GitHub checkout requires an Everyday or Standard vault entry.",
                ));
            }
        };
        let (outcome, _) = vault
            .with_secret(&secret, unlock, now(), use_secret)
            .map_err(io::Error::other)?;
        outcome
    })
}

/// Only the trusted Git subprocess receives the header, scoped to the exact
/// repository, with no redirects. The header is neither an argument nor a
/// config file in the checkout.
pub(super) fn authorize(command: &mut Command, url: &str, secret: &Secret) -> io::Result<()> {
    let invalid = || io::Error::other("The GitHub checkout vault entry must contain a GitHub token.");
    let value = std::str::from_utf8(secret.expose()).map_err(|_| invalid())?.trim();
    if value.is_empty() || value.len() > 4096 || !value.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(invalid());
    }
    let mut authentication = Zeroizing::new(String::with_capacity("x-access-token:".len() + value.len()));
    authentication.push_str("x-access-token:");
    authentication.push_str(value);
    let prefix = "Authorization: Basic ";
    let mut header = Zeroizing::new(String::with_capacity(
        prefix.len() + authentication.len().div_ceil(3) * 4,
    ));
    header.push_str(prefix);
    base64::engine::general_purpose::STANDARD.encode_string(authentication.as_bytes(), &mut header);
    command
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", format!("http.{url}.extraHeader"))
        .env("GIT_CONFIG_VALUE_0", header.as_str());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_binding_matches_only_the_configured_repository() {
        let binding = Binding {
            repository: "Owner/Repository".to_owned(),
            secret: "github-read-only".to_owned(),
        };
        assert_eq!(
            binding.secret_for("owner/repository").unwrap().as_str(),
            "github-read-only"
        );
        assert!(binding.secret_for("owner/another").is_err());
        assert!(binding.secret_for("another/repository").is_err());
    }

    #[test]
    fn git_reads_the_header_only_for_the_bound_repo() {
        let secret = Secret::read_from("fixture-token".as_bytes()).unwrap();
        let configured = "https://github.com/owner/repository.git";
        let git_header = |url: &str| {
            let mut command = super::super::git_command();
            authorize(&mut command, configured, &secret).unwrap();
            assert_eq!(
                command.get_args().count(),
                super::super::git_command().get_args().count()
            );
            command
                .args(["config", "--get-urlmatch", "http.extraHeader", url])
                .output()
                .unwrap()
        };
        let granted = git_header(&format!("{configured}/info/refs"));
        assert!(granted.status.success());
        assert!(granted.stdout.starts_with(b"Authorization: Basic "));
        assert!(
            !git_header("https://github.com/owner/another.git/info/refs")
                .status
                .success()
        );
        assert!(
            !git_header("https://github.com/owner/repository.git-other/info/refs")
                .status
                .success()
        );
        assert!(
            !git_header("https://example.test/owner/repository.git/info/refs")
                .status
                .success()
        );
    }
}
