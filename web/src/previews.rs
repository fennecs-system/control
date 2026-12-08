//! Live container and Google Doc previews inside the unified DM Artifacts
//! drawer (`details[data-artifacts][data-previews]`). Choosing a running
//! container preview frames it at the origin the server listed, sandboxed with
//! [`SANDBOX`], beside an "open in new tab" link and a reload control. A
//! preview that is not running is listed with its state and never framed.
use crate::drawer::{self, Drawer};
use control_context::preview_view::{Address, Document, Endpoint, Listing, SANDBOX, State};
use std::rc::Rc;
use wasm_bindgen::{JsCast, JsValue, closure::Closure};

pub(crate) fn attach_to(artifacts: &Rc<Drawer>) -> Result<(), JsValue> {
    let Some(drawer) = artifacts.attach_feed("data-previews", "[data-preview-list]", list)? else {
        return Ok(());
    };
    if !drawer.details.open() {
        list(&drawer);
    }
    let document = drawer.document.clone();
    let changed = Closure::<dyn FnMut()>::new(move || {
        if drawer.details.open() {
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
        Some(listing) => {
            let count = listing.endpoints.len() + listing.documents.len();
            let _ = drawer.details.set_attribute("data-preview-count", &count.to_string());
            drawer::update_badge(&drawer.details);
            if count == 0 {
                return;
            }
            for document in listing.documents {
                let key = format!("doc:{}", document.id);
                let active = selected.as_deref() == Some(key.as_str());
                if active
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
                if let Some(button) = drawer.named_choice(&key, &title, "Google Doc", move |drawer| {
                    show_document(drawer, &document)
                }) && active
                {
                    let _ = button.set_attribute("aria-current", "true");
                }
            }
            for endpoint in listing.endpoints {
                let details = format!(":{} · {}", endpoint.port, endpoint.state.label());
                let active = selected.as_deref() == Some(endpoint.id.as_str());
                let (id, endpoint) = (endpoint.id.clone(), Rc::new(endpoint));
                if let Some(button) = drawer.choice(&id, &details, move |drawer| show(drawer, &endpoint))
                    && active
                {
                    let _ = button.set_attribute("aria-current", "true");
                }
            }
        }
        None => {
            if drawer.details.open() {
                drawer.say(&drawer.list, "Previews are unavailable.");
            }
        }
    }
}

fn show_document(drawer: &Rc<Drawer>, document: &Document) {
    drawer.begin(&document.title);
    let _ = drawer.view.class_list().add_1("preview-pane-view");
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
    let _ = drawer.view.class_list().add_1("preview-pane-view");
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
#[path = "previews/tests.rs"]
mod tests;
