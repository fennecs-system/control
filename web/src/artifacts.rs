//! The DM page's Artifacts drawer (`details[data-artifacts]`). Each time it
//! opens it lists the chat's newest published files; choosing one shows it
//! below: text as plain text, images through `<img>` (an SVG's scripts never
//! run there), anything else as a download link. Every name and text is set
//! as text, never parsed as markup. Without the client the drawer links to
//! the artifacts page.
//!
//! The drawer starts closed, so its toggle counts the newest output's files,
//! and a turn that adds files while the DM is open opens it, as a new request
//! opens Requests. The transcript names the newest output; the pane lists
//! again only when that name changes.
use control_context::artifact_view::{File, Kind, Listing, Preview};
use std::{cell::Cell, rc::Rc};
use wasm_bindgen::{JsCast, JsValue, closure::Closure};

struct Pane {
    document: web_sys::Document,
    drawer: web_sys::HtmlDetailsElement,
    /// The toggle's file count.
    count: Option<web_sys::Element>,
    /// `/dm/{id}/artifacts`: the pane's reads are below it.
    base: String,
    files: web_sys::Element,
    view: web_sys::Element,
    /// Counts what the pane was asked to show, so a late answer for an
    /// earlier choice is dropped.
    shown: Cell<u32>,
}

pub(crate) fn attach(document: &web_sys::Document) -> Result<(), JsValue> {
    let Some(drawer) = document.query_selector("details[data-artifacts]")? else {
        return Ok(());
    };
    let (Some(base), Some(files), Some(view)) = (
        drawer.get_attribute("data-artifacts"),
        drawer.query_selector("[data-artifact-files]")?,
        drawer.query_selector("[data-artifact-view]")?,
    ) else {
        return Ok(());
    };
    let count = drawer.query_selector(".artifact-count")?;
    let drawer: web_sys::HtmlDetailsElement = drawer.dyn_into()?;
    let pane = Rc::new(Pane {
        document: document.clone(),
        drawer: drawer.clone(),
        count,
        base,
        files,
        view,
        shown: Cell::new(0),
    });
    let changed = pane.clone();
    let listed = Closure::<dyn FnMut()>::new(move || changed.list());
    document.add_event_listener_with_callback(CHANGED, listed.as_ref().unchecked_ref())?;
    listed.forget();
    let opened = drawer.clone();
    let toggled = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
        if opened.open() {
            pane.list();
        }
    });
    drawer.add_event_listener_with_callback("toggle", toggled.as_ref().unchecked_ref())?;
    toggled.forget();
    Ok(())
}

/// Asks the pane to list again: a transcript named a newer output.
const CHANGED: &str = "control-artifacts-changed";
/// Reads the newest output a transcript `body` names (`data-artifact`) and has
/// the pane list again when it differs from the one last seen. A DM first seen
/// without outputs counts as having none, so its first files open the pane.
pub(crate) fn notice(document: &web_sys::Document, body: &web_sys::HtmlElement) {
    if !body.class_list().contains("transcript") {
        return;
    }
    let Ok(Some(drawer)) = document.query_selector("details[data-artifacts]") else {
        return;
    };
    let newest = body.get_attribute("data-artifact").unwrap_or_default();
    if drawer.get_attribute("data-listed").as_deref() == Some(newest.as_str()) {
        return;
    }
    let _ = drawer.set_attribute("data-listed", &newest);
    if newest.is_empty() {
        let _ = drawer.set_attribute("data-count", "0");
    } else if let Ok(event) = web_sys::Event::new(CHANGED) {
        let _ = document.dispatch_event(&event);
    }
}
/// Whether a listing of `current` files opens the drawer: only when files
/// were added since a count the page already showed.
fn opens(previous: Option<usize>, current: usize) -> bool {
    previous.is_some_and(|previous| current > previous)
}

