//! The DM page's Preview drawer (`details[data-previews]`). Each time it
//! opens it lists the chat's container previews; choosing a running one
//! frames it at the origin the server listed, sandboxed with
//! [`SANDBOX`], beside an "open in new tab" link and a reload control. A
//! preview that is not running is listed with its state and never framed.
use crate::drawer::{self, Drawer, Slots};
use control_context::preview_view::{Address, Document, Endpoint, Listing, SANDBOX, State};
use std::rc::Rc;
use wasm_bindgen::{JsCast, JsValue, closure::Closure};

const SLOTS: Slots = Slots {
    base: "data-previews",
    list: "[data-preview-list]",
    view: "[data-preview-view]",
};

pub(crate) fn attach(document: &web_sys::Document) -> Result<(), JsValue> {
    let Some(drawer) = drawer::attach(document, &SLOTS, list)? else {
        return Ok(());
    };
    let changed = Closure::<dyn FnMut()>::new(move || {
        if drawer
            .document
            .query_selector("details[data-previews][open]")
            .ok()
            .flatten()
            .is_some()
        {
            list(&drawer);
        }
    });
    document.add_event_listener_with_callback(crate::REFRESH, changed.as_ref().unchecked_ref())?;
    changed.forget();
    Ok(())
}

fn list(drawer: &Rc<Drawer>) {
    drawer.reload(listed);
}
fn listed(drawer: &Rc<Drawer>, text: Option<String>) {
    let selected = drawer.list.get_attribute("data-selected");
    drawer.list.set_text_content(None);
    // Parsing re-checks every address; a listing with any other URL is
    // refused whole.
    match text.and_then(|text| serde_json::from_str::<Listing>(&text).ok()) {
        Some(listing) if listing.endpoints.is_empty() && listing.documents.is_empty() => {
            drawer.say(&drawer.list, "No previews in this DM.")
        }
        Some(listing) => {
            for document in listing.documents {
                let key = format!("doc:{}", document.id);
                if selected.as_deref() == Some(&key)
                    && drawer
                        .view
                        .query_selector(".document-preview")
                        .ok()
                        .flatten()
                        .and_then(|shown| shown.text_content())
                        .as_deref()
                        != Some(document.text.as_str())
                {
                    show_document(drawer, &document);
                }
                let title = document.title.clone();
                drawer.named_choice(&key, &title, "Google Doc", move |drawer| {
                    show_document(drawer, &document)
                });
            }
            listing.endpoints.into_iter().for_each(|endpoint| {
                let details = format!(":{} · {}", endpoint.port, endpoint.state.label());
                let (id, endpoint) = (endpoint.id.clone(), Rc::new(endpoint));
                drawer.choice(&id, &details, move |drawer| show(drawer, &endpoint));
            });
        }
        None => drawer.say(&drawer.list, "Previews are unavailable."),
    }
}

