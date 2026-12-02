//! The DM page's Artifacts drawer (`details[data-artifacts]`). Each time it
//! opens it lists the chat's newest published files; choosing one shows it
//! below: HTML rendered in a sandboxed frame (or as source), text as plain
//! text, images through `<img>` (an SVG's scripts never run there), anything
//! else as a download link. A rendered page loads from the listing's sealed
//! `render` path into an opaque origin, never as Control. Without the client the
//! drawer links to the artifacts page.
//!
//! The drawer starts closed, so its toggle counts the newest output's files,
//! and a turn that adds files while the DM is open opens it, unless another
//! drawer (Preview, Requests) is open. The transcript names the newest
//! output; the pane lists again only when that name changes, and chooses the
//! file it showed again, so a rendered page reloads after each turn.
use crate::drawer::{self, Drawer, Slots, read};
use control_context::artifact_view::{File, Kind, Listing, Preview, SANDBOX};
use std::rc::Rc;
use wasm_bindgen::{JsCast, JsValue, closure::Closure};

const SLOTS: Slots = Slots {
    base: "data-artifacts",
    list: "[data-artifact-files]",
    view: "[data-artifact-view]",
};
/// The drawer's `<details>`.
const DETAILS: &str = "details[data-artifacts]";
/// Asks the pane to list again: a transcript named a newer output.
const CHANGED: &str = "control-artifacts-changed";

pub(crate) fn attach(document: &web_sys::Document) -> Result<(), JsValue> {
    let Some(drawer) = drawer::attach(document, &SLOTS, list)? else {
        return Ok(());
    };
    let changed_drawer = drawer.clone();
    let listed = Closure::<dyn FnMut()>::new(move || list(&changed_drawer));
    document.add_event_listener_with_callback(CHANGED, listed.as_ref().unchecked_ref())?;
    listed.forget();
    let recovering = drawer.clone();
    let retry = Closure::<dyn FnMut()>::new(move || {
        if recovering.list.has_attribute("data-unavailable")
            && recovering
                .document
                .query_selector("details[data-artifacts][open]")
                .ok()
                .flatten()
                .is_some()
        {
            recovering.revision(revised);
        }
    });
    if let Some(window) = web_sys::window() {
        window.set_interval_with_callback_and_timeout_and_arguments_0(retry.as_ref().unchecked_ref(), 10_000)?;
    }
    retry.forget();
    // Also follow publications in a standalone tab, or with the transcript
    // hidden by focus mode. Keep the iframe when the output has not changed.
    let shown = Closure::<dyn FnMut()>::new(move || {
        if drawer
            .document
            .query_selector("details[data-artifacts][open]")
            .ok()
            .flatten()
            .is_some()
        {
            drawer.revision(revised);
        }
    });
    document.add_event_listener_with_callback(crate::REFRESH, shown.as_ref().unchecked_ref())?;
    shown.forget();
    Ok(())
}

pub(crate) fn attach_live_page(document: &web_sys::Document) -> Result<bool, JsValue> {
    if document.query_selector("[data-live-artifact]")?.is_none() {
        return Ok(false);
    }
    attach(document)?;
    Ok(true)
}

