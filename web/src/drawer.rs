//! What the DM page's unified Artifacts drawer shares across its feeds
//! (published files and live/document previews): a `<details>` that reads its
//! lists each time it opens, choices across shared lists and a single view of
//! the chosen one. Every name and text is set as text, never parsed as markup.
use std::{cell::Cell, rc::Rc};
use wasm_bindgen::{JsCast, JsValue, closure::Closure};

/// Where a drawer's parts are: the attribute on its `<details>` that holds
/// the base URL of its reads, and its list and view inside it.
pub(crate) struct Slots {
    pub(crate) base: &'static str,
    pub(crate) list: &'static str,
    pub(crate) view: &'static str,
}

pub(crate) struct Drawer {
    pub(crate) document: web_sys::Document,
    pub(crate) details: web_sys::HtmlDetailsElement,
    /// The drawer's reads are below this path.
    pub(crate) base: String,
    pub(crate) list: web_sys::Element,
    pub(crate) view: web_sys::Element,
    /// Counts what the view was asked to show across all feeds sharing `view`,
    /// so a late answer for an earlier choice in either list is dropped.
    shown: Rc<Cell<u32>>,
    reads: [Reading; 2],
}
#[derive(Default)]
struct Reading {
    busy: Cell<bool>,
    queued: Cell<bool>,
}

/// Calls `opened` each time the drawer in `slots` opens, and returns the
/// drawer; nothing if the page has none.
pub(crate) fn attach(
    document: &web_sys::Document,
    slots: &Slots,
    opened: impl Fn(&Rc<Drawer>) + 'static,
) -> Result<Option<Rc<Drawer>>, JsValue> {
    let Some(details) = document.query_selector(&format!("details[{}]", slots.base))? else {
        return Ok(None);
    };
    let (Some(base), Some(list), Some(view)) = (
        details.get_attribute(slots.base),
        details.query_selector(slots.list)?,
        details.query_selector(slots.view)?,
    ) else {
        return Ok(None);
    };
    let details: web_sys::HtmlDetailsElement = details.dyn_into()?;
    let drawer = Rc::new(Drawer {
        document: document.clone(),
        details: details.clone(),
        base,
        list,
        view,
        shown: Rc::new(Cell::new(0)),
        reads: Default::default(),
    });
    if let Some(expand) = details.query_selector("[data-drawer-expand]")? {
        let (panel, button) = (details.clone(), expand.clone());
        let clicked = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
            let expanded = !panel.has_attribute("data-expanded");
            if expanded {
                let _ = panel.set_attribute("data-expanded", "");
            } else {
                let _ = panel.remove_attribute("data-expanded");
            }
            let _ = button.set_attribute("aria-pressed", if expanded { "true" } else { "false" });
            button.set_text_content(Some(if expanded { "Restore" } else { "Expand" }));
        });
        expand.add_event_listener_with_callback("click", clicked.as_ref().unchecked_ref())?;
        clicked.forget();
    }
    if let Some(close) = details.query_selector("[data-drawer-close]")? {
        let panel = details.clone();
        let clicked = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| panel.set_open(false));
        close.add_event_listener_with_callback("click", clicked.as_ref().unchecked_ref())?;
        clicked.forget();
    }
    if details.open() {
        opened(&drawer);
    }
    let (open, shown) = (details.clone(), drawer.clone());
    let toggled = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
        if open.open() {
            opened(&shown);
        }
    });
    details.add_event_listener_with_callback("toggle", toggled.as_ref().unchecked_ref())?;
    toggled.forget();
    Ok(Some(drawer))
}

/// Text shown in the `.artifact-count` badge, or empty when nothing is listed.
pub(crate) fn badge_text(files: usize, previews: usize) -> Option<String> {
    let total = files.saturating_add(previews);
    (total > 0).then(|| total.to_string())
}

/// Refreshes `.artifact-count` from the published-file and preview counts stored on `details`.
pub(crate) fn update_badge(details: &web_sys::Element) {
    let files = details
        .get_attribute("data-count")
        .and_then(|count| count.parse::<usize>().ok())
        .unwrap_or(0);
    let previews = details
        .get_attribute("data-preview-count")
        .and_then(|count| count.parse::<usize>().ok())
        .unwrap_or(0);
    if let Ok(Some(count)) = details.query_selector(".artifact-count") {
        count.set_text_content(badge_text(files, previews).as_deref());
    }
}

