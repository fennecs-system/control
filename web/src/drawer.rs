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

/// Breakpoints (in CSS pixels) at or below which `.dm-right-sidebar` overlays
/// the DM shell instead of docking beside it (matches `@media(max-width:1100px),(max-height:580px)`).
pub(crate) const OVERLAY_MAX_WIDTH: f64 = 1100.0;
pub(crate) const OVERLAY_MAX_HEIGHT: f64 = 580.0;

/// Which section of the unified DM right-hand sidebar is active.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PanelTab {
    Artifacts,
    Requests,
}

/// Whether a count update for either feed (Artifacts or Requests) should open
/// the unified right sidebar: only when items increased from a previously
/// recorded count while the panel is closed (never steals focus when already
/// open).
pub(crate) fn should_open_on_increase(previous: Option<usize>, current: usize, panel_open: bool) -> bool {
    !panel_open && previous.is_some_and(|previous| current > previous)
}

/// Whether a pending-request count reading should open the unified right
/// sidebar to Requests:
/// - On the first reading (`previous.is_none()`): opens automatically whenever
///   pending requests exist (`current > 0`), unless the operator already closed
///   the panel in this page view (`user_closed`).
/// - On subsequent readings (`previous.is_some()`): delegates to
///   [`should_open_on_increase`] so once closed, it stays closed while the same
///   requests remain pending and only re-opens when a new request arrives.
pub(crate) fn should_open_for_requests(
    previous: Option<usize>,
    current: usize,
    panel_open: bool,
    user_closed: bool,
) -> bool {
    if panel_open {
        return false;
    }
    match previous {
        None => current > 0 && !user_closed,
        Some(_) => should_open_on_increase(previous, current, panel_open),
    }
}

/// Whether an initial pending-request reading pre-selects the Requests tab so
/// opening the closed right sidebar lands directly on pending decisions.
pub(crate) fn should_preselect_requests(
    previous: Option<usize>,
    current: usize,
    panel_open: bool,
    tab_chosen: bool,
) -> bool {
    previous.is_none() && current > 0 && !panel_open && !tab_chosen
}

/// Text shown in pending-request badges, or empty when nothing is pending.
pub(crate) fn request_badge_text(current: usize) -> Option<String> {
    (current > 0).then(|| current.to_string())
}

/// Whether viewport dimensions put `.dm-right-sidebar` into overlay mode
/// (either narrow width `<= 1100px` or short zoomed height `<= 580px`).
pub(crate) fn is_overlay_dimensions(width: f64, height: f64) -> bool {
    width <= OVERLAY_MAX_WIDTH || height <= OVERLAY_MAX_HEIGHT
}

/// Whether covered shell controls behind the right sidebar should be marked
/// `inert` so keyboard focus cannot escape into obscured header/chat controls.
/// Focus mode (`expanded`) leaves the shell un-inert so the pinned live
/// composer and top-left workspace menu button remain interactive.
pub(crate) fn should_mark_shell_inert(panel_open: bool, overlay: bool, expanded: bool) -> bool {
    panel_open && overlay && !expanded
}

/// Resulting `(expanded, shell_inert)` state after switching to `tab`.
/// Switching from expanded Artifacts to Requests clears focus mode and
/// immediately restores `inert` on covered shell controls in overlay mode.
pub(crate) fn tab_switch_state(tab: PanelTab, expanded: bool, panel_open: bool, overlay: bool) -> (bool, bool) {
    let next_expanded = match tab {
        PanelTab::Artifacts => expanded,
        PanelTab::Requests => false,
    };
    (
        next_expanded,
        should_mark_shell_inert(panel_open, overlay, next_expanded),
    )
}

/// Whether keyboard focus should move into `.dm-right-sidebar` when covered
/// shell regions become `inert` (opening in overlay mode, resizing into
/// overlay mode while open, or leaving expanded mode for Requests in overlay).
pub(crate) fn should_focus_overlay_panel(inert: bool, focus_inside_sidebar: bool) -> bool {
    inert && !focus_inside_sidebar
}

/// Whether pressing `Escape` should close the right sidebar and return focus
/// to its toggle button. Never steals `Escape` from an open `.dm-menu` or from
/// the chat composer when the panel is docked on desktop.
pub(crate) fn should_close_on_escape(
    panel_open: bool,
    overlay: bool,
    focus_inside_panel: bool,
    dm_menu_open: bool,
) -> bool {
    panel_open && !dm_menu_open && (overlay || focus_inside_panel)
}

fn current_overlay_mode() -> bool {
    web_sys::window()
        .and_then(|window| {
            let width = window.inner_width().ok()?.as_f64()?;
            let height = window.inner_height().ok()?.as_f64()?;
            Some(is_overlay_dimensions(width, height))
        })
        .unwrap_or(false)
}

