//! Pointer drag-and-drop and form interception for the DM transcript's
//! pending queue (`.dm-queue`). Reordering persists via `POST /dm/{id}/queue`
//! while protecting `.dm-queue` from live-transcript reconciliation mid-drag.
use std::{cell::RefCell, rc::Rc};
use wasm_bindgen::{JsCast, JsValue, closure::Closure};

/// Vertical pixels a row press must travel before starting a drag (grips start
/// immediately on move).
const DRAG_SLOP: f64 = 4.0;

/// Pure target slot planner given row midpoints in visual order (`midpoints`),
/// the current pointer Y coordinate (`pointer_y`), and the dragged row's current
/// visual index (`current`).
///
/// Checking strictly against adjacent siblings' midpoints avoids oscillation
/// when rows have different heights.
pub fn target_index(midpoints: &[f64], pointer_y: f64, current: usize) -> usize {
    if midpoints.is_empty() {
        return 0;
    }
    let mut target = current.min(midpoints.len() - 1);
    while target > 0 && pointer_y < midpoints[target - 1] {
        target -= 1;
    }
    while target + 1 < midpoints.len() && pointer_y > midpoints[target + 1] {
        target += 1;
    }
    target
}

pub fn moved_past_slop(start_y: f64, current_y: f64) -> bool {
    (current_y - start_y).abs() >= DRAG_SLOP
}

pub fn order_changed(initial: &[String], current: &[String]) -> bool {
    initial != current
}

pub fn encode_order(ids: &[String]) -> String {
    ids.join(",")
}

/// Whether a live transcript poll should leave `.dm-queue` untouched because
/// the operator is dragging or a reorder POST is in flight.
pub fn is_local_queue_update(dragging: bool, saving: bool) -> bool {
    dragging || saving
}

struct DragState {
    pointer_id: i32,
    start_y: f64,
    started_on_grip: bool,
    active: bool,
    section: web_sys::Element,
    list: web_sys::Element,
    item: web_sys::Element,
    initial_order: Vec<String>,
}

/// Realm-independent target-to-Element resolution (Chromium's `instanceof`
/// rejects iframe DOM objects across realms).
fn event_element(target: Option<web_sys::EventTarget>) -> Option<web_sys::Element> {
    let target = target?;
    let node: web_sys::Node = target.unchecked_into();
    match node.node_type() {
        web_sys::Node::ELEMENT_NODE => Some(node.unchecked_into()),
        web_sys::Node::TEXT_NODE => node.parent_element(),
        _ => None,
    }
}

fn queue_items(list: &web_sys::Element) -> Vec<web_sys::Element> {
    let nodes = list.child_nodes();
    (0..nodes.length())
        .filter_map(|index| nodes.item(index))
        .filter(|node| node.node_type() == web_sys::Node::ELEMENT_NODE)
        .map(|node| node.unchecked_into::<web_sys::Element>())
        .filter(|element| element.has_attribute("data-queue-run"))
        .collect()
}

fn queue_order(list: &web_sys::Element) -> Vec<String> {
    queue_items(list)
        .into_iter()
        .filter_map(|element| element.get_attribute("data-queue-run"))
        .collect()
}

fn sync_step_buttons(list: &web_sys::Element) {
    let items = queue_items(list);
    let last = items.len().saturating_sub(1);
    for (index, item) in items.iter().enumerate() {
        if let Ok(Some(up)) = item.query_selector("button[value='up']") {
            let _ = up.toggle_attribute_with_force("disabled", index == 0);
        }
        if let Ok(Some(down)) = item.query_selector("button[value='down']") {
            let _ = down.toggle_attribute_with_force("disabled", index == last);
        }
    }
}

fn restore_order(list: &web_sys::Element, initial: &[String]) {
    let items = queue_items(list);
    let mut by_id = std::collections::HashMap::with_capacity(items.len());
    for item in items {
        if let Some(id) = item.get_attribute("data-queue-run") {
            by_id.insert(id, item);
        }
    }
    for id in initial {
        if let Some(item) = by_id.remove(id) {
            let _ = list.append_child(&item);
        }
    }
    sync_step_buttons(list);
}

