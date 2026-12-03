//! Native Codex device sign-in over its app-server stdio protocol.
use control_isolation::{Input, Isolation, Network, RunSpec, Size, Stream, Streams, Target, Tmpfs, User};
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    os::fd::AsRawFd,
    path::Path,
    process::ChildStdout,
    time::{Duration, Instant},
};

const VERIFICATION_URL: &str = "https://auth.openai.com/codex/device";

pub struct DeviceCode(String);

impl DeviceCode {
    pub fn code(&self) -> &str {
        &self.0
    }

    pub fn verification_url(&self) -> &'static str {
        VERIFICATION_URL
    }
}

/// The isolated account directory must be fresh so an unsuccessful login
/// cannot overwrite an existing session. Only the validated prompt leaves
/// this protocol adapter. Credentials are written by Codex.
pub struct DeviceLogin<'a> {
    pub isolation: &'a dyn Isolation,
    pub name: &'a str,
    pub node: &'a str,
    pub owner: User,
    pub directory: &'a Path,
    pub image: &'a str,
}

pub fn device_login(
    login: DeviceLogin<'_>,
    cancelled: &dyn Fn() -> bool,
    prompt: impl FnOnce(DeviceCode),
) -> io::Result<()> {
    let DeviceLogin {
        isolation,
        name,
        node,
        owner,
        directory,
        image,
    } = login;
    let spec = RunSpec {
        image: image.into(),
        input: Input::Attached,
        network: Network::Engine,
        ..control_agent::cli::base(name, node, owner)
    }
    .tmpfs(Tmpfs::new("/workspace", Size::Mib(1)))
    .secret(
        "codex/login",
        control_agent::cli::checked(directory)?,
        "/home/agent/.codex",
        control_isolation::Access::ReadWrite,
    )
    .env("CODEX_HOME", "/home/agent/.codex")
    .args(["codex", "app-server", "-c", "cli_auth_credentials_store=\"file\""]);
    let mut child = isolation.spawn(&spec, Streams::new(Stream::Piped, Stream::Piped, Stream::Null))?;
    let result = (|| {
        let mut input = child
            .stdin
            .take()
            .ok_or_else(|| fail("Codex login has no input channel."))?;
        let output = child
            .stdout
            .take()
            .ok_or_else(|| fail("Codex login has no output channel."))?;
        let mut output = BufReader::new(Deadline {
            output,
            cancelled,
            until: Instant::now() + Duration::from_secs(45),
        });
        send(
            &mut input,
            json!({"id":1,"method":"initialize","params":{"clientInfo":{"name":"control","version":env!("CARGO_PKG_VERSION")}}}),
        )?;
        reply(&mut output, 1)?;
        send(&mut input, json!({"method":"initialized"}))?;
        send(
            &mut input,
            json!({"id":2,"method":"account/login/start","params":{"type":"chatgptDeviceCode"}}),
        )?;
        let reply = reply(&mut output, 2)?;
        let (id, code) = device_prompt(&reply)?;
        prompt(code);
        output.get_mut().until = Instant::now() + Duration::from_secs(15 * 60);
        loop {
            let event = next(&mut output)?;
            if event["method"] == "account/login/completed" && event["params"]["loginId"].as_str() == Some(id) {
                return if event["params"]["success"] == true {
                    Ok(())
                } else {
                    Err(fail(
                        "Codex sign-in did not complete. Check that device sign-in is enabled in ChatGPT.",
                    ))
                };
            }
        }
    })();
    let _ = isolation.remove(Target::Name(name));
    let _ = child.kill();
    let _ = child.wait();
    result
}

fn fail(message: &str) -> io::Error {
    io::Error::other(message.to_owned())
}

fn device_prompt(value: &Value) -> io::Result<(&str, DeviceCode)> {
    let id = value["loginId"].as_str().filter(|s| !s.is_empty() && s.len() <= 64);
    let code = value["userCode"].as_str().filter(|s| {
        (6..=24).contains(&s.len())
            && s.bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'-')
            && s.bytes().any(|b| b.is_ascii_alphanumeric())
    });
    match (id, code) {
        (Some(id), Some(code))
            if value["type"] == "chatgptDeviceCode" && value["verificationUrl"] == VERIFICATION_URL =>
        {
            Ok((id, DeviceCode(code.to_owned())))
        }
        _ => Err(fail("Codex did not return a valid device sign-in prompt.")),
    }
}

fn send(input: &mut impl Write, packet: Value) -> io::Result<()> {
    writeln!(input, "{packet}")?;
    input.flush()
}

fn next(input: &mut impl BufRead) -> io::Result<Value> {
    let mut line = Vec::new();
    input.take(64 * 1024).read_until(b'\n', &mut line)?;
    if line.last() != Some(&b'\n') {
        return Err(fail("Codex sign-in closed or returned an oversized response."));
    }
    serde_json::from_slice(&line).map_err(|_| fail("Codex returned an invalid sign-in response."))
}

fn reply(input: &mut impl BufRead, id: u64) -> io::Result<Value> {
    loop {
        let mut message = next(input)?;
        if message["id"].as_u64() == Some(id) {
            return message.get_mut("result").map(Value::take).ok_or_else(|| {
                fail("Codex could not start device sign-in. Check the worker image and your ChatGPT settings.")
            });
        }
    }
}

struct Deadline<'a> {
    output: ChildStdout,
    cancelled: &'a dyn Fn() -> bool,
    until: Instant,
}

impl Read for Deadline<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let mut fd = libc::pollfd {
            fd: self.output.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        while Instant::now() < self.until && !(self.cancelled)() {
            // SAFETY: fd points to one live pollfd and its stream stays open.
            match unsafe { libc::poll(&mut fd, 1, 250) } {
                n if n > 0 => return self.output.read(bytes),
                0 => {}
                _ if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted => {}
                _ => return Err(io::Error::last_os_error()),
            }
        }
        Err(fail("Codex sign-in expired or was cancelled."))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_openai_device_prompt_is_exposed() {
        let valid = json!({"type":"chatgptDeviceCode","loginId":"example","verificationUrl":VERIFICATION_URL,"userCode":"ABCD-EFGH"});
        assert_eq!(device_prompt(&valid).unwrap().1.code(), "ABCD-EFGH");
        for (field, value) in [
            (
                "verificationUrl",
                json!("https://auth.openai.com.example.org/codex/device"),
            ),
            ("userCode", json!("<script>")),
            ("type", json!("chatgptAuthTokens")),
        ] {
            let mut invalid = valid.clone();
            invalid[field] = value;
            assert!(device_prompt(&invalid).is_err());
        }
    }
}
