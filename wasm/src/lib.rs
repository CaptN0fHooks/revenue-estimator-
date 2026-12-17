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

/// Paystub text rows (JSON array of strings) -> Paystub JSON.
#[wasm_bindgen]
pub fn parse_paystub(lines: &str) -> Result<String, JsValue> {
    wage_core::parse_paystub_json(lines).map_err(|e| JsValue::from_str(&e))
}

/// Expert review of one paystub -> Review JSON.
#[wasm_bindgen]
pub fn review_paystub(stub: &str, settings: &str, shifts: &str, records: &str) -> Result<String, JsValue> {
    wage_core::review_paystub_json(stub, settings, shifts, records).map_err(|e| JsValue::from_str(&e))
}

/// Estimate vs actual for one paystub -> Comparison JSON.
#[wasm_bindgen]
pub fn compare_paystub(stub: &str, settings: &str, shifts: &str) -> Result<String, JsValue> {
    wage_core::compare_paystub_json(stub, settings, shifts).map_err(|e| JsValue::from_str(&e))
}

/// Merge two JSON paystub-record lists (newest edit wins).
#[wasm_bindgen]
pub fn report_pdf(stub: &str, settings: &str, shifts: &str, prepared: &str, photos: &str, blob: &[u8]) -> Result<Vec<u8>, JsValue> {
    wage_core::report_pdf_json(stub, settings, shifts, prepared, photos, blob).map_err(|e| JsValue::from_str(&e))
}

#[wasm_bindgen]
pub fn report_csv(stub: &str, settings: &str, shifts: &str, prepared: &str) -> Result<String, JsValue> {
    wage_core::report_csv_json(stub, settings, shifts, prepared).map_err(|e| JsValue::from_str(&e))
}

#[wasm_bindgen]
pub fn report_file_name(stub: &str, ext: &str) -> Result<String, JsValue> {
    wage_core::report_file_name_json(stub, ext).map_err(|e| JsValue::from_str(&e))
}

#[wasm_bindgen]
pub fn merge_paystubs(a: &str, b: &str) -> Result<String, JsValue> {
    let a: Vec<wage_core::paystub::PaystubRecord> = from(a)?;
    let b: Vec<wage_core::paystub::PaystubRecord> = from(b)?;
    Ok(serde_json_string(&wage_core::paystub::merge_records(&a, &b)))
}

fn from<T: serde::de::DeserializeOwned>(s: &str) -> Result<T, JsValue> {
    wage_core_json::from_str(s).map_err(|e| JsValue::from_str(&e.to_string()))
}
fn serde_json_string<T: serde::Serialize>(v: &T) -> String {
    wage_core_json::to_string(v).unwrap_or_default()
}
use serde_json as wage_core_json;

/// Every logged day as CSV for Excel or Google Sheets.
#[wasm_bindgen]
pub fn days_csv(settings: &str, shifts: &str, now: &str) -> Result<String, JsValue> {
    wage_core::days_csv_json(settings, shifts, now).map_err(|e| JsValue::from_str(&e))
}