fn refresh_transcript() {
    if let Some(parent) = web_sys::window().and_then(|window| window.document())
        && let Ok(event) = web_sys::Event::new("control-transcript-refresh")
    {
        let _ = parent.dispatch_event(&event);
    }
}

fn show_error(section: &web_sys::Element, message: &str) {
    if let Ok(Some(error)) = section.query_selector(".dm-queue-error") {
        error.set_text_content(Some(message));
        let _ = error.remove_attribute("hidden");
    }
}

fn clear_error(section: &web_sys::Element) {
    if let Ok(Some(error)) = section.query_selector(".dm-queue-error") {
        let _ = error.set_attribute("hidden", "");
    }
}

fn post_reorder(
    section: &web_sys::Element,
    list: Option<&web_sys::Element>,
    fallback_order: Option<&[String]>,
    action: &str,
    payload: &str,
) {
    if section.has_attribute("data-queue-saving") {
        return;
    }
    let restore = |list: &Option<web_sys::Element>, fallback: &Option<Vec<String>>| {
        if let (Some(list), Some(order)) = (list.as_ref(), fallback.as_ref()) {
            restore_order(list, order);
        }
    };
    let list_owned = list.cloned();
    let fallback_owned = fallback_order.map(|order| order.to_vec());
    let Ok(request) = web_sys::XmlHttpRequest::new() else {
        restore(&list_owned, &fallback_owned);
        refresh_transcript();
        return;
    };
    if request.open("POST", action).is_err()
        || request
            .set_request_header("Content-Type", "application/x-www-form-urlencoded")
            .is_err()
        || request.set_request_header("Accept", "application/json").is_err()
    {
        restore(&list_owned, &fallback_owned);
        refresh_transcript();
        return;
    }
    request.set_timeout(15_000);
    let _ = section.set_attribute("data-queue-saving", "");
    let _ = section.set_attribute("aria-busy", "true");
    clear_error(section);
    let response = request.clone();
    let done_section = section.clone();
    let done_list = list_owned.clone();
    let done_fallback = fallback_owned.clone();
    let finished = Closure::<dyn FnMut(web_sys::Event)>::once(move |_| {
        let _ = done_section.remove_attribute("data-queue-saving");
        let _ = done_section.remove_attribute("aria-busy");
        let value = response
            .response_text()
            .ok()
            .flatten()
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok());
        if response.status().ok() != Some(200) || value.as_ref().is_none_or(|v| v["ok"] != true) {
            restore(&done_list, &done_fallback);
            let _ = done_section.remove_attribute("data-queue-focus");
            let message = value
                .as_ref()
                .and_then(|v| v["error"].as_str())
                .unwrap_or("Could not save queue order. Check the queue before retrying.");
            show_error(&done_section, message);
        }
        refresh_transcript();
    });
    request.set_onloadend(Some(finished.as_ref().unchecked_ref()));
    if request.send_with_opt_str(Some(payload)).is_err() {
        let _ = section.remove_attribute("data-queue-saving");
        let _ = section.remove_attribute("aria-busy");
        let _ = section.remove_attribute("data-queue-focus");
        restore(&list_owned, &fallback_owned);
        show_error(section, "Could not save queue order. Check the queue before retrying.");
        refresh_transcript();
    }
    finished.forget();
}

/// Restores focus to a moved row's step button after reconciliation replaces
/// `.dm-queue` (for keyboard ↑ / ↓ reordering). Falls back to the opposite
/// direction button if the row reached the top or bottom boundary.
pub fn restore_focus(body: &web_sys::HtmlElement, target: Option<&str>) {
    let Some((run_id, direction)) = target.and_then(|value| value.split_once(':')) else {
        return;
    };
    let Ok(Some(section)) = body.query_selector(".dm-queue") else {
        return;
    };
    let Ok(Some(list)) = section.query_selector(".dm-queue-list") else {
        return;
    };
    let Some(item) = queue_items(&list)
        .into_iter()
        .find(|item| item.get_attribute("data-queue-run").as_deref() == Some(run_id))
    else {
        return;
    };
    let fallback = if direction == "up" { "down" } else { "up" };
    for value in [direction, fallback] {
        if let Ok(Some(button)) = item.query_selector(&format!("button[value='{value}']"))
            && !button.has_attribute("disabled")
        {
            let _ = button.unchecked_into::<web_sys::HtmlElement>().focus();
            return;
        }
    }
}

