//! The DM page's artifact pane, as three reads of a chat's published outputs:
//! `GET /dm/{id}/artifacts/list` (the newest output's files),
//! `/artifacts/preview?artifact=…&file=…` (a text file's clipped start) and
//! `/artifacts/file?artifact=…&file=…` (one file's bytes). The first two are
//! `control_context::artifact_view` data; none is markup. A file is served
//! only from the chat's own outputs, under a content type from [`Format`],
//! and never as a document that could run in Control's origin; [`render`]
//! serves HTML to run only in a sandboxed opaque origin.
use super::{Chosen, Entry, Manifest, Published, ids, manifest};
use crate::{Read, Reply};
use control_context::artifact_view::{File, Kind, Listing};
use std::{
    collections::{HashMap, HashSet},
    io,
    path::Path,
};

/// Text previews stop after this many bytes; the pane says when a file goes on.
pub(crate) const PREVIEW_BYTES: u64 = 64 * 1024;
/// Outputs compared to date each file's last change, newest first.
const COMPARED: usize = 16;

/// How a published file is served. Its content type comes only from this
/// list, never from the artifact.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Format {
    Png,
    Jpeg,
    Gif,
    Webp,
    Svg,
    /// HTML, CSS and scripts: plain text everywhere but the sandboxed
    /// [`render`] route.
    Html,
    Css,
    Script,
    Text,
    Binary,
}
impl Format {
    /// The file's extension picks an image type; otherwise what publication
    /// found (text or not) decides.
    pub(crate) fn of(entry: &Entry) -> Self {
        let extension = Path::new(&entry.path)
            .extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase);
        match (extension.as_deref(), entry.is_text()) {
            (Some("png"), _) => Self::Png,
            (Some("jpg" | "jpeg"), _) => Self::Jpeg,
            (Some("gif"), _) => Self::Gif,
            (Some("webp"), _) => Self::Webp,
            (Some("svg"), true) => Self::Svg,
            (Some("html" | "htm"), true) => Self::Html,
            (Some("css"), true) => Self::Css,
            (Some("js" | "mjs"), true) => Self::Script,
            (_, true) => Self::Text,
            (_, false) => Self::Binary,
        }
    }
    pub(crate) fn kind(self) -> Kind {
        match self {
            Self::Png | Self::Jpeg | Self::Gif | Self::Webp | Self::Svg => Kind::Image,
            Self::Html => Kind::Page,
            Self::Css | Self::Script | Self::Text => Kind::Text,
            Self::Binary => Kind::Binary,
        }
    }
    /// HTML, scripts and the like are text here: with `nosniff` a browser
    /// shows them as plain text and runs nothing.
    fn content_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Gif => "image/gif",
            Self::Webp => "image/webp",
            Self::Svg => "image/svg+xml",
            Self::Html | Self::Css | Self::Script | Self::Text => "text/plain; charset=utf-8",
            Self::Binary => "application/octet-stream",
        }
    }
    /// The type under the [`render`] route, which sandboxes every answer, so
    /// markup and scripts may run there.
    fn rendered_type(self) -> &'static str {
        match self {
            Self::Html => "text/html; charset=utf-8",
            Self::Css => "text/css; charset=utf-8",
            Self::Script => "text/javascript; charset=utf-8",
            Self::Png | Self::Jpeg | Self::Gif | Self::Webp | Self::Svg | Self::Text | Self::Binary => {
                self.content_type()
            }
        }
    }
    /// Only raster images open in a tab. Everything else, SVG included,
    /// downloads when opened directly, so no artifact becomes a Control page;
    /// the pane shows SVG through `<img>`, where its scripts never run.
    fn disposition(self) -> &'static str {
        match self {
            Self::Png | Self::Jpeg | Self::Gif | Self::Webp => "inline",
            Self::Svg | Self::Html | Self::Css | Self::Script | Self::Text | Self::Binary => "attachment",
        }
    }
}

/// The newest output (of the newest [`COMPARED`]) that has files, each dated
/// by the oldest consecutive output that already held its content.
pub(crate) fn listing(
    published: &[Published],
    mut load: impl FnMut(&str) -> io::Result<Manifest>,
) -> io::Result<Listing> {
    let mut seen = HashSet::new();
    let recent = published
        .iter()
        .rev()
        .filter(|output| seen.insert(output.id.as_str()))
        .take(COMPARED)
        .map(|output| load(&output.id).map(|manifest| (output.unix, manifest)))
        .collect::<io::Result<Vec<_>>>()?;
    let Some(newest) = recent.iter().position(|(_, manifest)| !manifest.files.is_empty()) else {
        return Ok(Listing::default());
    };
    let recent = &recent[newest..];
    let contents = recent
        .iter()
        .map(|(unix, manifest)| {
            let files = manifest
                .files
                .iter()
                .map(|entry| (entry.path.as_str(), entry.sha256.as_str()))
                .collect::<HashMap<_, _>>();
            (*unix, files)
        })
        .collect::<Vec<_>>();
    let (_, manifest) = &recent[0];
    Ok(Listing {
        artifact: Some(manifest.id.clone()),
        render: None,
        files: manifest
            .files
            .iter()
            .map(|entry| File {
                path: entry.path.clone(),
                bytes: entry.bytes,
                kind: Format::of(entry).kind(),
                changed_unix: contents
                    .iter()
                    .take_while(|(_, files)| files.get(entry.path.as_str()) == Some(&entry.sha256.as_str()))
                    .last()
                    .map_or(0, |(unix, _)| *unix),
            })
            .collect(),
    })
}

