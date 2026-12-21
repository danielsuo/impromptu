//! Typed `core::rpc` contract methods owned/consumed by `ui/`.

use impromptu_core::plugin::{WidgetActionError, WidgetActionResult};
use impromptu_core::rpc::{MethodSpec, RpcError, RpcErrorCode};
use impromptu_store::rpc::{
    StoreDeletedResult, StoreRowResult, StoreRowsResult, StoreTableDeleteParams,
    StoreTableGetParams, StoreTablePatchParams, StoreTablePutParams, StoreTableQueryParams,
    METHOD_STORE_TABLE_DELETE, METHOD_STORE_TABLE_GET, METHOD_STORE_TABLE_PATCH,
    METHOD_STORE_TABLE_PUT, METHOD_STORE_TABLE_QUERY,
};
use impromptu_tape::rpc::{
    TapeLatestSeqParams, TapeLatestSeqResult, TapeSinceSeqParams, TapeSkillUsageParams,
    METHOD_TAPE_LATEST_SEQ, METHOD_TAPE_SINCE_SEQ, METHOD_TAPE_SKILL_USAGE,
};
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
    vec![
        MethodSpec::rpc::<StoreTableQueryParams, StoreRowsResult>(METHOD_STORE_TABLE_QUERY),
        MethodSpec::rpc::<StoreTableGetParams, StoreRowResult>(METHOD_STORE_TABLE_GET),
        MethodSpec::rpc::<StoreTablePutParams, StoreRowResult>(METHOD_STORE_TABLE_PUT),
        MethodSpec::rpc::<StoreTablePatchParams, StoreRowResult>(METHOD_STORE_TABLE_PATCH),
        MethodSpec::rpc::<StoreTableDeleteParams, StoreDeletedResult>(METHOD_STORE_TABLE_DELETE),
        widget_action_method_spec(),
        MethodSpec::rpc::<TapeLatestSeqParams, TapeLatestSeqResult>(METHOD_TAPE_LATEST_SEQ),
        MethodSpec::rpc::<TapeSinceSeqParams, Value>(METHOD_TAPE_SINCE_SEQ),
        MethodSpec::rpc::<TapeSkillUsageParams, Value>(METHOD_TAPE_SKILL_USAGE),
    ]
}
