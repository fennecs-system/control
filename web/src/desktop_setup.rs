use std::{cell::Cell, rc::Rc};
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use web_sys::XmlHttpRequest;

pub(super) fn attach(document: &web_sys::Document) -> Result<bool, JsValue> {
    let Some(setup) = document.query_selector("[data-desktop-setup]")? else {
        return Ok(false);
    };
    let window = web_sys::window().ok_or_else(|| JsValue::from_str("No window"))?;
    let endpoint = setup.get_attribute("data-desktop-setup").unwrap_or_default();
    let destination = setup.get_attribute("data-complete").unwrap_or_default();
    let request = XmlHttpRequest::new()?;
    let interval = Rc::new(Cell::new(0));
    let active = interval.clone();
    let response = request.clone();
    let browser = window.clone();
    let loaded = Closure::<dyn FnMut()>::new(move || {
        if response.status().ok() != Some(200) {
            return;
        }
        match response.response_text().ok().flatten().as_deref() {
            Some("ready") => {
                browser.clear_interval_with_handle(active.get());
                let _ = browser.location().replace(&destination);
            }
            Some(phase @ ("starting-docker" | "building" | "failed")) => {
                if phase == "failed" {
                    browser.clear_interval_with_handle(active.get());
                }
                if setup.get_attribute("data-phase").as_deref() != Some(phase) {
                    let _ = setup.set_attribute("data-phase", phase);
                }
            }
            _ => {}
        }
    });
    request.set_onload(Some(loaded.as_ref().unchecked_ref()));
    request.set_timeout(10_000);
    let poll = Closure::<dyn FnMut()>::new(move || {
        if matches!(request.ready_state(), XmlHttpRequest::UNSENT | XmlHttpRequest::DONE)
            && request.open("GET", &endpoint).is_ok()
        {
            let _ = request.send();
        }
    });
    interval.set(window.set_interval_with_callback_and_timeout_and_arguments_0(poll.as_ref().unchecked_ref(), 3000)?);
    loaded.forget();
    poll.forget();
    Ok(true)
}
