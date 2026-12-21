//! Unified JSON-RPC 2.0 / MCP-compatible typed cross-process RPC protocol (`core::rpc`).
//!
//! Collapses request/reply, streaming chunks, and fire-and-forget notifications onto two wire
//! structs ([`Request`] and [`Response`]) paired with [`MethodSpec`] schema validation and a
//! full-duplex [`RpcPeer`] transport.

pub mod schema;
pub mod transport;

pub use schema::{
    any_value_schema, check_schema_compatible, contract_method_spec, core_contract_methods,
    find_contract_method, schema_for, schema_matches_contract, validate_hello_methods_against,
    validate_json_schema, validate_method_name, validate_schema_definition, MethodSpec, SchemaDir,
};
pub use transport::{RpcChunkSink, RpcPeer, RpcRegistry};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;

/// JSON-RPC 2.0 protocol version string emitted on outbound frames.
pub const JSONRPC_VERSION: &str = "2.0";

/// Built-in discovery method returning registered [`MethodSpec`] entries.
pub const RPC_METHODS_METHOD: &str = "rpc/methods";

/// Built-in notification method cancelling an inflight request by [`RpcId`].
pub const RPC_CANCEL_METHOD: &str = "rpc/cancel";

fn default_true() -> bool {
    true
}

fn is_true(b: &bool) -> bool {
    *b
}

fn deserialize_some_value<'de, D>(deserializer: D) -> Result<Option<Value>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Value::deserialize(deserializer).map(Some)
}

/// JSON-RPC 2.0 / MCP request identifier (`u64` or `String`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum RpcId {
    Int(u64),
    Str(String),
}

impl From<u64> for RpcId {
    fn from(id: u64) -> Self {
        Self::Int(id)
    }
}

impl From<String> for RpcId {
    fn from(id: String) -> Self {
        Self::Str(id)
    }
}

impl From<&str> for RpcId {
    fn from(id: &str) -> Self {
        Self::Str(id.to_owned())
    }
}

impl fmt::Display for RpcId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Int(n) => write!(f, "{n}"),
            Self::Str(s) => f.write_str(s),
        }
    }
}

/// JSON-RPC 2.0 request / notification wire frame (`id: None` denotes fire-and-forget `notify`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Request {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jsonrpc: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<RpcId>,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

impl Request {
    /// Constructs a JSON-RPC 2.0 request expecting one terminal [`Response`] (plus optional chunks).
    pub fn call(id: impl Into<RpcId>, method: impl Into<String>, params: Value) -> Self {
        Self {
            jsonrpc: Some(JSONRPC_VERSION.into()),
            id: Some(id.into()),
            method: method.into(),
            params,
        }
    }

    /// Constructs a JSON-RPC 2.0 fire-and-forget notification (`id` omitted).
    pub fn notify(method: impl Into<String>, params: Value) -> Self {
        Self {
            jsonrpc: Some(JSONRPC_VERSION.into()),
            id: None,
            method: method.into(),
            params,
        }
    }

    /// Returns `true` when `id` is omitted (fire-and-forget notification).
    pub fn is_notify(&self) -> bool {
        self.id.is_none()
    }

    /// Validates optional `jsonrpc` envelope version (`"2.0"` if present).
    pub fn validate_envelope(&self) -> Result<(), RpcError> {
        if let Some(v) = &self.jsonrpc {
            if v != JSONRPC_VERSION {
                return Err(RpcError::new(
                    RpcErrorCode::InvalidRequest,
                    format!("unsupported jsonrpc version '{v}' (expected '2.0')"),
                ));
            }
        }
        Ok(())
    }
}

/// JSON-RPC 2.0 response / stream-chunk wire frame (`done: false` = stream chunk; `done: true` = terminal reply).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Response {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jsonrpc: Option<String>,
    pub id: RpcId,
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub done: bool,
    #[serde(
        default,
        deserialize_with = "deserialize_some_value",
        skip_serializing_if = "Option::is_none"
    )]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

impl Response {
    /// Constructs a terminal JSON-RPC 2.0 success reply (`done: true`, omitted on the wire).
    pub fn ok(id: impl Into<RpcId>, result: Value) -> Self {
        Self {
            jsonrpc: Some(JSONRPC_VERSION.into()),
            id: id.into(),
            done: true,
            result: Some(result),
            error: None,
        }
    }

