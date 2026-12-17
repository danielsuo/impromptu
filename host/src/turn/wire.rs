use super::context::{EventPartsExt, InputTurnExt, OutputTurnExt};
use super::model::Part;
use super::state::{StatePatch, StepDecision, TurnState};
use impromptu_core::{Event, Input, Output};
use serde_json::Value;
use std::collections::BTreeMap;

/// Format an [`Output`]'s value as tool text output (strings verbatim, null empty, other JSON compact).
pub fn output_to_tool_text(val: Value) -> String {
    match val {
        Value::Null => String::new(),
        Value::String(s) => s,
        other => other.to_string(),
    }
}

/// Serialize a turn-aware [`Input`] with flat `kind`/`payload`/`turn`/`parts` fields for tape/trace.
pub fn turn_input_to_json(inp: &Input) -> Value {
    let mut map = serde_json::Map::new();
    map.insert("name".into(), Value::String(inp.name.clone()));
    map.insert("kind".into(), Value::String(inp.event.kind.clone()));
    map.insert("payload".into(), inp.event.payload.clone());
    let parts = inp.parts();
    if !parts.is_empty() {
        map.insert("parts".into(), serde_json::to_value(parts).unwrap_or(Value::Null));
    }
    map.insert("turn".into(), Value::from(inp.seq));
    Value::Object(map)
}

/// Deserialize a turn-aware [`Input`] from the flat tape/trace shape.
pub fn turn_input_from_json(val: &Value) -> Result<Input, String> {
    let obj = val.as_object().ok_or_else(|| "expected Input object".to_string())?;
    let name = obj.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
    let kind = obj.get("kind").and_then(Value::as_str).unwrap_or_default().to_string();
    let payload = obj.get("payload").cloned().unwrap_or(Value::Null);
    let mut ev = Event::new(kind, payload);
    if let Some(pv) = obj.get("parts") {
        let parts: Vec<Part> = serde_json::from_value(pv.clone()).map_err(|e| e.to_string())?;
        ev.set_parts(parts);
    }
    let turn = obj.get("turn").and_then(Value::as_u64).unwrap_or(0);
    Ok(Input::new(name, ev, turn))
}

/// Serialize a turn-aware [`Output`] including [`TurnDirective`], `state_patch`, and multimodal [`Part`]s.
pub fn turn_output_to_json(out: &Output) -> Value {
    let mut map = serde_json::Map::new();
    match &out.value {
        Value::Null => {}
        Value::String(s) => drop(map.insert("text".into(), Value::String(s.clone()))),
        other => drop(map.insert("value".into(), other.clone())),
    }
    if let Some(dir) = out.directive() {
        let (next, patch) = dir.collapse_next_and_patch();
        if let Some(mut combined) = next {
            if let Some(p) = patch {
                combined.apply_patch(p);
            }
            if let Ok(v) = serde_json::to_value(&combined) {
                map.insert("next".into(), v);
            }
        } else if let Some(merged) = patch {
            if let Ok(v) = serde_json::to_value(&merged) {
                map.insert("patch".into(), v);
            }
        }
        if dir.retry {
            map.insert("retry".into(), Value::Bool(true));
        }
        if dir.compact {
            map.insert("compact".into(), Value::Bool(true));
        }
        if let Some(ref dec) = dir.decision {
            if let Ok(v) = serde_json::to_value(dec) {
                map.insert("decision".into(), v);
            }
        }
    }
    if !out.emit.is_empty() {
        if let Ok(v) = serde_json::to_value(&out.emit) {
            map.insert("emit".into(), v);
        }
    }
    if !out.state_patch.is_empty() {
        if let Ok(v) = serde_json::to_value(&out.state_patch) {
            map.insert("state_patch".into(), v);
        }
    }
    let parts = out.parts();
    if !parts.is_empty() {
        if let Ok(v) = serde_json::to_value(parts) {
            map.insert("parts".into(), v);
        }
    }
    Value::Object(map)
}

/// Deserialize a turn-aware [`Output`] from the JSON trace/tape wire representation.
pub fn turn_output_from_json(val: &Value) -> Result<Output, String> {
    let obj = val.as_object().ok_or_else(|| "expected Output object".to_string())?;
    let mut out = Output::default();
    if let Some(t) = obj.get("text").and_then(Value::as_str) {
        out.value = Value::String(t.to_string());
    } else if let Some(v) = obj.get("value") {
        out.value = v.clone();
    }
    if let Some(ev) = obj.get("emit") {
        out.emit = serde_json::from_value(ev.clone()).map_err(|e| e.to_string())?;
    }
    if let Some(nx) = obj.get("next").filter(|v| !v.is_null()) {
        let next: TurnState = serde_json::from_value(nx.clone()).map_err(|e| e.to_string())?;
        out = out.with_next(next);
    }
    if let Some(pa) = obj.get("patch").filter(|v| !v.is_null()) {
        let patch: StatePatch = serde_json::from_value(pa.clone()).map_err(|e| e.to_string())?;
        out = out.with_patch(patch);
    }
    if let Some(sp) = obj.get("state_patch") {
        let parsed: BTreeMap<String, Option<Value>> =
            serde_json::from_value(sp.clone()).map_err(|e| e.to_string())?;
        out.state_patch.extend(parsed);
    }
    if obj.get("retry").and_then(Value::as_bool) == Some(true) {
        out = out.with_retry(true);
    }
    if obj.get("compact").and_then(Value::as_bool) == Some(true) {
        out = out.with_compact(true);
    }
    if let Some(dv) = obj.get("decision").filter(|v| !v.is_null()) {
        let dec: StepDecision = serde_json::from_value(dv.clone()).map_err(|e| e.to_string())?;
        out = out.with_decision(dec);
    }
    if let Some(pv) = obj.get("parts").filter(|v| !v.is_null()) {
        let parts: Vec<Part> = serde_json::from_value(pv.clone()).map_err(|e| e.to_string())?;
        out = out.with_parts(parts);
    }
    Ok(out)
}

pub fn turn_output_result_to_json(res: &Result<Output, String>) -> Value {
    match res {
        Ok(o) => serde_json::json!({"Ok": turn_output_to_json(o)}),
        Err(e) => serde_json::json!({"Err": e}),
    }
}

pub fn turn_output_result_from_json(val: &Value) -> Result<Result<Output, String>, String> {
    if let Some(obj) = val.as_object() {
        if obj.len() == 1 {
            if let Some(ok) = obj.get("Ok") {
                return turn_output_from_json(ok).map(Ok);
            }
            if let Some(err) = obj.get("Err").and_then(Value::as_str) {
                return Ok(Err(err.to_string()));
            }
        }
    }
    turn_output_from_json(val).map(Ok)
}
