use std::ops::ControlFlow::{Break, Continue};
use wasm_bindgen::JsValue;

pub(super) fn attach(document: &web_sys::Document) -> Result<bool, JsValue> {
    let Some(panel) = document.query_selector("[data-sign-in-status]")? else {
        return Ok(false);
    };
    let Some(endpoint) = panel.get_attribute("data-sign-in-status") else {
        return Ok(true);
    };
    let window = web_sys::window().ok_or_else(|| JsValue::from_str("No window"))?;
    crate::status_poll::attach(&window, endpoint, move |text| {
        let Ok((phase, active, html)) = serde_json::from_str::<(String, bool, String)>(text) else {
            return Continue(());
        };
        if panel.get_attribute("data-sign-in-phase").as_deref() != Some(phase.as_str()) {
            panel.set_inner_html(&html);
            let _ = panel.set_attribute("data-sign-in-phase", &phase);
        }
        if active {
            Continue(())
        } else {
            let _ = panel.remove_attribute("data-sign-in-status");
            Break(())
        }
    })?;
    Ok(true)
}
