//! WebAssembly bridge: the iPhone app calls the exact same Rust engine as the desktop.
use wasm_bindgen::prelude::*;

/// settings/shifts are JSON, now is "YYYY-MM-DDTHH:MM:SS" local time. Returns the Report as JSON.
#[wasm_bindgen]
pub fn compute(settings: &str, shifts: &str, now: &str) -> Result<String, JsValue> {
    wage_core::compute_json(settings, shifts, now).map_err(|e| JsValue::from_str(&e))
}

/// Default settings (from your paystubs) as JSON.
#[wasm_bindgen]
pub fn default_settings() -> String {
    serde_json_string(&wage_core::Settings::default())
}

/// Merge two JSON shift lists (newest edit wins).
#[wasm_bindgen]
pub fn merge(a: &str, b: &str) -> Result<String, JsValue> {
    let a: Vec<wage_core::Shift> = from(a)?;
    let b: Vec<wage_core::Shift> = from(b)?;
    Ok(serde_json_string(&wage_core::merge(&a, &b)))
}

fn from<T: serde::de::DeserializeOwned>(s: &str) -> Result<T, JsValue> {
    wage_core_json::from_str(s).map_err(|e| JsValue::from_str(&e.to_string()))
}
fn serde_json_string<T: serde::Serialize>(v: &T) -> String {
    wage_core_json::to_string(v).unwrap_or_default()
}
use serde_json as wage_core_json;
