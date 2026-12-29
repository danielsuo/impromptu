pub use impromptu_core::agent::model::{
    turn_input_from_json, turn_input_to_json, turn_output_from_json, turn_output_result_from_json,
    turn_output_result_to_json, turn_output_to_json,
};
use serde_json::Value;

/// Format an [`impromptu_core::Output`]'s value as tool text output (strings verbatim, null empty, other JSON compact).
pub fn output_to_tool_text(val: Value) -> String {
    match val {
        Value::Null => String::new(),
        Value::String(s) => s,
        other => other.to_string(),
    }
}
