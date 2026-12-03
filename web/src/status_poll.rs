use std::{cell::Cell, ops::ControlFlow, rc::Rc};
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use web_sys::XmlHttpRequest;

/// Watch one same-origin operation, with at most one outstanding read.
pub(super) fn attach(
    window: &web_sys::Window,
    endpoint: String,
    mut update: impl FnMut(&str) -> ControlFlow<()> + 'static,
) -> Result<(), JsValue> {
    let request = XmlHttpRequest::new()?;
    let interval = Rc::new(Cell::new(0));
    let active = interval.clone();
    let response = request.clone();
    let browser = window.clone();
    let loaded = Closure::<dyn FnMut()>::new(move || {
        if response.status().ok() == Some(200)
            && let Ok(Some(text)) = response.response_text()
            && update(&text).is_break()
        {
            browser.clear_interval_with_handle(active.get());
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
    Ok(())
}