fn build_order_payload(order: &[String]) -> Option<String> {
    let params = web_sys::UrlSearchParams::new().ok()?;
    params.append("order", &encode_order(order));
    params.append("response", "json");
    Some(String::from(params.to_string()))
}

pub fn attach(frame: &web_sys::HtmlIFrameElement) -> Result<(), JsValue> {
    let Some(document) = frame.content_document() else {
        return Ok(());
    };
    let Some(root) = document.document_element() else {
        return Ok(());
    };
    if root.has_attribute("data-queue-handler") {
        return Ok(());
    }
    root.set_attribute("data-queue-handler", "")?;

    let drag: Rc<RefCell<Option<DragState>>> = Rc::new(RefCell::new(None));

    let down_state = drag.clone();
    let pointerdown = Closure::<dyn FnMut(web_sys::PointerEvent)>::new(move |event: web_sys::PointerEvent| {
        // Ignore additional pointers while a drag is already tracked so a second
        // touch or click can never overwrite and strand `data-queue-dragging`.
        if down_state.borrow().is_some() {
            return;
        }
        if event.pointer_type() == "mouse" && event.button() != 0 {
            return;
        }
        let Some(target) = event_element(event.target()) else {
            return;
        };
        if target
            .closest("button, a, input, select, textarea, form")
            .ok()
            .flatten()
            .is_some()
        {
            return;
        }
        let Ok(Some(item)) = target.closest(".queued-turn") else {
            return;
        };
        let Ok(Some(section)) = item.closest(".dm-queue") else {
            return;
        };
        if section.has_attribute("data-queue-saving") {
            return;
        }
        let Ok(Some(list)) = section.query_selector(".dm-queue-list") else {
            return;
        };
        let initial_order = queue_order(&list);
        if initial_order.len() < 2 {
            return;
        }
        let started_on_grip = target.closest(".queue-grip").ok().flatten().is_some();
        if started_on_grip {
            event.prevent_default();
        }
        let pointer_id = event.pointer_id();
        let _ = list.set_pointer_capture(pointer_id);
        *down_state.borrow_mut() = Some(DragState {
            pointer_id,
            start_y: event.client_y() as f64,
            started_on_grip,
            active: false,
            section,
            list,
            item,
            initial_order,
        });
    });
    document.add_event_listener_with_callback("pointerdown", pointerdown.as_ref().unchecked_ref())?;
    pointerdown.forget();

    let finish_drag = |drag: &Rc<RefCell<Option<DragState>>>, event: &web_sys::PointerEvent, commit: bool| {
        let state = {
            let mut slot = drag.borrow_mut();
            match slot.as_ref() {
                Some(active) if active.pointer_id == event.pointer_id() => slot.take(),
                _ => None,
            }
        };
        let Some(state) = state else {
            return;
        };
        let _ = state.list.release_pointer_capture(state.pointer_id);
        if !state.active {
            return;
        }
        let _ = state.section.remove_attribute("data-queue-dragging");
        let _ = state.item.remove_attribute("data-dragging");
        if !commit {
            restore_order(&state.list, &state.initial_order);
            return;
        }
        let current_order = queue_order(&state.list);
        if !order_changed(&state.initial_order, &current_order) {
            return;
        }
        if let (Some(action), Some(payload)) = (
            state.section.get_attribute("data-queue-reorder"),
            build_order_payload(&current_order),
        ) {
            post_reorder(
                &state.section,
                Some(&state.list),
                Some(&state.initial_order),
                &action,
                &payload,
            );
        }
    };

    let move_state = drag.clone();
    let pointermove = Closure::<dyn FnMut(web_sys::PointerEvent)>::new(move |event: web_sys::PointerEvent| {
        if event.pointer_type() == "mouse" && (event.buttons() & 1) == 0 {
            finish_drag(&move_state, &event, false);
            return;
        }
        let mut slot = move_state.borrow_mut();
        let Some(state) = slot.as_mut() else {
            return;
        };
        if state.pointer_id != event.pointer_id() {
            return;
        }
        let pointer_y = event.client_y() as f64;
        if !state.active {
            if !state.started_on_grip && !moved_past_slop(state.start_y, pointer_y) {
                return;
            }
            state.active = true;
            let _ = state.section.set_attribute("data-queue-dragging", "");
            let _ = state.item.set_attribute("data-dragging", "");
        }
        event.prevent_default();
        let items = queue_items(&state.list);
        let Some(current) = items
            .iter()
            .position(|candidate| candidate.is_same_node(Some(&state.item)))
        else {
            return;
        };
        let midpoints: Vec<f64> = items
            .iter()
            .map(|element| {
                let rect = element.get_bounding_client_rect();
                rect.top() + rect.height() / 2.0
            })
            .collect();
        let target = target_index(&midpoints, pointer_y, current);
        if target != current {
            let reference = if target > current {
                items.get(target + 1)
            } else {
                items.get(target)
            };
            let _ = state
                .list
                .insert_before(&state.item, reference.map(|node| node.as_ref()));
            sync_step_buttons(&state.list);
        }
    });
    document.add_event_listener_with_callback("pointermove", pointermove.as_ref().unchecked_ref())?;
    pointermove.forget();

    let up_state = drag.clone();
    let pointerup = Closure::<dyn FnMut(web_sys::PointerEvent)>::new(move |event: web_sys::PointerEvent| {
        finish_drag(&up_state, &event, true);
    });
    document.add_event_listener_with_callback("pointerup", pointerup.as_ref().unchecked_ref())?;
    pointerup.forget();

    let cancel_state = drag.clone();
    let pointercancel = Closure::<dyn FnMut(web_sys::PointerEvent)>::new(move |event: web_sys::PointerEvent| {
        finish_drag(&cancel_state, &event, false);
    });
    document.add_event_listener_with_callback("pointercancel", pointercancel.as_ref().unchecked_ref())?;
    pointercancel.forget();

    let lost_state = drag;
    let lostcapture = Closure::<dyn FnMut(web_sys::PointerEvent)>::new(move |event: web_sys::PointerEvent| {
        finish_drag(&lost_state, &event, false);
    });
    document.add_event_listener_with_callback("lostpointercapture", lostcapture.as_ref().unchecked_ref())?;
    lostcapture.forget();

    // Intercept accessible ↑ / ↓ step buttons so they reorder in place without
    // navigating the transcript iframe; native form submission remains the
    // no-WASM fallback.
    let submit = Closure::<dyn FnMut(web_sys::SubmitEvent)>::new(move |event: web_sys::SubmitEvent| {
        let Some(target) = event_element(event.target()) else {
            return;
        };
        if target.tag_name() != "FORM" || !target.matches(".queue-move-form").unwrap_or(false) {
            return;
        }
        let Ok(Some(section)) = target.closest(".dm-queue") else {
            return;
        };
        let Some(action) = target.get_attribute("action") else {
            return;
        };
        let form: web_sys::HtmlFormElement = target.unchecked_into();
        let prepare = || -> Result<String, JsValue> {
            let params = web_sys::UrlSearchParams::new()?;
            let data = web_sys::FormData::new_with_form(&form)?;
            for entry in js_sys::try_iter(&data)?.ok_or_else(|| JsValue::from_str("No form iterator"))? {
                let pair = js_sys::Array::from(&entry?);
                if let (Some(key), Some(value)) = (pair.get(0).as_string(), pair.get(1).as_string()) {
                    params.append(&key, &value);
                }
            }
            if let Some(button) = event.submitter()
                && let Some(name) = button.get_attribute("name")
            {
                params.append(&name, &button.get_attribute("value").unwrap_or_default());
            }
            params.append("response", "json");
            Ok(String::from(params.to_string()))
        };
        let Ok(payload) = prepare() else {
            return;
        };
        if let (Ok(Some(input)), Some(direction)) = (
            form.query_selector("input[name='move_id']"),
            event.submitter().and_then(|button| button.get_attribute("value")),
        ) && let Some(run_id) = input.get_attribute("value")
        {
            let _ = section.set_attribute("data-queue-focus", &format!("{run_id}:{direction}"));
        }
        event.prevent_default();
        post_reorder(&section, None, None, &action, &payload);
    });
    document.add_event_listener_with_callback("submit", submit.as_ref().unchecked_ref())?;
    submit.forget();
    Ok(())
}

#[cfg(test)]
#[path = "queue/tests.rs"]
mod tests;
