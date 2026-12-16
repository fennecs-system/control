//! `GET /dm/{chat}/artifacts/render/{seal}/{output}/{file…}`: one of a chat's
//! published files, served for the Artifacts drawer to render. Agent-written
//! markup is untrusted, so every file here is answered under
//! [`control_http::Policy::Artifact`]: a sandboxed opaque origin that cannot
//! read Control's cookies, storage or pages, navigate the DM page, submit
//! forms or connect to Control, and loads Control URLs only below its own
//! output's prefix.
//!
//! A page in an opaque origin sends no operator cookie with its own requests
//! (stylesheets, scripts and images next to it), so the path carries the
//! grant: `seal` is an HMAC of the chat and output under a key derived from
//! the operator session. It grants reading that output's published files and
//! nothing else, and the page already holds those. Files are named through
//! the output's manifest like every other pane read, so a path outside it,
//! another output or another chat's output is refused.
use super::{Format, refused};
use crate::{Read, Reply, artifacts::Chosen};
use ring::hmac;

const ROUTE: &str = "/artifacts/render/";

/// Seals and opens render paths. Only the operator session derives one.
#[derive(Clone)]
pub(crate) struct Key(hmac::Key);
impl Key {
    pub(crate) fn of(session: &str) -> Self {
        let material = [b"control artifact render\0".as_slice(), session.as_bytes()].concat();
        Self(hmac::Key::new(hmac::HMAC_SHA256, &material))
    }
    /// Chat and output ids hold no `/`, so the message names one pair.
    fn message(chat: &str, output: &str) -> String {
        format!("{chat}/{output}")
    }
    /// The path below which `output`'s files render, for the listing.
    pub(crate) fn base(&self, chat: &str, output: &str) -> String {
        let seal = hmac::sign(&self.0, Self::message(chat, output).as_bytes())
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        format!("/dm/{chat}{ROUTE}{seal}/{output}/")
    }
    /// The grant in a render `path` (no query), when this key sealed it.
    pub(crate) fn open(&self, path: &str) -> Option<Grant> {
        let (chat, rest) = path.strip_prefix("/dm/")?.split_once(ROUTE)?;
        let mut parts = rest.splitn(3, '/');
        let (seal, output, file) = (parts.next()?, parts.next()?, parts.next()?);
        // Checked as hex digits first: slicing other text could split a character.
        let tag = (seal.len() == 64 && seal.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| {
                (0..64)
                    .step_by(2)
                    .map(|at| u8::from_str_radix(&seal[at..at + 2], 16).ok())
                    .collect::<Option<Vec<u8>>>()
            })
            .flatten()?;
        let valid = crate::chat::valid_id(chat) && crate::chat::valid_id(output);
        (valid && hmac::verify(&self.0, Self::message(chat, output).as_bytes(), &tag).is_ok()).then_some(())?;
        Some(Grant {
            base: format!("/dm/{chat}{ROUTE}{seal}/{output}/"),
            chat: chat.to_owned(),
            output: output.to_owned(),
            file: unescape(file).filter(|file| !file.is_empty())?,
        })
    }
}

/// A render read whose seal was checked. Only [`Key::open`] makes one.
pub(crate) struct Grant {
    chat: String,
    output: String,
    file: String,
    base: String,
}

/// A percent-encoded path segment run as text; `+` stays `+`. Malformed
/// escapes and invalid UTF-8 are refused.
fn unescape(raw: &str) -> Option<String> {
    let mut bytes = raw.bytes();
    let mut out = Vec::with_capacity(raw.len());
    while let Some(byte) = bytes.next() {
        out.push(match byte {
            b'%' => {
                let pair = [bytes.next()?, bytes.next()?];
                pair.iter()
                    .all(u8::is_ascii_hexdigit)
                    .then(|| u8::from_str_radix(std::str::from_utf8(&pair).ok()?, 16).ok())
                    .flatten()?
            }
            byte => byte,
        });
    }
    String::from_utf8(out).ok()
}

/// A render read: its grant and the scope its page may load from, built
/// from the host the browser asked (already checked to be loopback).
pub(crate) struct Request {
    grant: Grant,
    within: Option<control_http::Within>,
}
impl Request {
    pub(crate) fn of(grant: Grant, host: &str) -> Self {
        let within = control_http::Within::new(host, &grant.base);
        Self { grant, within }
    }
}
pub(crate) struct Located {
    request: Request,
    outputs: Result<crate::identity::Unchecked<Vec<crate::artifacts::Published>>, &'static str>,
}
pub(crate) const RENDER: Read<Request, Located, Vec<u8>> = Read {
    view: |state, request| Located {
        outputs: crate::artifacts::published(state, &request.grant.chat),
        request,
    },
    render: |located| located.answer().unwrap_or_else(refused),
};
impl Located {
    fn answer(self) -> Result<Reply<Vec<u8>>, &'static str> {
        let Self { request, outputs } = self;
        let published = outputs?.check(crate::identity::authorize)?;
        let within = request.within.ok_or("Artifact host unavailable")?;
        let Grant { output, file, .. } = request.grant;
        let selected = crate::artifacts::FileRef {
            artifact: output,
            path: file,
        };
        let chosen = Chosen::of(&crate::artifacts::ids(&published), selected)?;
        let body = chosen
            .bytes()
            .map_err(|_| "Artifact unavailable, unsafe or changed since publication")?;
        Ok(Reply {
            status: "200 OK",
            mime: Format::of(chosen.entry()).rendered_type(),
            body,
            extra: String::new(),
            policy: control_http::Policy::Artifact(within),
        })
    }
}