    /// Constructs a non-terminal stream chunk frame (`done: false`).
    pub fn chunk(id: impl Into<RpcId>, chunk: Value) -> Self {
        Self {
            jsonrpc: Some(JSONRPC_VERSION.into()),
            id: id.into(),
            done: false,
            result: Some(chunk),
            error: None,
        }
    }

    /// Constructs a terminal JSON-RPC 2.0 error reply (`done: true`).
    pub fn err(id: impl Into<RpcId>, error: RpcError) -> Self {
        Self {
            jsonrpc: Some(JSONRPC_VERSION.into()),
            id: id.into(),
            done: true,
            result: None,
            error: Some(error),
        }
    }

    /// Validates response envelope invariants (`jsonrpc`, `done` vs `error`, and `result` XOR `error`).
    pub fn validate_shape(&self) -> Result<(), String> {
        if let Some(v) = &self.jsonrpc {
            if v != JSONRPC_VERSION {
                return Err(format!("unsupported jsonrpc version '{v}' (expected '2.0')"));
            }
        }
        if !self.done {
            if self.error.is_some() {
                return Err("stream chunk (done=false) must not carry an error".into());
            }
            if self.result.is_none() {
                return Err("stream chunk (done=false) must carry a result".into());
            }
            return Ok(());
        }
        match (self.result.is_some(), self.error.is_some()) {
            (true, true) => Err("response must not carry both result and error".into()),
            (false, false) => Err("terminal response must carry either result or error".into()),
            _ => Ok(()),
        }
    }
}

/// Standard JSON-RPC 2.0 and server-reserved error codes (`-32700`, `-32600..=-32603`, `-32000..=-32099`).
/// Wire frames carry [`RpcError::code`] as an integer `i64`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(i64)]
pub enum RpcErrorCode {
    ParseError = -32700,
    InvalidRequest = -32600,
    MethodNotFound = -32601,
    InvalidParams = -32602,
    InternalError = -32603,
    InvalidResult = -32000,
    Forbidden = -32001,
    NotFound = -32002,
    Timeout = -32003,
    Cancelled = -32004,
    Upstream = -32005,
    PreconditionFailed = -32006,
    Unauthorized = -32007,
}

impl RpcErrorCode {
    /// Returns the numeric JSON-RPC 2.0 integer code.
    pub const fn code(self) -> i64 {
        self as i64
    }

    /// Maps a numeric JSON-RPC 2.0 integer code back to a known [`RpcErrorCode`], if any.
    pub const fn from_code(code: i64) -> Option<Self> {
        match code {
            -32700 => Some(Self::ParseError),
            -32600 => Some(Self::InvalidRequest),
            -32601 => Some(Self::MethodNotFound),
            -32602 => Some(Self::InvalidParams),
            -32603 => Some(Self::InternalError),
            -32000 => Some(Self::InvalidResult),
            -32001 => Some(Self::Forbidden),
            -32002 => Some(Self::NotFound),
            -32003 => Some(Self::Timeout),
            -32004 => Some(Self::Cancelled),
            -32005 => Some(Self::Upstream),
            -32006 => Some(Self::PreconditionFailed),
            -32007 => Some(Self::Unauthorized),
            _ => None,
        }
    }
}

impl From<RpcErrorCode> for i64 {
    fn from(code: RpcErrorCode) -> Self {
        code.code()
    }
}

impl fmt::Display for RpcErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.code())
    }
}

/// JSON-RPC 2.0 error payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl RpcError {
    /// Constructs an [`RpcError`] from an [`RpcErrorCode`] (or raw JSON-RPC `i64` code) and message.
    pub fn new(code: impl Into<i64>, message: impl Into<String>) -> Self {
        Self { code: code.into(), message: message.into(), data: None }
    }

    /// Constructs an [`RpcError`] carrying structured `data`.
    pub fn with_data(code: impl Into<i64>, message: impl Into<String>, data: Value) -> Self {
        Self { code: code.into(), message: message.into(), data: Some(data) }
    }

    /// Returns the recognized [`RpcErrorCode`] for `self.code`, if it is a standard/reserved code.
    pub const fn error_code(&self) -> Option<RpcErrorCode> {
        RpcErrorCode::from_code(self.code)
    }
}

impl fmt::Display for RpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "rpc error {}: {}", self.code, self.message)
    }
}

impl std::error::Error for RpcError {}

/// Payload for [`RPC_CANCEL_METHOD`] (`rpc/cancel`) notifications.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CancelParams {
    pub id: RpcId,
}

/// Untagged full-duplex NDJSON frame union over [`Request`] and [`Response`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum RpcFrame {
    Request(Request),
    Response(Response),
}