/// Switches the DM right-hand sidebar to `tab` when its radio input is present.
pub(crate) fn select_tab(details: &web_sys::Element, tab: PanelTab) {
    let selector = match tab {
        PanelTab::Artifacts => "#dm-tab-artifacts",
        PanelTab::Requests => "#dm-tab-requests",
    };
    if let Ok(Some(radio)) = details.query_selector(selector)
        && let Ok(input) = radio.dyn_into::<web_sys::HtmlInputElement>()
    {
        input.set_checked(true);
    }
}

/// Exits full-viewport focus mode on `details` and resets its Expand button.
fn clear_expanded(details: &web_sys::Element) {
    if !details.has_attribute("data-expanded") {
        return;
    }
    let _ = details.remove_attribute("data-expanded");
    if let Ok(Some(expand)) = details.query_selector("[data-drawer-expand]") {
        let _ = expand.set_attribute("aria-pressed", "false");
        expand.set_text_content(Some("Expand"));
    }
}

/// Moves keyboard focus into `.dm-right-sidebar` whenever the covered shell
/// becomes `inert` while focus is still outside the sidebar.
fn focus_overlay_panel(document: &web_sys::Document, panel: &web_sys::HtmlDetailsElement, inert: bool) {
    if let Ok(Some(sidebar)) = panel.query_selector(".dm-right-sidebar") {
        let focus_inside = document
            .active_element()
            .is_some_and(|active| sidebar.contains(Some(&active)));
        if should_focus_overlay_panel(inert, focus_inside)
            && let Ok(Some(target)) = sidebar.query_selector("[data-drawer-close]")
            && let Ok(control) = target.dyn_into::<web_sys::HtmlElement>()
        {
            let _ = control.focus();
        }
    }
}

/// Applies `inert` to covered shell regions outside `.dm-right-sidebar`, and
/// moves focus into the sidebar if the active element was just covered.
fn apply_overlay_inert(document: &web_sys::Document, panel: &web_sys::HtmlDetailsElement, inert: bool) {
    if !panel.matches(".dm-panel-toggle").unwrap_or(false) {
        return;
    }
    let selector = ".shell > .body-grid, .shell > header > .header-left, .shell > header > .header-right > :not(.dm-panel-toggle), .dm-panel-toggle > summary.panel-toggle";
    if let Ok(nodes) = document.query_selector_all(selector) {
        for index in 0..nodes.length() {
            if let Some(element) = nodes
                .item(index)
                .and_then(|node| node.dyn_into::<web_sys::Element>().ok())
            {
                if inert {
                    let _ = element.set_attribute("inert", "");
                } else {
                    let _ = element.remove_attribute("inert");
                }
            }
        }
    }
    focus_overlay_panel(document, panel, inert);
}

/// Marks covered shell regions `inert` while the right sidebar is open as an
/// overlay (`<= 1100px`), and clears `inert` when closed, docked, or expanded.
fn sync_overlay_inert(document: &web_sys::Document, panel: &web_sys::HtmlDetailsElement) {
    apply_overlay_inert(
        document,
        panel,
        should_mark_shell_inert(
            panel.open(),
            current_overlay_mode(),
            panel.has_attribute("data-expanded"),
        ),
    );
}

/// Closes `panel`, restores shell interactivity (`inert` cleared first), and
/// returns keyboard focus cleanly to `.dm-panel-toggle > summary.panel-toggle`.
fn close_and_return_focus(document: &web_sys::Document, panel: &web_sys::HtmlDetailsElement) {
    let _ = panel.set_attribute("data-user-closed", "");
    clear_expanded(panel);
    panel.set_open(false);
    sync_overlay_inert(document, panel);
    if let Ok(Some(summary)) = panel.query_selector("summary.panel-toggle")
        && let Ok(control) = summary.dyn_into::<web_sys::HtmlElement>()
    {
        let _ = control.focus();
    }
}

/// Listens for `Escape` on `target` (either the parent document or the
/// same-origin Requests iframe document) to close `panel` and return focus.
fn bind_escape_close(
    target: &web_sys::Document,
    parent_doc: &web_sys::Document,
    panel: &web_sys::HtmlDetailsElement,
    focus_always_inside: bool,
) -> Result<(), JsValue> {
    if let Some(root) = target.document_element() {
        if root.has_attribute("data-dm-panel-escape") {
            return Ok(());
        }
        let _ = root.set_attribute("data-dm-panel-escape", "");
    }
    let (doc, panel) = (parent_doc.clone(), panel.clone());
    let keydown = Closure::<dyn FnMut(web_sys::KeyboardEvent)>::new(move |event: web_sys::KeyboardEvent| {
        if event.key() != "Escape" {
            return;
        }
        let dm_menu_open = doc.query_selector(".dm-menu[open]").ok().flatten().is_some();
        let focus_inside =
            focus_always_inside || doc.active_element().is_some_and(|active| panel.contains(Some(&active)));
        if should_close_on_escape(panel.open(), current_overlay_mode(), focus_inside, dm_menu_open) {
            event.prevent_default();
            close_and_return_focus(&doc, &panel);
        }
    });
    target.add_event_listener_with_callback("keydown", keydown.as_ref().unchecked_ref())?;
    keydown.forget();
    Ok(())
}