impl Drawer {
    /// Attaches a secondary feed (e.g. live/document previews) to the same
    /// `<details>` and view, sharing `shown` without duplicating toolbar
    /// listeners. Returns `None` if `base_attr` or `list_selector` is absent.
    pub(crate) fn attach_feed(
        self: &Rc<Self>,
        base_attr: &'static str,
        list_selector: &'static str,
        opened: impl Fn(&Rc<Drawer>) + 'static,
    ) -> Result<Option<Rc<Drawer>>, JsValue> {
        let (Some(base), Some(list)) = (
            self.details.get_attribute(base_attr),
            self.details.query_selector(list_selector)?,
        ) else {
            return Ok(None);
        };
        let feed = Rc::new(Drawer {
            document: self.document.clone(),
            details: self.details.clone(),
            base,
            list,
            view: self.view.clone(),
            shown: self.shown.clone(),
            reads: Default::default(),
        });
        if self.details.open() {
            opened(&feed);
        }
        let (open, shown) = (self.details.clone(), feed.clone());
        let toggled = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
            if open.open() {
                opened(&shown);
            }
        });
        self.details
            .add_event_listener_with_callback("toggle", toggled.as_ref().unchecked_ref())?;
        toggled.forget();
        Ok(Some(feed))
    }
    /// Coalesce hints while a listing is in flight. A late read cannot
    /// overwrite a newer listing, and the next hint is never lost.
    pub(crate) fn reload(self: &Rc<Self>, done: fn(&Rc<Self>, Option<String>)) {
        self.load(0, "list", done);
    }
    pub(crate) fn revision(self: &Rc<Self>, done: fn(&Rc<Self>, Option<String>)) {
        self.load(1, "revision", done);
    }
    fn load(self: &Rc<Self>, slot: usize, route: &'static str, done: fn(&Rc<Self>, Option<String>)) {
        if self.reads[slot].busy.replace(true) {
            self.reads[slot].queued.set(true);
            return;
        }
        let drawer = self.clone();
        read(&format!("{}/{route}", self.base), move |text| {
            drawer.reads[slot].busy.set(false);
            done(&drawer, text);
            if drawer.reads[slot].queued.replace(false) {
                drawer.load(slot, route, done);
            }
        });
    }
    pub(crate) fn element(&self, name: &str, class: Option<&str>, text: Option<&str>) -> Option<web_sys::Element> {
        let element = self.document.create_element(name).ok()?;
        if let Some(class) = class {
            element.set_attribute("class", class).ok()?;
        }
        element.set_text_content(text);
        Some(element)
    }
    pub(crate) fn say(&self, parent: &web_sys::Element, text: &str) {
        if let Some(line) = self.element("p", Some("muted"), Some(text)) {
            let _ = parent.append_child(&line);
        }
    }
    /// Adds a choice named `name` with `details` beside it; choosing it marks
    /// it current and calls `chosen`.
    pub(crate) fn choice(
        self: &Rc<Self>,
        name: &str,
        details: &str,
        chosen: impl Fn(&Rc<Self>) + 'static,
    ) -> Option<web_sys::Element> {
        self.named_choice(name, name, details, chosen)
    }
    pub(crate) fn named_choice(
        self: &Rc<Self>,
        key: &str,
        name: &str,
        details: &str,
        chosen: impl Fn(&Rc<Self>) + 'static,
    ) -> Option<web_sys::Element> {
        let button = self.element("button", None, None)?;
        let _ = button.set_attribute("type", "button");
        [
            self.element("span", None, Some(name)),
            self.element("small", None, Some(details)),
        ]
        .into_iter()
        .flatten()
        .for_each(|part| {
            let _ = button.append_child(&part);
        });
        let (drawer, current, selected) = (self.clone(), button.clone(), key.to_owned());
        let clicked = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
            if let Ok(marked) = drawer.details.query_selector_all(".artifact-pane-files [aria-current]") {
                (0..marked.length())
                    .filter_map(|index| marked.item(index))
                    .filter_map(|node| node.dyn_into::<web_sys::Element>().ok())
                    .for_each(|element| {
                        let _ = element.remove_attribute("aria-current");
                    });
            }
            if let Ok(lists) = drawer
                .details
                .query_selector_all("[data-preview-list], [data-artifact-files]")
            {
                (0..lists.length())
                    .filter_map(|index| lists.item(index))
                    .filter_map(|node| node.dyn_into::<web_sys::Element>().ok())
                    .for_each(|list| {
                        let _ = list.remove_attribute("data-selected");
                    });
            }
            let _ = current.set_attribute("aria-current", "true");
            let _ = drawer.list.set_attribute("data-selected", &selected);
            chosen(&drawer);
        });
        let _ = button.add_event_listener_with_callback("click", clicked.as_ref().unchecked_ref());
        clicked.forget();
        let _ = self.list.append_child(&button);
        Some(button)
    }
    /// Empties the view for a new choice headed `title`; the turn it returns
    /// stays [`Self::current`] until the next choice.
    pub(crate) fn begin(&self, title: &str) -> u32 {
        let turn = self.shown.get().wrapping_add(1);
        self.shown.set(turn);
        let _ = self.view.class_list().remove_1("preview-pane-view");
        self.view.set_text_content(None);
        if let Some(heading) = self.element("h3", None, Some(title)) {
            let _ = self.view.append_child(&heading);
        }
        turn
    }
    pub(crate) fn current(&self, turn: u32) -> bool {
        self.shown.get() == turn
    }
}

/// GETs `url` and hands `done` the body of a 200 answer, or nothing.
pub(crate) fn read(url: &str, done: impl FnOnce(Option<String>) + 'static) {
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
