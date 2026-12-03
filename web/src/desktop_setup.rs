use std::ops::ControlFlow::{Break, Continue};
use wasm_bindgen::JsValue;

pub(super) fn attach(document: &web_sys::Document) -> Result<bool, JsValue> {
    let Some(setup) = document.query_selector("[data-desktop-setup]")? else {
        return Ok(false);
    };
    let window = web_sys::window().ok_or_else(|| JsValue::from_str("No window"))?;
    let endpoint = setup.get_attribute("data-desktop-setup").unwrap_or_default();
    let destination = setup.get_attribute("data-complete").unwrap_or_default();
    crate::status_poll::attach(&window.clone(), endpoint, move |phase| {
        match phase {
            "ready" => {
                let _ = window.location().replace(&destination);
                return Break(());
            }
            "starting-docker" | "building" | "failed" => {
                if setup.get_attribute("data-phase").as_deref() != Some(phase) {
                    let _ = setup.set_attribute("data-phase", phase);
                }
                if phase == "failed" {
                    return Break(());
                }
            }
            _ => {}
        }
        Continue(())
    })?;
    Ok(true)
}