fn show_document(drawer: &Rc<Drawer>, document: &Document) {
    drawer.begin(&document.title);
    let (Some(tools), Some(body)) = (
        drawer.element("div", Some("preview-tools"), None),
        drawer.element("div", Some("document-preview-body"), None),
    ) else {
        return;
    };
    // Validate even persisted ids before constructing an external link.
    if !document.id.is_empty()
        && document
            .id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        && let Some(open) = drawer.element("a", None, Some("Open in Google Docs ↗"))
    {
        let _ = open.set_attribute(
            "href",
            &format!("https://docs.google.com/document/d/{}/edit", document.id),
        );
        let _ = open.set_attribute("target", "_blank");
        let _ = open.set_attribute("rel", "noopener noreferrer");
        let _ = tools.append_child(&open);
    }
    drawer.say(
        &body,
        "Snapshot from Control's latest document operation. Updates after Control reads or edits the document.",
    );
    if let Some(text) = drawer.element("pre", Some("document-preview"), Some(&document.text)) {
        let _ = body.append_child(&text);
    }
    if document.truncated {
        drawer.say(&body, "Showing the first 16,000 characters.");
    }
    let _ = drawer.view.append_child(&tools);
    let _ = drawer.view.append_child(&body);
}
fn show(drawer: &Rc<Drawer>, endpoint: &Endpoint) {
    let turn = drawer.begin(&endpoint.id);
    match &endpoint.state {
        State::Running { address } => frame(drawer, turn, &endpoint.id, address),
        other => drawer.say(
            &drawer.view,
            &format!("This preview is {}; there is nothing to show.", other.label()),
        ),
    }
}
fn frame(drawer: &Rc<Drawer>, turn: u32, id: &str, address: &Address) {
    let (Some(tools), Some(frame)) = (
        drawer.element("div", Some("preview-tools"), None),
        drawer.element("iframe", None, None),
    ) else {
        return;
    };
    for (name, value) in frame_attributes(id) {
        let _ = frame.set_attribute(name, &value);
    }
    let _ = frame.set_attribute("src", address.as_str());
    if let Some(open) = drawer.element("a", None, Some("Open in new tab ↗")) {
        let _ = open.set_attribute("href", address.as_str());
        let _ = open.set_attribute("target", "_blank");
        let _ = open.set_attribute("rel", "noopener noreferrer");
        let _ = tools.append_child(&open);
    }
    if let Some(reload) = drawer.element("button", None, Some("Reload")) {
        let _ = reload.set_attribute("type", "button");
        // A cross-origin frame cannot be reloaded from here; loading its
        // address again is the same request.
        let (target, address) = (frame.clone(), address.clone());
        let clicked = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
            if let Ok(frame) = target.clone().dyn_into::<web_sys::HtmlIFrameElement>() {
                frame.set_src(address.as_str());
            }
        });
        let _ = reload.add_event_listener_with_callback("click", clicked.as_ref().unchecked_ref());
        clicked.forget();
        let _ = tools.append_child(&reload);
    }
    blocked(drawer, turn, &frame, address);
    let _ = drawer.view.append_child(&tools);
    let _ = drawer.view.append_child(&frame);
}
/// The page's policy lists the previews that ran when it loaded. If it
/// blocks this frame, the preview started later: say so and offer a reload
/// instead of a blank frame.
fn blocked(drawer: &Rc<Drawer>, turn: u32, frame: &web_sys::Element, address: &Address) {
    let (pane, frame, origin) = (drawer.clone(), frame.clone(), address.origin().to_owned());
    let violated = Closure::<dyn FnMut(web_sys::Event)>::new(move |event: web_sys::Event| {
        let Ok(event) = event.dyn_into::<web_sys::SecurityPolicyViolationEvent>() else {
            return;
        };
        if !pane.current(turn)
            || !event.effective_directive().starts_with("frame-src")
            || !event.blocked_uri().starts_with(&origin)
        {
            return;
        }
        frame.remove();
        pane.say(
            &pane.view,
            "This preview started after the page loaded. Reload the page to show it here.",
        );
        if let Some(reload) = pane.element("button", None, Some("Reload page")) {
            let _ = reload.set_attribute("type", "button");
            let clicked = Closure::<dyn FnMut(web_sys::Event)>::new(|_| {
                if let Some(window) = web_sys::window() {
                    let _ = window.location().reload();
                }
            });
            let _ = reload.add_event_listener_with_callback("click", clicked.as_ref().unchecked_ref());
            clicked.forget();
            let _ = pane.view.append_child(&reload);
        }
    });
    let _ = drawer
        .document
        .add_event_listener_with_callback("securitypolicyviolation", violated.as_ref().unchecked_ref());
    violated.forget();
}
/// Everything but the address: the sandbox, no referrer, and a title.
fn frame_attributes(id: &str) -> [(&'static str, String); 3] {
    [
        ("sandbox", SANDBOX.to_owned()),
        ("referrerpolicy", "no-referrer".to_owned()),
        ("title", format!("Preview {id}")),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn frames_are_sandboxed_without_a_referrer() {
        let attributes = frame_attributes("control-w-preview");
        assert_eq!(attributes[0], ("sandbox", "allow-scripts allow-forms".to_owned()));
        assert_eq!(attributes[1], ("referrerpolicy", "no-referrer".to_owned()));
        assert!(attributes.iter().all(|(name, _)| *name != "src"));
    }
    #[test]
    fn only_a_listed_preview_origin_reaches_a_frame() {
        let listed = |address: &str| {
            serde_json::from_value::<Listing>(
                serde_json::json!({"endpoints":[{"id":"p","port":3000,"state":{"status":"running","address":address}}]}),
            )
        };
        assert!(listed("http://p.localhost:41234/").is_ok());
        for other in [
            "http://127.0.0.1:8080/",
            "http://localhost:8080/dm/c-1",
            "https://example.com/",
            "javascript:alert(1)",
        ] {
            assert!(listed(other).is_err(), "{other}");
        }
    }
}
