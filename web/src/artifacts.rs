//! The DM page's Artifacts drawer (`details[data-artifacts]`). Each time it
//! opens it lists the chat's newest published files; choosing one shows it
//! below: text as plain text, images through `<img>` (an SVG's scripts never
//! run there), anything else as a download link. Without the client the
//! drawer links to the artifacts page.
use crate::drawer::{self, Drawer, Slots, read};
use control_context::artifact_view::{File, Kind, Listing, Preview};
use std::rc::Rc;
use wasm_bindgen::JsValue;

const SLOTS: Slots = Slots {
    base: "data-artifacts",
    list: "[data-artifact-files]",
    view: "[data-artifact-view]",
};

pub(crate) fn attach(document: &web_sys::Document) -> Result<(), JsValue> {
    drawer::attach(document, &SLOTS, list)
}

fn list(drawer: &Rc<Drawer>) {
    let drawer = drawer.clone();
    read(&format!("{}/list", drawer.base), move |text| {
        match text.and_then(|text| serde_json::from_str::<Listing>(&text).ok()) {
            Some(listing) => show_files(&drawer, listing),
            None => {
                drawer.list.set_text_content(None);
                drawer.say(&drawer.list, "Artifacts are unavailable.");
            }
        }
    });
}
fn show_files(drawer: &Rc<Drawer>, listing: Listing) {
    drawer.list.set_text_content(None);
    let Some(artifact) = listing.artifact else {
        drawer.say(&drawer.list, "No published files yet.");
        return;
    };
    let artifact = Rc::<str>::from(artifact);
    for file in listing.files {
        let details = format!("{} · {}", size(file.bytes), when(file.changed_unix));
        let (artifact, path) = (artifact.clone(), file.path.clone());
        let file = Rc::new(file);
        drawer.choice(&path, &details, move |drawer| show(drawer, &artifact, &file));
    }
    drawer.view.set_text_content(None);
}
fn show(drawer: &Rc<Drawer>, artifact: &str, file: &File) {
    let turn = drawer.begin(&file.path);
    let query = format!(
        "artifact={}&file={}",
        String::from(js_sys::encode_uri_component(artifact)),
        String::from(js_sys::encode_uri_component(&file.path))
    );
    let url = format!("{}/file?{query}", drawer.base);
    match file.kind {
        Kind::Image => {
            if let Some(image) = drawer.element("img", None, None) {
                let _ = image.set_attribute("src", &url);
                let _ = image.set_attribute("alt", &file.path);
                let _ = drawer.view.append_child(&image);
            }
            link(drawer, &url, "Download");
        }
        Kind::Binary => {
            drawer.say(&drawer.view, "No preview for this kind of file.");
            link(drawer, &url, "Download");
        }
        Kind::Text => {
            let pane = drawer.clone();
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
    }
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
}