fn revised(drawer: &Rc<Drawer>, text: Option<String>) {
    let artifact = text
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|value| value.get("artifact").cloned());
    match artifact {
        Some(serde_json::Value::String(output)) => {
            if drawer.list.get_attribute("data-revision").as_deref() != Some(output.as_str()) {
                let _ = drawer.list.set_attribute("data-revision", &output);
                list(drawer);
            }
        }
        Some(serde_json::Value::Null) => list(drawer),
        _ => listed(drawer, None),
    }
}
/// Reads the newest output a transcript `body` names (`data-artifact`) and has
/// the pane list again when it differs from the one last seen. A DM first seen
/// without outputs counts as having none, so its first files open the pane.
pub(crate) fn notice(document: &web_sys::Document, body: &web_sys::HtmlElement) {
    if !body.class_list().contains("transcript") {
        return;
    }
    let Ok(Some(details)) = document.query_selector(DETAILS) else {
        return;
    };
    let newest = body.get_attribute("data-artifact").unwrap_or_default();
    if details.get_attribute("data-listed").as_deref() == Some(newest.as_str()) {
        return;
    }
    let _ = details.set_attribute("data-listed", &newest);
    if newest.is_empty() {
        let _ = details.set_attribute("data-count", "0");
    } else if let Ok(event) = web_sys::Event::new(CHANGED) {
        let _ = document.dispatch_event(&event);
    }
}
/// Whether a listing of `current` files opens the drawer: only when files
/// were added since a count the page already showed, and no other drawer
/// is open (the drawers share a name, so opening one closes the others).
fn opens(previous: Option<usize>, current: usize, other_open: bool) -> bool {
    !other_open && previous.is_some_and(|previous| current > previous)
}
/// Shows `files` on the toggle and opens the drawer when files were added.
fn counted(drawer: &Drawer, files: usize) {
    let Ok(Some(details)) = drawer.document.query_selector(DETAILS) else {
        return;
    };
    let previous = details.get_attribute("data-count").and_then(|count| count.parse().ok());
    let _ = details.set_attribute("data-count", &files.to_string());
    if let Ok(Some(count)) = details.query_selector(".artifact-count") {
        count.set_text_content((files > 0).then(|| files.to_string()).as_deref());
    }
    let other_open = drawer
        .document
        .query_selector("details[name=chat-drawer][open]:not([data-artifacts])")
        .ok()
        .flatten()
        .is_some();
    if opens(previous, files, other_open) {
        let _ = details.set_attribute("open", "");
    }
}