/// Wires `Escape` close on the same-origin Requests iframe's `contentDocument`
/// both immediately and after any iframe reload, since iframe key events do
/// not bubble across document boundaries to the parent document.
fn attach_requests_frame_escape(
    parent_doc: &web_sys::Document,
    panel: &web_sys::HtmlDetailsElement,
) -> Result<(), JsValue> {
    let Some(frame) = panel
        .query_selector("iframe.chat-requests-frame")?
        .and_then(|node| node.dyn_into::<web_sys::HtmlIFrameElement>().ok())
    else {
        return Ok(());
    };
    if let Some(content_doc) = frame.content_document() {
        let _ = bind_escape_close(&content_doc, parent_doc, panel, true);
    }
    let (doc, panel, loaded_frame) = (parent_doc.clone(), panel.clone(), frame.clone());
    let loaded = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
        if let Some(content_doc) = loaded_frame.content_document() {
            let _ = bind_escape_close(&content_doc, &doc, &panel, true);
        }
    });
    frame.add_event_listener_with_callback("load", loaded.as_ref().unchecked_ref())?;
    loaded.forget();
    Ok(())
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
        let (doc, panel, button) = (document.clone(), details.clone(), expand.clone());
        let clicked = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
            let expanded = !panel.has_attribute("data-expanded");
            if expanded {
                select_tab(&panel, PanelTab::Artifacts);
                let _ = panel.set_attribute("data-expanded", "");
            } else {
                let _ = panel.remove_attribute("data-expanded");
            }
            let _ = button.set_attribute("aria-pressed", if expanded { "true" } else { "false" });
            button.set_text_content(Some(if expanded { "Restore" } else { "Expand" }));
            sync_overlay_inert(&doc, &panel);
        });
        expand.add_event_listener_with_callback("click", clicked.as_ref().unchecked_ref())?;
        clicked.forget();
    }
    if let Some(close) = details.query_selector("[data-drawer-close]")? {
        let (doc, panel) = (document.clone(), details.clone());
        let clicked = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
            close_and_return_focus(&doc, &panel);
        });
        close.add_event_listener_with_callback("click", clicked.as_ref().unchecked_ref())?;
        clicked.forget();
    }
    if let Ok(radios) = details.query_selector_all("input.dm-panel-radio") {
        for index in 0..radios.length() {
            if let Some(radio) = radios
                .item(index)
                .and_then(|node| node.dyn_into::<web_sys::HtmlInputElement>().ok())
            {
                let (doc, panel, input) = (document.clone(), details.clone(), radio.clone());
                let changed = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
                    let _ = panel.set_attribute("data-tab-chosen", "");
                    let tab = if input.value() == "requests" {
                        PanelTab::Requests
                    } else {
                        PanelTab::Artifacts
                    };
                    let (next_expanded, inert) = tab_switch_state(
                        tab,
                        panel.has_attribute("data-expanded"),
                        panel.open(),
                        current_overlay_mode(),
                    );
                    if !next_expanded {
                        clear_expanded(&panel);
                    }
                    apply_overlay_inert(&doc, &panel, inert);
                });
                radio.add_event_listener_with_callback("change", changed.as_ref().unchecked_ref())?;
                changed.forget();
            }
        }
    }
    if details.matches(".dm-panel-toggle").unwrap_or(false) {
        bind_escape_close(document, document, &details, false)?;
        attach_requests_frame_escape(document, &details)?;

        if let Some(window) = web_sys::window() {
            let (doc, panel) = (document.clone(), details.clone());
            let resized = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
                sync_overlay_inert(&doc, &panel);
            });
            window.add_event_listener_with_callback("resize", resized.as_ref().unchecked_ref())?;
            resized.forget();
        }
    }
    sync_overlay_inert(document, &details);
    if details.open() {
        opened(&drawer);
    }
    let (doc, open, shown) = (document.clone(), details.clone(), drawer.clone());
    let toggled = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
        sync_overlay_inert(&doc, &open);
        if open.open() {
            let _ = open.remove_attribute("data-user-closed");
            opened(&shown);
        } else {
            let _ = open.set_attribute("data-user-closed", "");
            clear_expanded(&open);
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

#[cfg(test)]
#[path = "drawer/tests.rs"]
mod tests;
