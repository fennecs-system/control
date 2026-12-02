//! Repository sources use the same approval and staging path as local folders.
use super::{copy_working, git, git_command, init_repository, valid_name};
use std::{
    ffi::OsStr,
    fs, io,
    os::unix::{fs::DirBuilderExt, process::CommandExt},
    path::Path,
    process::Stdio,
    time::{Duration, Instant},
};

const GITHUB: &str = "https://github.com/";
const NEW: &str = "new:";

pub(super) enum Repository<'a> {
    Github(&'a str),
    New(&'a str),
}

impl<'a> Repository<'a> {
    /// The source is persisted as a display string alongside existing paths.
    /// Only these exact source forms opt into repository work.
    pub(super) fn parse(location: &'a str) -> Result<Option<Self>, &'static str> {
        if let Some(repository) = location.strip_prefix(GITHUB) {
            let repository = repository.strip_suffix(".git").unwrap_or(repository);
            let Some((owner, name)) = repository.split_once('/') else {
                return Err("Use https://github.com/OWNER/REPO.");
            };
            if owner.is_empty()
                || owner.len() > 39
                || owner.starts_with('-')
                || owner.ends_with('-')
                || !owner.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                || !valid_name(name)
                || name.len() > 100
            {
                return Err("Use https://github.com/OWNER/REPO.");
            }
            Ok(Some(Self::Github(repository)))
        } else if let Some(name) = location.strip_prefix(NEW) {
            if !valid_name(name) {
                return Err("Use /open --new NAME with a simple repository name.");
            }
            Ok(Some(Self::New(name)))
        } else {
            Ok(None)
        }
    }

    pub(super) fn name(&self) -> &'a str {
        match *self {
            Self::Github(repository) => repository.split_once('/').unwrap().1,
            Self::New(name) => name,
        }
    }

    pub(super) fn seed(self, destination: &Path) -> io::Result<()> {
        match self {
            Self::Github(repository) => {
                let url = format!("{GITHUB}{repository}.git");
                clone(OsStr::new(&url), destination, "https")
            }
            Self::New(_) => {
                fs::DirBuilder::new().mode(0o700).create(destination)?;
                init_repository(destination, "Start Control project")
            }
        }?;
        crate::artifacts::sync_tree(destination)
    }
}

/// Clone with no templates, user config, redirects, submodules, helpers or
/// protocols other than HTTPS. Clone into grant staging, never a host path.
fn clone(url: &OsStr, destination: &Path, protocol: &str) -> io::Result<()> {
    let checkout = destination.with_extension("clone");
    fs::DirBuilder::new().mode(0o700).create(&checkout)?;
    let _scratch = super::PendingGrant(Some(checkout.clone()));
    let checkout_dir = checkout.canonicalize()?;
    let mut child = git_command()
        .current_dir(&checkout_dir)
        .env("GIT_CEILING_DIRECTORIES", checkout_dir.parent().unwrap())
        .env("GIT_ALLOW_PROTOCOL", protocol)
        .args(["-c", "http.followRedirects=false", "clone", "--template=", "--no-local"])
        .args(["--depth=1", "--no-tags", "--no-recurse-submodules", "--"])
        .arg(url)
        .arg(".")
        .stdout(Stdio::null())
        .process_group(0)
        .spawn()?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) => {
                return Err(io::Error::other(
                    "GitHub checkout failed. Check the public repository URL, network access and available disk space.",
                ));
            }
            Ok(None) if !crate::shutdown::requested() && started.elapsed() < Duration::from_secs(180) => {
                std::thread::sleep(Duration::from_millis(100));
            }
            _ => {
                // Git launches a child for transport. Kill the entire group
                // so shutdown and temporary directory cleanup can finish.
                unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
                let _ = child.wait();
                return Err(io::Error::other("GitHub checkout was interrupted or timed out."));
            }
        }
    }

    git(&[
        "-C".as_ref(),
        checkout.as_os_str(),
        "remote".as_ref(),
        "remove".as_ref(),
        "origin".as_ref(),
    ])?;
    copy_working(&checkout, destination)?;
    fs::rename(checkout.join(".git"), destination.join(".git"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn isolated_checkout_retains_head_and_has_no_origin_or_symlinks() {
        let path = crate::test_support::scratch("control-github-project");
        fs::create_dir(&path).unwrap();
        let _cleanup = super::super::PendingGrant(Some(path.clone()));
        let source = path.join("source");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("README"), "tracked\n").unwrap();
        let outside = path.join("outside");
        fs::write(&outside, "untracked\n").unwrap();
        symlink(&outside, source.join("link")).unwrap();
        init_repository(&source, "fixture").unwrap();
        let checkout = path.join("workspace");
        clone(source.as_os_str(), &checkout, "file").unwrap();
        let git = |root: &Path, arg1: &str, arg2: &str| {
            super::super::git_output(&["-C".as_ref(), root.as_os_str(), arg1.as_ref(), arg2.as_ref()], &[]).unwrap()
        };
        assert_eq!(git(&checkout, "rev-parse", "HEAD"), git(&source, "rev-parse", "HEAD"));
        assert!(git(&checkout, "remote", "-v").is_empty());
        assert_eq!(fs::read_to_string(checkout.join("README")).unwrap(), "tracked\n");
        assert!(fs::symlink_metadata(checkout.join("link")).is_err());
    }

    #[test]
    fn only_explicit_github_repository_urls_are_accepted() {
        let url = "https://github.com/my-org/my.repo.git";
        assert_eq!(Repository::parse(url).unwrap().unwrap().name(), "my.repo");
        for suffix in [
            "org",
            "org/repo/extra",
            "org/../x",
            "org/%2F",
            "org/repo?x=y",
            "org/repo#main",
        ] {
            assert!(Repository::parse(&format!("{GITHUB}{suffix}")).is_err());
        }
        for location in [
            "https://github.com.evil.org/org/repo",
            "https://github.com@evil.org/a/b",
            "file:///tmp",
        ] {
            assert!(Repository::parse(location).unwrap().is_none());
        }
    }
}