/// A pane read, its path and query parsed before locking.
pub(crate) struct Request {
    chat: String,
    route: Route,
    artifact: Option<String>,
    file: Option<String>,
}
enum Route {
    /// Seals the listed output's [`render`] path with this key.
    List(render::Key),
    Preview,
    File,
    Live,
    Revision,
}
impl Request {
    pub(crate) fn of(method: &str, path: &str, query: &HashMap<String, String>, key: &render::Key) -> Option<Self> {
        let (chat, route) = path
            .strip_prefix("/dm/")
            .filter(|_| method == "GET")?
            .split_once("/artifacts/")?;
        let route = match route {
            "list" => Route::List(key.clone()),
            "preview" => Route::Preview,
            "file" => Route::File,
            "live" => Route::Live,
            "revision" => Route::Revision,
            _ => return None,
        };
        crate::chat::valid_id(chat).then(|| Self {
            chat: chat.to_owned(),
            route,
            artifact: query.get("artifact").cloned(),
            file: query.get("file").cloned(),
        })
    }
}
/// What state says about a pane read: the chat's outputs, for its actor.
/// Manifests and files are read after the lock.
pub(crate) struct Located {
    request: Request,
    outputs: Result<crate::identity::Unchecked<Vec<Published>>, &'static str>,
}
pub(crate) const PANE: Read<Request, Located, Vec<u8>> = Read {
    view: |state, request| Located {
        outputs: super::published(state, &request.chat),
        request,
    },
    render: |located| located.answer().unwrap_or_else(refused),
};
impl Located {
    /// Authorizes the chat's actor, then reads only what it published.
    fn answer(self) -> Result<Reply<Vec<u8>>, &'static str> {
        let Self { request, outputs } = self;
        let published = outputs?.check(crate::identity::authorize)?;
        let chosen = |artifact: Option<String>, path: Option<String>| {
            let file = super::FileRef {
                artifact: artifact.ok_or("Artifact does not belong to this chat")?,
                path: path.ok_or("Select an artifact file")?,
            };
            Chosen::of(&ids(&published), file)
        };
        match request.route {
            Route::Revision => json(&serde_json::json!({"artifact":published.last().map(|output| &output.id)})),
            Route::Live => {
                let file = request
                    .file
                    .as_deref()
                    .filter(|file| super::valid_path(file))
                    .ok_or("Select a published file")?;
                Ok(Reply {
                    status: "200 OK",
                    mime: "text/html; charset=utf-8",
                    body: live_page(&request.chat, file).into_bytes(),
                    extra: String::new(),
                    policy: control_http::Policy::Client,
                })
            }
            Route::List(key) => {
                let listing = listing(&published, manifest).map_err(|_| "Published artifact unavailable or invalid")?;
                json(&Listing {
                    render: listing
                        .artifact
                        .as_deref()
                        .map(|output| key.base(&request.chat, output)),
                    ..listing
                })
            }
            Route::Preview => json(&chosen(request.artifact, request.file)?.text(PREVIEW_BYTES)?),
            Route::File => {
                let chosen = chosen(request.artifact, request.file)?;
                let format = Format::of(chosen.entry());
                let body = chosen
                    .bytes()
                    .map_err(|_| "Artifact unavailable, unsafe or changed since publication")?;
                Ok(Reply {
                    status: "200 OK",
                    mime: format.content_type(),
                    body,
                    extra: format!(
                        "Content-Disposition: {}; filename=\"{}\"\r\n",
                        format.disposition(),
                        filename(&chosen.entry().path)
                    ),
                    policy: control_http::Policy::Access,
                })
            }
        }
    }
}

/// A stable, authenticated viewer. Its Rust client follows this path in the
/// latest publication; each rendered output keeps its own sealed sandbox.
pub(crate) fn live_page(chat: &str, file: &str) -> String {
    let file = crate::escape(file);
    format!(
        "<!doctype html><html lang='en'><head><meta charset='utf-8'><meta name='viewport' content='width=device-width,initial-scale=1'><meta name='color-scheme' content='dark'><title>Control / Live output</title><link rel='stylesheet' href='/style.css'><link rel='stylesheet' href='/workspace.css'></head><body class='live-artifact-view'><details open data-live-artifact data-live-file='{file}' data-artifacts='/dm/{chat}/artifacts'><summary>Live output</summary><aside class='artifact-drawer'><div class='drawer-toolbar'><a href='/dm/{chat}'>Back to DM ↗</a><span data-live-status>Live updates</span></div><div class='artifact-pane-files' data-artifact-files></div><div class='artifact-pane-view' data-artifact-view aria-live='polite'><p class='muted'>Waiting for a published output containing {file}.</p></div></aside></details><script type='module' src='/tool-window/chat-bootstrap.js'></script></body></html>"
    )
}
/// The file's own name, reduced to characters every header and file system
/// accepts.
fn filename(path: &str) -> String {
    let name = path
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "._-".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect::<String>();
    if name.trim_matches('.').is_empty() {
        "artifact".to_owned()
    } else {
        name
    }
}
pub(crate) fn json(value: &impl serde::Serialize) -> Result<Reply<Vec<u8>>, &'static str> {
    Ok(Reply {
        status: "200 OK",
        mime: "application/json",
        body: serde_json::to_vec(value).map_err(|_| "Artifact data unavailable")?,
        extra: String::new(),
        policy: control_http::Policy::Access,
    })
}
pub(crate) fn refused(message: &'static str) -> Reply<Vec<u8>> {
    Reply {
        status: "404 Not Found",
        mime: "text/plain; charset=utf-8",
        body: message.as_bytes().to_vec(),
        extra: String::new(),
        policy: control_http::Policy::Access,
    }
}

pub(crate) mod render;

#[cfg(test)]
pub(crate) mod tests;
