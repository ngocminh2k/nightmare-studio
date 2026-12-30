//! Provider transport adapters (`http_json`, `openai_compatible`, `command`, `gemini`, `router_text`).

pub mod base;
pub mod command;
pub mod gemini;
pub mod http_json;
pub mod openai_compatible;
pub mod router_text;

pub use command::CommandAdapter;
pub use gemini::{
    build_gemini_adapter, GeminiAdapter, GeminiImageOptions, DEFAULT_GEMINI_IMAGE_SIZE,
    INTERACTIONS_API_REVISION,
};
pub use http_json::HttpJsonAdapter;
pub use openai_compatible::OpenAICompatibleAdapter;
pub use router_text::{
    build_router_text_adapter, build_router_text_adapter_for, parse_router_json_object,
    sanitize_json_control_chars, RouterTextAdapter,
};

use crate::contracts::{ProviderAdapter, ProviderError, ProviderResult};
use serde_json::{Map as JsonMap, Value as JsonValue};
use std::collections::BTreeMap;
use std::sync::Arc;

/// Build one of the three generic `ProviderAdapter` implementations from a JSON spec block.
pub fn build_generic_adapter(
    kind: &str,
    provider_id: &str,
    spec: &JsonMap<String, JsonValue>,
    limits: Option<&JsonValue>,
) -> ProviderResult<Arc<dyn ProviderAdapter>> {
    let eff_limits = limits
        .or_else(|| spec.get("limits"))
        .cloned()
        .unwrap_or_else(|| JsonValue::Object(JsonMap::new()));
    let timeout_s = spec
        .get("timeout_s")
        .and_then(JsonValue::as_f64)
        .or_else(|| eff_limits.get("timeout_s").and_then(JsonValue::as_f64))
        .unwrap_or(120.0);

    match kind {
        "openai_compatible" => {
            let mut adapter = OpenAICompatibleAdapter::new(provider_id);
            adapter.base_url = str_field(spec, "base_url");
            adapter.path = str_field(spec, "path");
            adapter.method = opt_str(spec, "method")
                .unwrap_or("POST")
                .to_ascii_uppercase();
            adapter.auth = spec
                .get("auth")
                .cloned()
                .unwrap_or_else(|| JsonValue::String("none".to_string()));
            adapter.timeout_s = timeout_s;
            if let Some(eb) = spec.get("extra_body").and_then(JsonValue::as_object) {
                adapter.extra_body = eb.clone();
            }
            if let Some(bm) = spec.get("body_map").and_then(JsonValue::as_object) {
                let mut map = BTreeMap::new();
                for (k, v) in bm {
                    if let Some(s) = v.as_str() {
                        map.insert(k.clone(), s.to_string());
                    }
                }
                if !map.is_empty() {
                    adapter.body_map = map;
                }
            }
            adapter.response = spec
                .get("response")
                .cloned()
                .unwrap_or_else(|| JsonValue::Object(JsonMap::new()));
            adapter.limits = eff_limits;
            Ok(Arc::new(adapter))
        }
        "http_json" => {
            let mut adapter = HttpJsonAdapter::new(provider_id);
            adapter.base_url = str_field(spec, "base_url");
            adapter.path = str_field(spec, "path");
            adapter.method = opt_str(spec, "method")
                .unwrap_or("POST")
                .to_ascii_uppercase();
            adapter.auth = spec
                .get("auth")
                .cloned()
                .unwrap_or_else(|| JsonValue::String("none".to_string()));
            adapter.timeout_s = timeout_s;
            adapter.body = spec
                .get("body")
                .cloned()
                .unwrap_or_else(|| JsonValue::Object(JsonMap::new()));
            adapter.response = spec
                .get("response")
                .cloned()
                .unwrap_or_else(|| JsonValue::Object(JsonMap::new()));
            adapter.async_block = spec
                .get("async")
                .cloned()
                .unwrap_or_else(|| JsonValue::Object(JsonMap::new()));
            adapter.limits = eff_limits;
            Ok(Arc::new(adapter))
        }
        "command" => {
            let argv = spec
                .get("argv")
                .and_then(JsonValue::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(JsonValue::as_str)
                        .map(str::to_string)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let mut adapter = CommandAdapter::new(provider_id, argv);
            adapter.stdin = opt_str(spec, "stdin").map(str::to_string);
            adapter.timeout_s = timeout_s;
            adapter.response = spec
                .get("response")
                .cloned()
                .unwrap_or_else(|| JsonValue::Object(JsonMap::new()));
            adapter.limits = eff_limits;
            Ok(Arc::new(adapter))
        }
        other => Err(ProviderError::config(
            provider_id,
            format!(
                "provider '{provider_id}' có kind '{other}' không có generic adapter tương ứng \
                 (hợp lệ: openai_compatible, http_json, command)."
            ),
        )),
    }
}

fn str_field(map: &JsonMap<String, JsonValue>, key: &str) -> String {
    map.get(key)
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .to_string()
}

fn opt_str<'a>(map: &'a JsonMap<String, JsonValue>, key: &str) -> Option<&'a str> {
    map.get(key).and_then(JsonValue::as_str)
}