impl Pane {
    fn element(&self, name: &str, class: Option<&str>, text: Option<&str>) -> Option<web_sys::Element> {
        let element = self.document.create_element(name).ok()?;
        if let Some(class) = class {
            element.set_attribute("class", class).ok()?;
        }
        element.set_text_content(text);
        Some(element)
    }
    fn say(&self, parent: &web_sys::Element, text: &str) {
        if let Some(line) = self.element("p", Some("muted"), Some(text)) {
            let _ = parent.append_child(&line);
        }
    }
    fn list(self: &Rc<Self>) {
        let pane = self.clone();
        read(&format!("{}/list", self.base), move |text| {
            match text.and_then(|text| serde_json::from_str::<Listing>(&text).ok()) {
                Some(listing) => pane.show_files(listing),
                None => {
                    pane.files.set_text_content(None);
                    pane.say(&pane.files, "Artifacts are unavailable.");
                }
            }
        });
    }
    fn show_files(self: &Rc<Self>, listing: Listing) {
        self.files.set_text_content(None);
        self.counted(listing.files.len());
        let Some(artifact) = listing.artifact else {
            self.say(&self.files, "No published files yet.");
            return;
        };
        let artifact = Rc::<str>::from(artifact);
        for file in listing.files {
            let Some(button) = self.element("button", None, None) else {
                return;
            };
            let _ = button.set_attribute("type", "button");
            let details = format!("{} · {}", size(file.bytes), when(file.changed_unix));
            [
                self.element("span", None, Some(&file.path)),
                self.element("small", None, Some(&details)),
            ]
            .into_iter()
            .flatten()
            .for_each(|part| {
                let _ = button.append_child(&part);
            });
            let (pane, chosen, artifact) = (self.clone(), button.clone(), artifact.clone());
            let file = Rc::new(file);
            let clicked = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
                if let Ok(current) = pane.files.query_selector_all("[aria-current]") {
                    (0..current.length())
                        .filter_map(|index| current.item(index))
                        .filter_map(|node| node.dyn_into::<web_sys::Element>().ok())
                        .for_each(|element| {
                            let _ = element.remove_attribute("aria-current");
                        });
                }
                let _ = chosen.set_attribute("aria-current", "true");
                pane.show(&artifact, &file);
            });
            let _ = button.add_event_listener_with_callback("click", clicked.as_ref().unchecked_ref());
            clicked.forget();
            let _ = self.files.append_child(&button);
        }
        self.view.set_text_content(None);
    }
    /// Shows `files` on the toggle and opens the drawer when files were added.
    fn counted(&self, files: usize) {
        let previous = self
            .drawer
            .get_attribute("data-count")
            .and_then(|count| count.parse().ok());
        let _ = self.drawer.set_attribute("data-count", &files.to_string());
        if let Some(count) = &self.count {
            count.set_text_content((files > 0).then(|| files.to_string()).as_deref());
        }
        if opens(previous, files) {
            self.drawer.set_open(true);
        }
    }
    fn show(self: &Rc<Self>, artifact: &str, file: &File) {
        let turn = self.shown.get().wrapping_add(1);
        self.shown.set(turn);
        self.view.set_text_content(None);
        if let Some(heading) = self.element("h3", None, Some(&file.path)) {
            let _ = self.view.append_child(&heading);
        }
        let query = format!(
            "artifact={}&file={}",
            String::from(js_sys::encode_uri_component(artifact)),
            String::from(js_sys::encode_uri_component(&file.path))
        );
        let url = format!("{}/file?{query}", self.base);
        match file.kind {
            Kind::Image => {
                if let Some(image) = self.element("img", None, None) {
                    let _ = image.set_attribute("src", &url);
                    let _ = image.set_attribute("alt", &file.path);
                    let _ = self.view.append_child(&image);
                }
                self.link(&url, "Download");
            }
            Kind::Binary => {
                self.say(&self.view, "No preview for this kind of file.");
                self.link(&url, "Download");
            }
            Kind::Text => {
                let pane = self.clone();
                read(&format!("{}/preview?{query}", self.base), move |text| {
                    if pane.shown.get() != turn {
                        return;
                    }
                    match text.and_then(|text| serde_json::from_str::<Preview>(&text).ok()) {
                        Some(preview) => pane.show_text(&preview, &url),
                        None => pane.say(&pane.view, "This file is unavailable."),
                    }
                });
            }
        }
    }
    fn show_text(&self, preview: &Preview, url: &str) {
        if preview.clipped {
            self.say(
                &self.view,
                &format!(
                    "Showing the first {} of {}.",
                    size(preview.text.len() as u64),
                    size(preview.bytes)
                ),
            );
            self.link(url, "Download the whole file");
        }
        if let Some(text) = self.element("pre", None, Some(&preview.text)) {
            let _ = self.view.append_child(&text);
        }
    }
    fn link(&self, url: &str, label: &str) {
        if let Some(link) = self.element("a", None, Some(label)) {
            let _ = link.set_attribute("href", url);
            let _ = link.set_attribute("download", "");
            let _ = self.view.append_child(&link);
        }
    }
}

/// GETs `url` and hands `done` the body of a 200 answer, or nothing.
fn read(url: &str, done: impl FnOnce(Option<String>) + 'static) {
    let Ok(request) = web_sys::XmlHttpRequest::new() else {
        return done(None);
    };
    if request.open("GET", url).is_err() {
        return done(None);
    }
    request.set_timeout(15_000);
    let response = request.clone();
    let finished = Closure::once_into_js(move |_: web_sys::Event| {
        done(
            (response.status().ok() == Some(200))
                .then(|| response.response_text().ok().flatten())
                .flatten(),
        )
    });
    request.set_onloadend(Some(finished.unchecked_ref()));
    let _ = request.send();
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
    fn only_added_files_open_the_drawer() {
        assert!(!opens(None, 3), "a DM opened with files only shows the count");
        assert!(opens(Some(0), 2), "a turn's first files open it");
        assert!(opens(Some(2), 3));
        assert!(!opens(Some(3), 3), "an edit to existing files does not");
        assert!(!opens(Some(3), 1));
    }
}
