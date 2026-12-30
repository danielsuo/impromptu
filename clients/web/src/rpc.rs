//! Typed `core::rpc` contract methods owned by `ui/`.

use impromptu_core::plugin::{WidgetActionError, WidgetActionResult};
use impromptu_core::rpc::{MethodSpec, RpcError, RpcErrorCode};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const METHOD_WIDGET_ACTION: &str = "widget/action";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct WidgetActionParams {
    pub widget_kind: String,
    pub action: String,
    #[serde(default)]
    pub payload: Value,
}

pub fn rpc_error_to_widget(err: RpcError) -> WidgetActionError {
    match err.error_code() {
        Some(RpcErrorCode::Forbidden) => WidgetActionError::Forbidden(err.message),
        Some(RpcErrorCode::NotFound) => WidgetActionError::NotFound(err.message),
        Some(RpcErrorCode::InvalidParams | RpcErrorCode::InvalidRequest) => {
            WidgetActionError::BadRequest(err.message)
        }
        _ => WidgetActionError::Upstream(err.message),
    }
}

pub fn widget_action_method_spec() -> MethodSpec {
    MethodSpec::rpc::<WidgetActionParams, WidgetActionResult>(METHOD_WIDGET_ACTION)
}

pub fn methods() -> Vec<MethodSpec> {
    vec![widget_action_method_spec()]
}
