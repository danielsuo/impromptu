//! Typed `core::rpc` contract methods owned/consumed by `ui/`.

use impromptu_host::plugin::{
    StoreDeletedResult, StoreRowResult, StoreRowsResult, StoreTableDeleteParams,
    StoreTableGetParams, StoreTablePatchParams, StoreTablePutParams, StoreTableQueryParams,
    TapeLatestSeqParams, TapeLatestSeqResult, TapeSinceSeqParams, TapeSkillUsageParams,
    WidgetActionParams, METHOD_STORE_TABLE_DELETE, METHOD_STORE_TABLE_GET,
    METHOD_STORE_TABLE_PATCH, METHOD_STORE_TABLE_PUT, METHOD_STORE_TABLE_QUERY,
    METHOD_TAPE_LATEST_SEQ, METHOD_TAPE_SINCE_SEQ, METHOD_TAPE_SKILL_USAGE, METHOD_WIDGET_ACTION,
};
use impromptu_host::plugin::WidgetActionResult;
use impromptu_host::rpc::MethodSpec;
use serde_json::Value;

pub fn methods() -> Vec<MethodSpec> {
    vec![
        MethodSpec::rpc::<StoreTableQueryParams, StoreRowsResult>(METHOD_STORE_TABLE_QUERY),
        MethodSpec::rpc::<StoreTableGetParams, StoreRowResult>(METHOD_STORE_TABLE_GET),
        MethodSpec::rpc::<StoreTablePutParams, StoreRowResult>(METHOD_STORE_TABLE_PUT),
        MethodSpec::rpc::<StoreTablePatchParams, StoreRowResult>(METHOD_STORE_TABLE_PATCH),
        MethodSpec::rpc::<StoreTableDeleteParams, StoreDeletedResult>(METHOD_STORE_TABLE_DELETE),
        MethodSpec::rpc::<WidgetActionParams, WidgetActionResult>(METHOD_WIDGET_ACTION),
        MethodSpec::rpc::<TapeLatestSeqParams, TapeLatestSeqResult>(METHOD_TAPE_LATEST_SEQ),
        MethodSpec::rpc::<TapeSinceSeqParams, Value>(METHOD_TAPE_SINCE_SEQ),
        MethodSpec::rpc::<TapeSkillUsageParams, Value>(METHOD_TAPE_SKILL_USAGE),
    ]
}