fn list(drawer: &Rc<Drawer>) {
    drawer.reload(listed);
}
fn listed(drawer: &Rc<Drawer>, text: Option<String>) {
    match text.and_then(|text| serde_json::from_str::<Listing>(&text).ok()) {
        Some(listing) => show_files(drawer, listing),
        None => {
            let _ = drawer.list.set_attribute("data-unavailable", "");
            let _ = drawer.list.remove_attribute("data-revision");
            if let Ok(Some(status)) = drawer.document.query_selector("[data-live-status]") {
                status.set_text_content(Some("Updates unavailable; reconnecting…"));
            }
            if drawer.list.query_selector("[data-load-error]").ok().flatten().is_none()
                && let Some(error) = drawer.element("p", Some("muted"), Some("Updates unavailable; reconnecting…"))
            {
                let _ = error.set_attribute("data-load-error", "");
                let _ = drawer.list.append_child(&error);
            }
        }
    }
}
fn show_files(drawer: &Rc<Drawer>, listing: Listing) {
    let _ = drawer.list.remove_attribute("data-unavailable");
    if let Ok(Some(status)) = drawer.document.query_selector("[data-live-status]") {
        status.set_text_content(Some("Live updates"));
    }
    if let Ok(Some(error)) = drawer.list.query_selector("[data-load-error]") {
        error.remove();
    }
    let output = listing.artifact.as_deref().unwrap_or("");
    if drawer.list.get_attribute("data-output").as_deref() == Some(output) {
        return;
    }
    let _ = drawer.list.set_attribute("data-output", output);
    // Choosing it again after a new turn reloads its view.
    let chosen = chosen(drawer).or_else(|| {
        drawer
            .document
            .query_selector("[data-live-file]")
            .ok()
            .flatten()
            .and_then(|element| element.get_attribute("data-live-file"))
    });
    drawer.list.set_text_content(None);
    counted(drawer, listing.files.len());
    let Some(artifact) = listing.artifact else {
        drawer.say(&drawer.list, "No published files yet.");
        drawer.view.set_text_content(None);
        drawer.say(
            &drawer.view,
            "Waiting for a published output containing the selected file.",
        );
        return;
    };
    let (artifact, render) = (Rc::<str>::from(artifact), listing.render.map(Rc::<str>::from));
    for file in listing.files {
        let details = format!("{} · {}", size(file.bytes), when(file.changed_unix));
        let (artifact, render, path) = (artifact.clone(), render.clone(), file.path.clone());
        let file = Rc::new(file);
        drawer.choice(&path, &details, move |drawer| {
            show(drawer, &artifact, render.as_deref(), &file)
        });
    }
    drawer.view.set_text_content(None);
    if let Some(path) = chosen
        && !choose(drawer, |name| name == path)
    {
        drawer.say(
            &drawer.view,
            &format!("{path} is not in the latest output. Waiting for a later publication."),
        );
    }
}
/// The path of the file the drawer shows.
fn chosen(drawer: &Drawer) -> Option<String> {
    if let Some(selected) = drawer.list.get_attribute("data-selected") {
        return Some(selected);
    }
    drawer
        .list
        .query_selector("[aria-current] > span")
        .ok()
        .flatten()
        .and_then(|name| name.text_content())
}
/// Chooses the first listed file whose path passes `wanted`.
fn choose(drawer: &Drawer, wanted: impl Fn(&str) -> bool) -> bool {
    let Ok(names) = drawer.list.query_selector_all("button > span") else {
        return false;
    };
    let button = (0..names.length())
        .filter_map(|index| names.item(index))
        .find(|name| name.text_content().is_some_and(|text| wanted(&text)))
        .and_then(|name| name.parent_element())
        .and_then(|button| button.dyn_into::<web_sys::HtmlElement>().ok());
    if let Some(button) = button {
        button.click();
        true
    } else {
        false
    }
}
fn show(drawer: &Rc<Drawer>, artifact: &str, render: Option<&str>, file: &File) {
    let turn = drawer.begin(&file.path);
    let query = format!(
        "artifact={}&file={}",
        String::from(js_sys::encode_uri_component(artifact)),
        String::from(js_sys::encode_uri_component(&file.path))
    );
    let url = format!("{}/file?{query}", drawer.base);
    match (file.kind, render) {
        (Kind::Image, _) => {
            if let Some(image) = drawer.element("img", None, None) {
                let _ = image.set_attribute("src", &url);
                let _ = image.set_attribute("alt", &file.path);
                let _ = drawer.view.append_child(&image);
            }
            link(drawer, &url, "Download");
        }
        (Kind::Binary, _) => {
            drawer.say(&drawer.view, "No preview for this kind of file.");
            link(drawer, &url, "Download");
        }
        (Kind::Page, Some(render)) => page(
            drawer,
            turn,
            &format!("{render}{}", encode_path(&file.path)),
            &query,
            &url,
            &file.path,
        ),
        (Kind::Text | Kind::Page, _) => text(drawer, turn, &query, &url),
    }
}
/// An HTML file: rendered in a sandboxed frame, or its source, whichever
/// the view last showed.
fn page(drawer: &Rc<Drawer>, turn: u32, rendered: &str, query: &str, url: &str, file: &str) {
    let source = drawer.view.has_attribute(SOURCE);
    if let Some(tools) = drawer.element("div", Some("preview-tools"), None) {
        if let Some(toggle) = drawer.element("button", None, Some(if source { "Rendered" } else { "Source" })) {
            let _ = toggle.set_attribute("type", "button");
            let pane = drawer.clone();
            let clicked = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
                let _ = pane.view.toggle_attribute(SOURCE);
                if let Some(path) = chosen(&pane) {
                    choose(&pane, |name| name == path);
                }
            });
            let _ = toggle.add_event_listener_with_callback("click", clicked.as_ref().unchecked_ref());
            clicked.forget();
            let _ = tools.append_child(&toggle);
        }
        if let Some(open) = drawer.element("a", None, Some("Open in new tab ↗")) {
            let _ = open.set_attribute(
                "href",
                &format!(
                    "{}/live?file={}",
                    drawer.base,
                    String::from(js_sys::encode_uri_component(file))
                ),
            );
            let _ = open.set_attribute("target", "_blank");
            let _ = open.set_attribute("rel", "noopener noreferrer");
            let _ = tools.append_child(&open);
        }
        let _ = drawer.view.append_child(&tools);
    }
    if source {
        return text(drawer, turn, query, url);
    }
    if let Some(frame) = drawer.element("iframe", None, None) {
        for (name, value) in frame_attributes(rendered) {
            let _ = frame.set_attribute(name, value);
        }
        let _ = drawer.view.append_child(&frame);
    }
}
/// The view shows an HTML file's source while it has this attribute.
const SOURCE: &str = "data-source";
/// A rendered page's frame: sandboxed as the server's policy is, sending no
/// referrer (its address carries the read grant).
fn frame_attributes(rendered: &str) -> [(&'static str, &str); 4] {
    [
        ("sandbox", SANDBOX),
        ("referrerpolicy", "no-referrer"),
        ("title", "Rendered artifact"),
        ("src", rendered),
    ]
}
/// Each segment of a published path encoded, the separators kept, so the
/// page's relative links resolve beside it.
fn encode_path(path: &str) -> String {
    path.split('/')
        .map(|segment| String::from(js_sys::encode_uri_component(segment)))
        .collect::<Vec<_>>()
        .join("/")
}
fn text(drawer: &Rc<Drawer>, turn: u32, query: &str, url: &str) {
    let (pane, url) = (drawer.clone(), url.to_owned());
    read(&format!("{}/preview?{query}", drawer.base), move |text| {
        if !pane.current(turn) {
            return;
        }
        match text.and_then(|text| serde_json::from_str::<Preview>(&text).ok()) {
            Some(preview) => show_text(&pane, &preview, &url),
            None => pane.say(&pane.view, "This file is unavailable."),
        }
    });
}
fn show_text(drawer: &Drawer, preview: &Preview, url: &str) {
    if preview.clipped {
        drawer.say(
            &drawer.view,
            &format!(
                "Showing the first {} of {}.",
                size(preview.text.len() as u64),
                size(preview.bytes)
            ),
        );
        link(drawer, url, "Download the whole file");
    }
    if let Some(text) = drawer.element("pre", None, Some(&preview.text)) {
        let _ = drawer.view.append_child(&text);
    }
}
fn link(drawer: &Drawer, url: &str, label: &str) {
    if let Some(link) = drawer.element("a", None, Some(label)) {
        let _ = link.set_attribute("href", url);
        let _ = link.set_attribute("download", "");
        let _ = drawer.view.append_child(&link);
    }
}
/// A file size in the largest whole unit, one decimal past bytes.
fn size(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{:.1} KiB", bytes as f64 / 1024.0),
        _ => format!("{:.1} MiB", bytes as f64 / 1_048_576.0),
    }
}
/// The UTC minute of a Unix time.
fn when(unix: u64) -> String {
    let iso = String::from(js_sys::Date::new(&JsValue::from_f64(unix as f64 * 1000.0)).to_iso_string());
    minute(&iso)
}
/// `2026-11-30T14:02:09.000Z` as `2026-11-30 14:02 UTC`.
fn minute(iso: &str) -> String {
    iso.get(..16)
        .map_or_else(String::new, |minute| format!("{} UTC", minute.replacen('T', " ", 1)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sizes_and_times_read_at_a_glance() {
        assert_eq!(size(0), "0 B");
        assert_eq!(size(1023), "1023 B");
        assert_eq!(size(1536), "1.5 KiB");
        assert_eq!(size(2 * 1_048_576), "2.0 MiB");
        assert_eq!(minute("2026-11-30T14:02:09.000Z"), "2026-11-30 14:02 UTC");
        assert_eq!(minute("bad"), "");
    }
    #[test]
    fn pages_render_sandboxed_without_same_origin_or_a_referrer() {
        let attributes = frame_attributes("/dm/c/artifacts/render/s/o/index.html");
        assert_eq!(attributes[0], ("sandbox", "allow-scripts"));
        assert_eq!(attributes[1], ("referrerpolicy", "no-referrer"));
        assert!(attributes.iter().all(|(_, value)| !value.contains("allow-same-origin")));
    }
    #[test]
    fn only_added_files_open_the_drawer_and_never_over_another() {
        assert!(!opens(None, 3, false), "a DM opened with files only shows the count");
        assert!(opens(Some(0), 2, false), "a turn's first files open it");
        assert!(opens(Some(2), 3, false));
        assert!(!opens(Some(3), 3, false), "an edit to existing files does not");
        assert!(!opens(Some(3), 1, false));
        assert!(
            !opens(Some(0), 2, true),
            "an open Preview or Requests drawer stays open"
        );
    }
}
