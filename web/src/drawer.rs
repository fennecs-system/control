//! What the DM page's data drawers share (Artifacts, Preview): a `<details>`
//! that reads its list each time it opens, a list of choices and a view of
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
    /// The drawer's reads are below this path.
    pub(crate) base: String,
    pub(crate) list: web_sys::Element,
    pub(crate) view: web_sys::Element,
    /// Counts what the view was asked to show, so a late answer for an
    /// earlier choice is dropped.
    shown: Cell<u32>,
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
    let drawer = Rc::new(Drawer {
        document: document.clone(),
        base,
        list,
        view,
        shown: Cell::new(0),
    });
    let details: web_sys::HtmlDetailsElement = details.dyn_into()?;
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

impl Drawer {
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
    pub(crate) fn choice(self: &Rc<Self>, name: &str, details: &str, chosen: impl Fn(&Rc<Self>) + 'static) {
        let Some(button) = self.element("button", None, None) else {
            return;
        };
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
        let (drawer, current) = (self.clone(), button.clone());
        let clicked = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
            if let Ok(marked) = drawer.list.query_selector_all("[aria-current]") {
                (0..marked.length())
                    .filter_map(|index| marked.item(index))
                    .filter_map(|node| node.dyn_into::<web_sys::Element>().ok())
                    .for_each(|element| {
                        let _ = element.remove_attribute("aria-current");
                    });
            }
            let _ = current.set_attribute("aria-current", "true");
            chosen(&drawer);
        });
        let _ = button.add_event_listener_with_callback("click", clicked.as_ref().unchecked_ref());
        clicked.forget();
        let _ = self.list.append_child(&button);
    }
    /// Empties the view for a new choice headed `title`; the turn it returns
    /// stays [`Self::current`] until the next choice.
    pub(crate) fn begin(&self, title: &str) -> u32 {
        let turn = self.shown.get().wrapping_add(1);
        self.shown.set(turn);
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
