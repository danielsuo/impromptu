//! Minimal domain-free typed data primitives: table ORM ([`TableSchema`], [`StoreRecord`]) and
//! typed graph contracts ([`NodeKind`], [`EdgeKind`], [`TypedNode`], [`TypedEdge`],
//! [`NodeSchema`], [`EdgeSchema`], [`GraphSchemaRegistry`]).

use crate::backend::{
    is_agent_principal, is_human_principal, normalize_tag, Edge, Handle, Node,
};
use impromptu_core::rpc::{
    schema_for as rpc_schema_for, validate_json_schema, validate_schema_definition,
};
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use std::borrow::{Borrow, Cow};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::marker::PhantomData;
use std::str::FromStr;
use std::sync::{Arc, RwLock};

const MAX_SQL_IDENT_LEN: usize = 64;

pub fn validate_sql_ident<'a>(label: &str, raw: &'a str) -> Result<&'a str, String> {
    let bytes = raw.as_bytes();
    let valid_first = |b: u8| b.is_ascii_lowercase() || b == b'_';
    let valid_rest = |b: u8| valid_first(b) || b.is_ascii_digit();
    if bytes.is_empty() || bytes.len() > MAX_SQL_IDENT_LEN {
        return Err(format!("{label} identifier '{raw}' must be 1..={MAX_SQL_IDENT_LEN} bytes"));
    }
    if !valid_first(bytes[0]) || !bytes[1..].iter().copied().all(valid_rest) {
        return Err(format!("{label} identifier '{raw}' must match [a-z_][a-z0-9_]*"));
    }
    if raw.starts_with("sqlite_") {
        return Err(format!("{label} identifier '{raw}' cannot use reserved 'sqlite_' prefix"));
    }
    Ok(raw)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub enum ColType {
    Text,
    Int,
    Real,
    Bool,
    Blob,
    Json,
}

impl ColType {
    pub const fn sqlite_affinity(self) -> &'static str {
        match self {
            Self::Text | Self::Json => "TEXT",
            Self::Int | Self::Bool => "INTEGER",
            Self::Real => "REAL",
            Self::Blob => "BLOB",
        }
    }
    pub const fn default_sql_literal(self) -> &'static str {
        match self {
            Self::Text => "''",
            Self::Int | Self::Bool => "0",
            Self::Real => "0.0",
            Self::Blob => "X''",
            Self::Json => "'null'",
        }
    }
    pub fn matches(self, val: &SqlVal) -> bool {
        matches!(
            (self, val),
            (Self::Text, SqlVal::Text(_))
                | (Self::Int, SqlVal::Int(_))
                | (Self::Real, SqlVal::Real(_))
                | (Self::Bool, SqlVal::Bool(_))
                | (Self::Blob, SqlVal::Blob(_))
                | (Self::Json, SqlVal::Json(_))
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub enum SqlVal {
    Null,
    Text(String),
    Int(i64),
    Real(f64),
    Bool(bool),
    Blob(Vec<u8>),
    Json(Value),
}

impl SqlVal {
    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(v) => Some(*v),
            _ => None,
        }
    }
    pub fn display_key(&self) -> String {
        match self {
            Self::Text(s) => s.clone(),
            Self::Int(i) => i.to_string(),
            Self::Real(f) => f.to_string(),
            Self::Bool(b) => b.to_string(),
            Self::Null => "null".into(),
            Self::Blob(b) => format!("blob({})", b.len()),
            Self::Json(v) => v.to_string(),
        }
    }
    pub fn coerce_for_col(self, ty: ColType, nullable: bool, col: &str) -> Result<Self, String> {
        if self.is_null() {
            return nullable
                .then_some(Self::Null)
                .ok_or_else(|| format!("column '{col}' is NOT NULL"));
        }
        if ty.matches(&self) {
            return Ok(self);
        }
        Err(format!("column '{col}' expects {ty:?}, got {self:?}"))
    }
}

impl From<&str> for SqlVal {
    fn from(s: &str) -> Self {
        Self::Text(s.to_owned())
    }
}
impl From<String> for SqlVal {
    fn from(s: String) -> Self {
        Self::Text(s)
    }
}
impl From<i64> for SqlVal {
    fn from(v: i64) -> Self {
        Self::Int(v)
    }
}
impl From<i32> for SqlVal {
    fn from(v: i32) -> Self {
        Self::Int(i64::from(v))
    }
}
impl From<f64> for SqlVal {
    fn from(v: f64) -> Self {
        Self::Real(v)
    }
}
impl From<bool> for SqlVal {
    fn from(v: bool) -> Self {
        Self::Bool(v)
    }
}
impl From<Vec<u8>> for SqlVal {
    fn from(v: Vec<u8>) -> Self {
        Self::Blob(v)
    }
}
impl From<&[u8]> for SqlVal {
    fn from(v: &[u8]) -> Self {
        Self::Blob(v.to_vec())
    }
}
impl From<Value> for SqlVal {
    fn from(v: Value) -> Self {
        Self::Json(v)
    }
}
impl<T: Into<SqlVal>> From<Option<T>> for SqlVal {
    fn from(opt: Option<T>) -> Self {
        opt.map_or(Self::Null, Into::into)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColDef {
    pub name: &'static str,
    pub ty: ColType,
    pub nullable: bool,
}

impl ColDef {
    pub const fn new(name: &'static str, ty: ColType) -> Self {
        Self { name, ty, nullable: false }
    }
    pub const fn nullable(name: &'static str, ty: ColType) -> Self {
        Self { name, ty, nullable: true }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndexDef {
    pub name: &'static str,
    pub columns: &'static [&'static str],
    pub unique: bool,
}

impl IndexDef {
    pub const fn new(name: &'static str, columns: &'static [&'static str]) -> Self {
        Self { name, columns, unique: false }
    }
    pub const fn unique(name: &'static str, columns: &'static [&'static str]) -> Self {
        Self { name, columns, unique: true }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TableSchema {
    pub name: &'static str,
    pub primary_key: &'static str,
    pub columns: &'static [ColDef],
    pub indexes: &'static [IndexDef],
    pub versioned: bool,
}

/// Returns `true` when `name` (ASCII case-insensitive) names a built-in core store table
/// (`nodes`, `node_tag_index`, `edges`, `events`, `store_meta`, `op_dedupe`, `_orm_tables`, or
/// `sqlite_*`) that may never be registered, read, mutated, or dropped via [`TableSchema`],
/// [`TableSpec`], or generic table operations.
pub fn is_builtin_store_table(name: &str) -> bool {
    let low = name.trim().to_ascii_lowercase();
    matches!(
        low.as_str(),
        "nodes"
            | "node_tag_index"
            | "store_meta"
            | "edges"
            | "events"
            | "op_dedupe"
            | "_orm_tables"
    ) || low.starts_with("sqlite_")
}

fn validate_schema_parts<'a>(
    name: &str,
    primary_key: &str,
    versioned: bool,
    cols: impl Iterator<Item = (&'a str, ColType, bool)>,
    idxs: impl Iterator<Item = (&'a str, Vec<&'a str>)>,
) -> Result<(), String> {
    validate_sql_ident("table", name)?;
    if is_builtin_store_table(name) {
        return Err(format!("table '{name}' is a reserved built-in store table"));
    }
    validate_sql_ident("primary_key", primary_key)?;
    let col_list: Vec<_> = cols.collect();
    if col_list.is_empty() {
        return Err(format!("table '{name}' must declare at least one column"));
    }
    let mut seen = BTreeSet::new();
    for &(cname, _, _) in &col_list {
        validate_sql_ident("column", cname)?;
        if !seen.insert(cname) {
            return Err(format!("table '{name}' has duplicate column '{cname}'"));
        }
        if versioned && matches!(cname, "version" | "updated_at") {
            return Err(format!(
                "versioned table '{name}' reserves column '{cname}' as ORM-managed"
            ));
        }
    }
    let (_, pk_ty, pk_null) = col_list
        .iter()
        .copied()
        .find(|&(c, _, _)| c == primary_key)
        .ok_or_else(|| format!("table '{name}' primary_key '{primary_key}' not in columns"))?;
    if pk_null || !matches!(pk_ty, ColType::Text | ColType::Int) {
        return Err(format!(
            "table '{name}' primary_key '{primary_key}' must be non-null Text or Int"
        ));
    }
    let mut idx_names = BTreeSet::new();
    for (iname, icols) in idxs {
        validate_sql_ident("index", iname)?;
        if !idx_names.insert(iname) {
            return Err(format!("table '{name}' has duplicate index '{iname}'"));
        }
        if icols.is_empty() {
            return Err(format!("index '{iname}' on '{name}' has no columns"));
        }
        for ic in icols {
            let is_sys = versioned && matches!(ic, "version" | "updated_at");
            if !is_sys && !seen.contains(ic) {
                return Err(format!(
                    "index '{iname}' references unknown column '{ic}' on '{name}'"
                ));
            }
        }
    }
    Ok(())
}

impl TableSchema {
    pub fn validate(&self) -> Result<(), String> {
        validate_schema_parts(
            self.name,
            self.primary_key,
            self.versioned,
            self.columns.iter().map(|c| (c.name, c.ty, c.nullable)),
            self.indexes.iter().map(|i| (i.name, i.columns.to_vec())),
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ColSpec {
    pub name: String,
    pub ty: ColType,
    pub nullable: bool,
}

impl ColSpec {
    pub fn new(name: impl Into<String>, ty: ColType) -> Self {
        Self { name: name.into(), ty, nullable: false }
    }
    pub fn nullable(name: impl Into<String>, ty: ColType) -> Self {
        Self { name: name.into(), ty, nullable: true }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IndexSpec {
    pub name: String,
    pub columns: Vec<String>,
    #[serde(default)]
    pub unique: bool,
}

impl IndexSpec {
    pub fn new(name: impl Into<String>, columns: Vec<String>) -> Self {
        Self { name: name.into(), columns, unique: false }
    }
    pub fn unique(name: impl Into<String>, columns: Vec<String>) -> Self {
        Self { name: name.into(), columns, unique: true }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TableSpec {
    pub name: String,
    pub primary_key: String,
    pub columns: Vec<ColSpec>,
    #[serde(default)]
    pub indexes: Vec<IndexSpec>,
    #[serde(default)]
    pub versioned: bool,
}

impl From<&TableSchema> for TableSpec {
    fn from(s: &TableSchema) -> Self {
        Self {
            name: s.name.to_owned(),
            primary_key: s.primary_key.to_owned(),
            columns: s
                .columns
                .iter()
                .map(|c| ColSpec { name: c.name.to_owned(), ty: c.ty, nullable: c.nullable })
                .collect(),
            indexes: s
                .indexes
                .iter()
                .map(|i| IndexSpec {
                    name: i.name.to_owned(),
                    columns: i.columns.iter().map(|c| (*c).to_owned()).collect(),
                    unique: i.unique,
                })
                .collect(),
            versioned: s.versioned,
        }
    }
}

impl TableSpec {
    pub fn new(
        name: impl Into<String>,
        primary_key: impl Into<String>,
        columns: Vec<ColSpec>,
    ) -> Self {
        Self {
            name: name.into(),
            primary_key: primary_key.into(),
            columns,
            indexes: Vec::new(),
            versioned: false,
        }
    }
    pub fn with_indexes(mut self, indexes: Vec<IndexSpec>) -> Self {
        self.indexes = indexes;
        self
    }
    pub fn with_versioned(mut self, versioned: bool) -> Self {
        self.versioned = versioned;
        self
    }
    pub fn validate(&self) -> Result<(), String> {
        validate_schema_parts(
            &self.name,
            &self.primary_key,
            self.versioned,
            self.columns.iter().map(|c| (c.name.as_str(), c.ty, c.nullable)),
            self.indexes
                .iter()
                .map(|i| (i.name.as_str(), i.columns.iter().map(String::as_str).collect())),
        )
    }
    pub fn find_col(&self, name: &str) -> Option<&ColSpec> {
        self.columns.iter().find(|c| c.name == name)
    }
    pub fn pk_col(&self) -> &ColSpec {
        self.find_col(&self.primary_key).expect("validated TableSpec has pk")
    }
    pub fn iter_cols(&self) -> impl Iterator<Item = (&str, ColType, bool)> + '_ {
        self.columns.iter().map(|c| (c.name.as_str(), c.ty, c.nullable))
    }
    pub fn col_type(&self, name: &str) -> Option<(ColType, bool)> {
        if let Some(c) = self.find_col(name) {
            return Some((c.ty, c.nullable));
        }
        (self.versioned && matches!(name, "version" | "updated_at"))
            .then_some((ColType::Int, false))
    }
    pub fn validate_pk(&self, pk: SqlVal) -> Result<SqlVal, String> {
        let c = self.pk_col();
        let v = pk.coerce_for_col(c.ty, false, &c.name)?;
        if let SqlVal::Text(ref s) = v {
            if s.trim().is_empty() || s.chars().any(char::is_control) {
                return Err(format!(
                    "primary key '{}.{}' must be non-empty without control chars",
                    self.name, c.name
                ));
            }
        }
        Ok(v)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RowData {
    pub columns: BTreeMap<String, SqlVal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<i64>,
}

pub trait FromSqlVal: Sized {
    fn from_sql_val(col: &str, val: &SqlVal) -> Result<Self, String>;
}

impl FromSqlVal for String {
    fn from_sql_val(col: &str, val: &SqlVal) -> Result<Self, String> {
        match val {
            SqlVal::Text(s) => Ok(s.clone()),
            _ => Err(format!("column '{col}' is not Text")),
        }
    }
}
impl FromSqlVal for i64 {
    fn from_sql_val(col: &str, val: &SqlVal) -> Result<Self, String> {
        match val {
            SqlVal::Int(v) => Ok(*v),
            _ => Err(format!("column '{col}' is not Int")),
        }
    }
}
impl FromSqlVal for f64 {
    fn from_sql_val(col: &str, val: &SqlVal) -> Result<Self, String> {
        match val {
            SqlVal::Real(v) => Ok(*v),
            _ => Err(format!("column '{col}' is not Real")),
        }
    }
}
impl FromSqlVal for bool {
    fn from_sql_val(col: &str, val: &SqlVal) -> Result<Self, String> {
        match val {
            SqlVal::Bool(v) => Ok(*v),
            _ => Err(format!("column '{col}' is not Bool")),
        }
    }
}
impl FromSqlVal for Vec<u8> {
    fn from_sql_val(col: &str, val: &SqlVal) -> Result<Self, String> {
        match val {
            SqlVal::Blob(b) => Ok(b.clone()),
            _ => Err(format!("column '{col}' is not Blob")),
        }
    }
}
impl FromSqlVal for Value {
    fn from_sql_val(col: &str, val: &SqlVal) -> Result<Self, String> {
        match val {
            SqlVal::Json(v) => Ok(v.clone()),
            _ => Err(format!("column '{col}' is not Json")),
        }
    }
}
impl<T: FromSqlVal> FromSqlVal for Option<T> {
    fn from_sql_val(col: &str, val: &SqlVal) -> Result<Self, String> {
        if val.is_null() { Ok(None) } else { T::from_sql_val(col, val).map(Some) }
    }
}

impl RowData {
    pub fn get<T: FromSqlVal>(&self, col: &str) -> Result<T, String> {
        let val = self.columns.get(col).ok_or_else(|| format!("missing column '{col}'"))?;
        T::from_sql_val(col, val)
    }
    pub fn get_json(&self, col: &str) -> Result<Value, String> {
        match self.columns.get(col).ok_or_else(|| format!("missing column '{col}'"))? {
            SqlVal::Json(v) => Ok(v.clone()),
            SqlVal::Text(s) => serde_json::from_str(s)
                .map_err(|e| format!("invalid json in column '{col}': {e}")),
            SqlVal::Null => Ok(Value::Null),
            other => Err(format!("column '{col}' is not Json/Text, got {other:?}")),
        }
    }
    pub fn get_bool_lenient(&self, col: &str) -> Result<bool, String> {
        match self.columns.get(col).ok_or_else(|| format!("missing column '{col}'"))? {
            SqlVal::Bool(b) => Ok(*b),
            SqlVal::Int(i) => Ok(*i != 0),
            other => Err(format!("column '{col}' is not Bool/Int, got {other:?}")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VersionedRow<R> {
    #[serde(flatten)]
    pub record: R,
    pub version: u64,
    pub updated_at: i64,
}

impl<R> std::ops::Deref for VersionedRow<R> {
    type Target = R;
    fn deref(&self) -> &Self::Target {
        &self.record
    }
}

impl<R> std::ops::DerefMut for VersionedRow<R> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.record
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TableRowResult {
    pub table: String,
    pub row: RowData,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DeletedRowRef {
    pub table: String,
    pub pk: SqlVal,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub enum FilterOp {
    Eq(SqlVal),
    Ne(SqlVal),
    Gt(SqlVal),
    Gte(SqlVal),
    Lt(SqlVal),
    Lte(SqlVal),
    In(Vec<SqlVal>),
    IsNull,
    IsNotNull,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Filter {
    pub column: String,
    pub op: FilterOp,
}

impl Filter {
    pub fn eq(col: impl Into<String>, val: impl Into<SqlVal>) -> Self {
        Self { column: col.into(), op: FilterOp::Eq(val.into()) }
    }
    pub fn ne(col: impl Into<String>, val: impl Into<SqlVal>) -> Self {
        Self { column: col.into(), op: FilterOp::Ne(val.into()) }
    }
    pub fn gt(col: impl Into<String>, val: impl Into<SqlVal>) -> Self {
        Self { column: col.into(), op: FilterOp::Gt(val.into()) }
    }
    pub fn gte(col: impl Into<String>, val: impl Into<SqlVal>) -> Self {
        Self { column: col.into(), op: FilterOp::Gte(val.into()) }
    }
    pub fn lt(col: impl Into<String>, val: impl Into<SqlVal>) -> Self {
        Self { column: col.into(), op: FilterOp::Lt(val.into()) }
    }
    pub fn lte(col: impl Into<String>, val: impl Into<SqlVal>) -> Self {
        Self { column: col.into(), op: FilterOp::Lte(val.into()) }
    }
    pub fn is_in<I, V>(col: impl Into<String>, vals: I) -> Self
    where
        I: IntoIterator<Item = V>,
        V: Into<SqlVal>,
    {
        Self { column: col.into(), op: FilterOp::In(vals.into_iter().map(Into::into).collect()) }
    }
    pub fn is_null(col: impl Into<String>) -> Self {
        Self { column: col.into(), op: FilterOp::IsNull }
    }
    pub fn is_not_null(col: impl Into<String>) -> Self {
        Self { column: col.into(), op: FilterOp::IsNotNull }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OrderBy {
    pub column: String,
    pub desc: bool,
}

impl OrderBy {
    pub fn asc(col: impl Into<String>) -> Self {
        Self { column: col.into(), desc: false }
    }
    pub fn desc(col: impl Into<String>) -> Self {
        Self { column: col.into(), desc: true }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TableQuery {
    #[serde(default)]
    pub filters: Vec<Filter>,
    #[serde(default)]
    pub order_by: Vec<OrderBy>,
    #[serde(default)]
    pub limit: Option<usize>,
}

impl TableQuery {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn where_eq(col: impl Into<String>, val: impl Into<SqlVal>) -> Self {
        Self::new().filter(Filter::eq(col, val))
    }
    pub fn filter(mut self, f: Filter) -> Self {
        self.filters.push(f);
        self
    }
    pub fn order_by(mut self, o: OrderBy) -> Self {
        self.order_by.push(o);
        self
    }
    pub fn limit(mut self, lim: usize) -> Self {
        self.limit = Some(lim);
        self
    }
    pub fn validate_against(&self, spec: &TableSpec) -> Result<(), String> {
        for f in &self.filters {
            validate_sql_ident("filter column", &f.column)?;
            let (ty, _) = spec.col_type(&f.column).ok_or_else(|| {
                format!("filter references unknown column '{}' on '{}'", f.column, spec.name)
            })?;
            let chk = |v: &SqlVal| -> Result<(), String> {
                v.clone().coerce_for_col(ty, false, &f.column).map(|_| ())
            };
            match &f.op {
                FilterOp::Eq(v)
                | FilterOp::Ne(v)
                | FilterOp::Gt(v)
                | FilterOp::Gte(v)
                | FilterOp::Lt(v)
                | FilterOp::Lte(v) => chk(v)?,
                FilterOp::In(vs) => {
                    for v in vs {
                        chk(v)?;
                    }
                }
                FilterOp::IsNull | FilterOp::IsNotNull => {}
            }
        }
        for o in &self.order_by {
            validate_sql_ident("order_by column", &o.column)?;
            if spec.col_type(&o.column).is_none() {
                return Err(format!(
                    "order_by references unknown column '{}' on '{}'",
                    o.column, spec.name
                ));
            }
        }
        Ok(())
    }
}

pub trait StoreRecord: Sized {
    const SCHEMA: TableSchema;
    fn primary_key_val(&self) -> SqlVal;
    fn to_columns(&self) -> Result<BTreeMap<String, SqlVal>, String>;
    fn from_row(row: &RowData) -> Result<Self, String>;
}

#[doc(hidden)]
pub mod __macro_support {
    pub use super::{ColDef, ColType, IndexDef, RowData, SqlVal, StoreRecord, TableSchema};
    pub use serde_json::Value as JsonValue;
    pub use std::collections::BTreeMap;
}

#[macro_export]
macro_rules! __orm_rust_ty {
    (Text) => { String };
    (Int) => { i64 };
    (Real) => { f64 };
    (Bool) => { bool };
    (Blob) => { Vec<u8> };
    (Json) => { $crate::orm::__macro_support::JsonValue };
    (Option<Text>) => { Option<String> };
    (Option<Int>) => { Option<i64> };
    (Option<Real>) => { Option<f64> };
    (Option<Bool>) => { Option<bool> };
    (Option<Blob>) => { Option<Vec<u8>> };
    (Option<Json>) => { Option<$crate::orm::__macro_support::JsonValue> };
}

#[macro_export]
macro_rules! __orm_col_def {
    ($name:ident, Option<$ty:ident>) => {
        $crate::orm::__macro_support::ColDef::nullable(
            stringify!($name),
            $crate::orm::__macro_support::ColType::$ty,
        )
    };
    ($name:ident, $ty:ident) => {
        $crate::orm::__macro_support::ColDef::new(
            stringify!($name),
            $crate::orm::__macro_support::ColType::$ty,
        )
    };
}

#[macro_export]
macro_rules! __orm_idx_acc {
    ([$($acc:expr),*]) => { &[$($acc),*] };
    ([$($acc:expr),*] unique $idx:ident ( $($col:ident),+ $(,)? ) , $($rest:tt)*) => {
        $crate::__orm_idx_acc!([$($acc,)* $crate::orm::__macro_support::IndexDef::unique(stringify!($idx), &[$(stringify!($col)),+])] $($rest)*)
    };
    ([$($acc:expr),*] unique $idx:ident ( $($col:ident),+ $(,)? )) => {
        $crate::__orm_idx_acc!([$($acc,)* $crate::orm::__macro_support::IndexDef::unique(stringify!($idx), &[$(stringify!($col)),+])])
    };
    ([$($acc:expr),*] $idx:ident ( $($col:ident),+ $(,)? ) , $($rest:tt)*) => {
        $crate::__orm_idx_acc!([$($acc,)* $crate::orm::__macro_support::IndexDef::new(stringify!($idx), &[$(stringify!($col)),+])] $($rest)*)
    };
    ([$($acc:expr),*] $idx:ident ( $($col:ident),+ $(,)? )) => {
        $crate::__orm_idx_acc!([$($acc,)* $crate::orm::__macro_support::IndexDef::new(stringify!($idx), &[$(stringify!($col)),+])])
    };
}

#[macro_export]
macro_rules! store_table {
    (
        $(#[$meta:meta])*
        $vis:vis struct $Struct:ident {
            table: $table:literal,
            pk: $pk:ident,
            versioned: $versioned:literal,
            columns: {
                $($(#[$col_meta:meta])* $col:ident : $ty:ident $(< $inner:ident >)?),+ $(,)?
            }
            $(, indexes: [ $($idx_tt:tt)* ])?
            $(,)?
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq)]
        $vis struct $Struct {
            $($(#[$col_meta])* pub $col: $crate::__orm_rust_ty!($ty $(< $inner >)?),)+
        }

        impl $crate::orm::__macro_support::StoreRecord for $Struct {
            const SCHEMA: $crate::orm::__macro_support::TableSchema =
                $crate::orm::__macro_support::TableSchema {
                    name: $table,
                    primary_key: stringify!($pk),
                    columns: &[
                        $($crate::__orm_col_def!($col, $ty $(< $inner >)?),)+
                    ],
                    indexes: $crate::__orm_idx_acc!([] $($($idx_tt)*)?),
                    versioned: $versioned,
                };

            fn primary_key_val(&self) -> $crate::orm::__macro_support::SqlVal {
                $crate::orm::__macro_support::SqlVal::from(self.$pk.clone())
            }

            fn to_columns(
                &self,
            ) -> Result<$crate::orm::__macro_support::BTreeMap<String, $crate::orm::__macro_support::SqlVal>, String> {
                let mut m = $crate::orm::__macro_support::BTreeMap::new();
                $(
                    m.insert(
                        stringify!($col).to_owned(),
                        $crate::orm::__macro_support::SqlVal::from(self.$col.clone()),
                    );
                )+
                Ok(m)
            }

            fn from_row(row: &$crate::orm::__macro_support::RowData) -> Result<Self, String> {
                Ok(Self {
                    $($col: row.get::<$crate::__orm_rust_ty!($ty $(< $inner >)?)>(stringify!($col))?,)+
                })
            }
        }
    };
}

// ---------------------------------------------------------------------------
// Domain-agnostic typed graph: NodeKind, EdgeKind, TypedNode, TypedEdge,
// NodeSchema, EdgeSchema, GraphSchemaRegistry, and EdgeBackfillRule.
// ---------------------------------------------------------------------------

/// Maximum byte length of a canonical [`NodeKind`] or [`EdgeKind`].
pub const MAX_GRAPH_KIND_LEN: usize = 64;

/// Canonical ASCII regular expression shared by [`NodeKind`] and [`EdgeKind`] (enforces lowercase
/// ASCII start, `[a-z0-9_.:-]` body, and no trailing `:` or `-`; `:::` is additionally rejected).
pub const GRAPH_KIND_PATTERN: &str = "^[a-z]([a-z0-9_.:-]*[a-z0-9_.])?$";

const MAX_SCHEMA_DEPTH: usize = 64;

fn validate_graph_kind<'a>(label: &str, raw: &'a str) -> Result<&'a str, String> {
    let bytes = raw.as_bytes();
    if bytes.is_empty() {
        return Err(format!("{label} must not be empty"));
    }
    if bytes.len() > MAX_GRAPH_KIND_LEN {
        return Err(format!("{label} '{raw}' exceeds {MAX_GRAPH_KIND_LEN} bytes"));
    }
    let valid_rest =
        |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b':' | b'-');
    if !bytes[0].is_ascii_lowercase() || !bytes[1..].iter().copied().all(valid_rest) {
        return Err(format!(
            "invalid {label} '{raw}': expected canonical ASCII [a-z][a-z0-9_.:-]*"
        ));
    }
    if raw.ends_with(':') || raw.ends_with('-') {
        return Err(format!("invalid {label} '{raw}': cannot end with ':' or '-'"));
    }
    if raw.contains(":::") {
        return Err(format!("invalid {label} '{raw}': cannot contain ':::'"));
    }
    Ok(raw)
}

/// Validates a non-empty canonical node kind (`[a-z][a-z0-9_.:-]*`, `1..=64` bytes, fixed point of
/// [`normalize_tag`], rejecting empty strings, any whitespace, uppercase, trailing `:`/`-`, or `:::`).
pub fn validate_node_kind(raw: &str) -> Result<&str, String> {
    validate_graph_kind("node kind", raw)
}

/// Validates a non-empty canonical edge kind (`[a-z][a-z0-9_.:-]*`, `1..=64` bytes, rejecting
/// empty strings, any whitespace, uppercase, trailing `:`/`-`, or `:::`).
pub fn validate_non_empty_edge_kind(raw: &str) -> Result<&str, String> {
    validate_graph_kind("edge kind", raw)
}

macro_rules! define_graph_kind {
    ($(#[$meta:meta])* $Name:ident, $label:literal, $validate:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $Name(String);

        impl $Name {
            pub fn parse(raw: &str) -> Result<Self, String> {
                $validate(raw).map(|s| Self(s.to_owned()))
            }

            pub fn new(raw: impl Into<String>) -> Result<Self, String> {
                let s = raw.into();
                $validate(&s)?;
                Ok(Self(s))
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }

            pub fn into_inner(self) -> String {
                self.0
            }
        }

        impl fmt::Display for $Name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(&self.0) }
        }
        impl FromStr for $Name {
            type Err = String;
            fn from_str(s: &str) -> Result<Self, Self::Err> { Self::parse(s) }
        }
        impl AsRef<str> for $Name {
            fn as_ref(&self) -> &str { &self.0 }
        }
        impl Borrow<str> for $Name {
            fn borrow(&self) -> &str { &self.0 }
        }
        impl TryFrom<&str> for $Name {
            type Error = String;
            fn try_from(value: &str) -> Result<Self, Self::Error> { Self::parse(value) }
        }
        impl TryFrom<String> for $Name {
            type Error = String;
            fn try_from(value: String) -> Result<Self, Self::Error> { Self::new(value) }
        }
        impl From<$Name> for String {
            fn from(value: $Name) -> Self { value.0 }
        }
        impl Serialize for $Name {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.serialize_str(&self.0)
            }
        }
        impl<'de> Deserialize<'de> for $Name {
            fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                Self::new(String::deserialize(d)?).map_err(serde::de::Error::custom)
            }
        }

        impl JsonSchema for $Name {
            fn schema_name() -> Cow<'static, str> {
                Cow::Borrowed(stringify!($Name))
            }

            fn json_schema(_gen: &mut schemars::SchemaGenerator) -> schemars::Schema {
                schemars::json_schema!({
                    "type": "string",
                    "minLength": 1,
                    "maxLength": MAX_GRAPH_KIND_LEN,
                    "pattern": GRAPH_KIND_PATTERN,
                })
            }
        }
    };
}

define_graph_kind!(
    /// Validated canonical graph node kind (`[a-z][a-z0-9_.:-]*`, `1..=64` bytes).
    ///
    /// Distinct from [`EdgeKind`] so node and edge kinds are never interchangeable, and
    /// guaranteed to be an exact fixed point of [`normalize_tag`] for storage in `Node.tags`.
    NodeKind,
    "node kind",
    validate_node_kind
);

define_graph_kind!(
    /// Validated canonical graph edge kind (`[a-z][a-z0-9_.:-]*`, `1..=64` bytes).
    ///
    /// Distinct from [`NodeKind`] and guaranteed non-empty so untyped `""` edges are
    /// unrepresentable in typed APIs.
    EdgeKind,
    "edge kind",
    validate_non_empty_edge_kind
);

/// Expected JSON field type in a declarative [`NodeSchema`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FieldType {
    String,
    NonEmptyString,
    Integer,
    Number,
    Boolean,
    Array,
    Object,
    Any,
}

impl FieldType {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::String => "string",
            Self::NonEmptyString => "non_empty_string",
            Self::Integer => "integer",
            Self::Number => "number",
            Self::Boolean => "boolean",
            Self::Array => "array",
            Self::Object => "object",
            Self::Any => "any",
        }
    }

    pub fn matches(self, val: &Value) -> bool {
        match self {
            Self::String => val.is_string(),
            Self::NonEmptyString => val.as_str().is_some_and(|s| !s.trim().is_empty()),
            Self::Integer => val.is_i64() || val.is_u64(),
            Self::Number => val.is_number(),
            Self::Boolean => val.is_boolean(),
            Self::Array => val.is_array(),
            Self::Object => val.is_object(),
            Self::Any => true,
        }
    }
}

/// Non-node [`Handle`] endpoint categories for [`EdgeSchema`] and [`EdgeBackfillRule`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ActorHandleKind {
    Human,
    Agent,
    Role,
}

impl ActorHandleKind {
    pub const fn from_handle(handle: &Handle) -> Option<Self> {
        match handle {
            Handle::Human(_) => Some(Self::Human),
            Handle::Agent(_) => Some(Self::Agent),
            Handle::Role(_) => Some(Self::Role),
            Handle::Node(_) => None,
        }
    }

    pub fn from_principal(principal: &str) -> Option<Self> {
        if is_human_principal(principal) {
            Some(Self::Human)
        } else if is_agent_principal(principal) {
            Some(Self::Agent)
        } else {
            None
        }
    }
}

/// Canonicalizes a status tag (`"open"` or `"status:open"`) into `"status:open"`.
pub fn canonical_status_tag(raw: &str) -> Result<String, String> {
    if raw.is_empty() || raw.chars().any(char::is_whitespace) {
        return Err(format!("invalid status tag '{raw}': must not be empty or contain whitespace"));
    }
    let prefixed = if let Some(rest) = raw.strip_prefix("status:") {
        if rest.is_empty() {
            return Err("invalid status tag 'status:': status value must not be empty".into());
        }
        raw.to_owned()
    } else if raw.contains(':') {
        return Err(format!(
            "invalid status tag '{raw}': expected 'status:<value>' or bare '<value>'"
        ));
    } else {
        format!("status:{raw}")
    };
    let norm = normalize_tag(&prefixed)?;
    if norm != prefixed {
        return Err(format!(
            "invalid status tag '{raw}': expected canonical lowercase '{norm}'"
        ));
    }
    Ok(norm)
}

/// Declarative, domain-free schema for nodes of a single [`NodeKind`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NodeSchema {
    pub kind: NodeKind,
    /// Top-level JSON object keys required to exist and be non-`null` in `Node.body`.
    #[serde(default)]
    pub required_fields: BTreeSet<String>,
    /// Optional per-field JSON type constraints evaluated on present, non-`null` fields.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub field_types: BTreeMap<String, FieldType>,
    /// Rejects top-level keys outside `required_fields`, `field_types`, and `json_schema.properties`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deny_unknown_fields: bool,
    /// Permitted `status:<value>` tags (accepts bare `<value>` or `status:<value>`; enforces
    /// single `status:*` cardinality when non-empty).
    #[serde(default)]
    pub allowed_status_tags: BTreeSet<String>,
    /// When `true`, requires every node of this kind to carry exactly one `status:*` tag.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub require_status_tag: bool,
    /// Optional JSON Schema object for tooling introspection and pre-compiled payload checks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub json_schema: Option<Value>,
}

impl NodeSchema {
    pub fn new(kind: NodeKind) -> Self {
        Self {
            kind,
            required_fields: BTreeSet::new(),
            field_types: BTreeMap::new(),
            deny_unknown_fields: false,
            allowed_status_tags: BTreeSet::new(),
            require_status_tag: false,
            json_schema: None,
        }
    }

    /// Derives a [`NodeSchema`] from a Rust payload type's [`JsonSchema`].
    pub fn for_type<T: JsonSchema>(kind: NodeKind) -> Self {
        let schema_val = rpc_schema_for::<T>();
        let mut out = Self::new(kind);
        if let Some(obj) = schema_val.as_object() {
            if let Some(req) = obj.get("required").and_then(Value::as_array) {
                let props = obj.get("properties").and_then(Value::as_object);
                for r in req.iter().filter_map(Value::as_str) {
                    let nullable = props
                        .and_then(|p| p.get(r))
                        .is_none_or(|ps| subschema_accepts(&schema_val, ps, &Value::Null, false));
                    if !nullable {
                        out.required_fields.insert(r.to_owned());
                    }
                }
            }
            if obj.get("additionalProperties") == Some(&Value::Bool(false)) {
                out.deny_unknown_fields = true;
            }
        }
        out.json_schema = Some(schema_val);
        out
    }

    pub fn with_required_fields<I, S>(mut self, fields: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        for f in fields {
            self.required_fields.insert(f.into());
        }
        self
    }

    pub fn with_field_type(mut self, field: impl Into<String>, ty: FieldType) -> Self {
        self.field_types.insert(field.into(), ty);
        self
    }

    pub fn with_deny_unknown_fields(mut self, deny: bool) -> Self {
        self.deny_unknown_fields = deny;
        self
    }

    /// Declares allowed `status:<value>` tags (accepts bare `"<value>"` or `"status:<value>"`).
    pub fn with_allowed_status_tags<I, S>(mut self, statuses: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        for raw in statuses {
            let s = raw.as_ref();
            let entry = if s.starts_with("status:") || s.contains(':') || s.is_empty() {
                s.to_owned()
            } else {
                format!("status:{s}")
            };
            self.allowed_status_tags.insert(entry);
        }
        self
    }

    pub fn with_require_status_tag(mut self, require: bool) -> Self {
        self.require_status_tag = require;
        self
    }

    pub fn with_json_schema(mut self, schema: Value) -> Self {
        self.json_schema = Some(schema);
        self
    }

    /// Validates `tags` (expected normalized) and `body` against this schema.
    pub fn validate(&self, tags: &[String], body: &Value) -> Result<(), String> {
        let compiled = CompiledNodeSchema::compile(self.clone())?;
        compiled.validate(None, tags, body)
    }
}

#[derive(Debug, Clone, Default)]
struct CompiledJsonSchema {
    /// True iff any subschema uses `minLength`, `maxLength`, or `not` atop [`validate_json_schema`].
    has_extra_keywords: bool,
}

#[derive(Debug, Clone)]
struct CompiledNodeSchema {
    schema: NodeSchema,
    json: CompiledJsonSchema,
}

impl PartialEq for CompiledNodeSchema {
    fn eq(&self, other: &Self) -> bool {
        self.schema == other.schema
    }
}
impl Eq for CompiledNodeSchema {}

fn resolve_json_ptr<'a>(root: &'a Value, ptr: &str) -> Option<&'a Value> {
    let rest = ptr.strip_prefix('#')?;
    if rest.is_empty() {
        Some(root)
    } else if rest.starts_with('/') {
        root.pointer(rest)
    } else {
        None
    }
}

fn is_json_type(s: &str) -> bool {
    matches!(s, "null" | "boolean" | "integer" | "number" | "string" | "array" | "object")
}

fn check_u64_pair(
    obj: &serde_json::Map<String, Value>,
    lo_k: &str,
    hi_k: &str,
    kind: &NodeKind,
) -> Result<bool, String> {
    let get = |k: &str| match obj.get(k) {
        None => Ok(None),
        Some(v) => v
            .as_u64()
            .map(Some)
            .ok_or_else(|| format!("node schema '{kind}' json_schema '{k}' must be a u64")),
    };
    let (lo, hi) = (get(lo_k)?, get(hi_k)?);
    if lo.zip(hi).is_some_and(|(a, b)| a > b) {
        return Err(format!("node schema '{kind}' json_schema '{lo_k}' exceeds '{hi_k}'"));
    }
    Ok(lo.is_some() || hi.is_some())
}

fn inspect_schema_node(
    root: &Value,
    node: &Value,
    kind: &NodeKind,
    depth: usize,
    has_extra: &mut bool,
    seen: &mut BTreeSet<String>,
) -> Result<(), String> {
    if depth > MAX_SCHEMA_DEPTH || node.is_boolean() {
        return Ok(());
    }
    let obj = node
        .as_object()
        .ok_or_else(|| format!("json_schema subschema must be an object or boolean in '{kind}'"))?;
    if let Some(ptr) = obj.get("$ref").and_then(Value::as_str) {
        if let Some(t) = resolve_json_ptr(root, ptr).filter(|_| seen.insert(ptr.to_owned())) {
            inspect_schema_node(root, t, kind, depth + 1, has_extra, seen)?;
        }
    }
    match obj.get("type") {
        None => {}
        Some(Value::String(s)) if is_json_type(s) => {}
        Some(Value::Array(a)) if !a.is_empty() && a.iter().all(|v| v.as_str().is_some_and(is_json_type)) => {}
        Some(_) => return Err(format!("invalid or empty json_schema 'type' in '{kind}'")),
    }
    if let Some(req) = obj.get("required") {
        if !req.as_array().is_some_and(|a| a.iter().all(|v| v.as_str().is_some_and(|s| !s.is_empty()))) {
            return Err(format!("invalid json_schema 'required' in node schema '{kind}'"));
        }
    }
    if let Some(p) = obj.get("properties") {
        let map = p.as_object().ok_or_else(|| format!("json_schema 'properties' must be an object in '{kind}'"))?;
        for sub in map.values() {
            inspect_schema_node(root, sub, kind, depth + 1, has_extra, seen)?;
        }
    }
    if let Some(addl) = obj.get("additionalProperties") {
        inspect_schema_node(root, addl, kind, depth + 1, has_extra, seen)?;
    }
    if obj.get("enum").is_some_and(|e| e.as_array().is_none_or(Vec::is_empty)) {
        return Err(format!("json_schema 'enum' must be a non-empty array in '{kind}'"));
    }
    for kw in ["allOf", "anyOf", "oneOf"] {
        if let Some(cv) = obj.get(kw) {
            let a = cv.as_array().filter(|a| !a.is_empty()).ok_or_else(|| {
                format!("json_schema '{kw}' must be a non-empty array in '{kind}'")
            })?;
            for sub in a {
                inspect_schema_node(root, sub, kind, depth + 1, has_extra, seen)?;
            }
        }
    }
    if let Some(not_sub) = obj.get("not") {
        *has_extra = true;
        inspect_schema_node(root, not_sub, kind, depth + 1, has_extra, seen)?;
    }
    if let Some(pf) = obj.get("prefixItems") {
        let a = pf.as_array().ok_or_else(|| format!("json_schema 'prefixItems' must be an array in '{kind}'"))?;
        for sub in a {
            inspect_schema_node(root, sub, kind, depth + 1, has_extra, seen)?;
        }
    }
    match obj.get("items") {
        Some(Value::Array(a)) => {
            for sub in a {
                inspect_schema_node(root, sub, kind, depth + 1, has_extra, seen)?;
            }
        }
        Some(sub) => inspect_schema_node(root, sub, kind, depth + 1, has_extra, seen)?,
        None => {}
    }
    for dk in ["$defs", "definitions"] {
        if let Some(defs) = obj.get(dk).and_then(Value::as_object) {
            for sub in defs.values() {
                inspect_schema_node(root, sub, kind, depth + 1, has_extra, seen)?;
            }
        }
    }
    *has_extra |= check_u64_pair(obj, "minLength", "maxLength", kind)?;
    let _ = check_u64_pair(obj, "minItems", "maxItems", kind)?;
    for nk in ["minimum", "maximum", "exclusiveMinimum", "exclusiveMaximum"] {
        if obj.get(nk).is_some_and(|v| v.as_f64().is_none()) {
            return Err(format!("node schema '{kind}' json_schema '{nk}' must be a number"));
        }
    }
    if obj.get("minimum").and_then(Value::as_f64).zip(obj.get("maximum").and_then(Value::as_f64)).is_some_and(|(a, b)| a > b) {
        return Err(format!("node schema '{kind}' json_schema 'minimum' exceeds 'maximum'"));
    }
    Ok(())
}

fn schema_permits_object(root: &Value, node: &Value, d: usize, active: &mut BTreeSet<String>) -> bool {
    if d > MAX_SCHEMA_DEPTH {
        return false;
    }
    let Some(obj) = node.as_object() else {
        return node.as_bool().unwrap_or(false);
    };
    if let Some(ptr) = obj.get("$ref").and_then(Value::as_str) {
        if !active.insert(ptr.to_owned()) {
            return false;
        }
        let ok = resolve_json_ptr(root, ptr).is_some_and(|t| schema_permits_object(root, t, d + 1, active));
        active.remove(ptr);
        if !ok {
            return false;
        }
    }
    let type_ok = match obj.get("type") {
        None => true,
        Some(Value::String(s)) => s == "object",
        Some(Value::Array(a)) => a.iter().any(|v| v.as_str() == Some("object")),
        Some(_) => false,
    };
    let not_blocks = obj.get("not").is_some_and(|n| {
        n == &Value::Bool(true)
            || n.as_object().is_some_and(|m| {
                m.is_empty() || (m.len() == 1 && m.get("type").and_then(Value::as_str) == Some("object"))
            })
    });
    type_ok
        && !not_blocks
        && obj.get("const").is_none_or(Value::is_object)
        && obj.get("enum").and_then(Value::as_array).is_none_or(|a| a.iter().any(Value::is_object))
        && obj.get("allOf").and_then(Value::as_array).is_none_or(|a| a.iter().all(|s| schema_permits_object(root, s, d + 1, active)))
        && ["anyOf", "oneOf"].iter().all(|kw| {
            obj.get(*kw).and_then(Value::as_array).is_none_or(|a| a.iter().any(|s| schema_permits_object(root, s, d + 1, active)))
        })
}

fn contains_ref(v: &Value) -> bool {
    match v {
        Value::Object(m) => m.contains_key("$ref") || m.values().any(contains_ref),
        Value::Array(a) => a.iter().any(contains_ref),
        _ => false,
    }
}

fn rewrite_self_ref(v: &mut Value) {
    match v {
        Value::Object(m) => {
            if m.get("$ref").and_then(Value::as_str) == Some("#") {
                m.insert("$ref".into(), Value::String("#/$defs/__graph_root__".into()));
            }
            m.values_mut().for_each(rewrite_self_ref);
        }
        Value::Array(a) => a.iter_mut().for_each(rewrite_self_ref),
        _ => {}
    }
}

fn subschema_accepts(root: &Value, sub: &Value, val: &Value, has_extra: bool) -> bool {
    let is_self_ref = sub.as_object().is_some_and(|o| o.len() == 1 && o.get("$ref").and_then(Value::as_str) == Some("#"));
    let core_ok = if std::ptr::eq(root, sub) || is_self_ref {
        validate_json_schema(root, val).is_ok()
    } else if !contains_ref(sub) {
        validate_json_schema(sub, val).is_ok()
    } else if let (Some(ro), Some(so)) = (root.as_object(), sub.as_object()) {
        let mut scoped = Value::Object(so.clone());
        let mut root_copy = root.clone();
        rewrite_self_ref(&mut scoped);
        rewrite_self_ref(&mut root_copy);
        if let Value::Object(ref mut m) = scoped {
            if let Some(d) = ro.get("definitions") {
                let mut dc = d.clone();
                rewrite_self_ref(&mut dc);
                m.entry("definitions".to_owned()).or_insert(dc);
            }
            let mut defs = ro.get("$defs").and_then(Value::as_object).cloned().unwrap_or_default();
            defs.values_mut().for_each(rewrite_self_ref);
            defs.insert("__graph_root__".into(), root_copy);
            m.insert("$defs".into(), Value::Object(defs));
        }
        validate_json_schema(&scoped, val).is_ok()
    } else {
        validate_json_schema(sub, val).is_ok()
    };
    core_ok && (!has_extra || validate_extra_keywords(root, sub, val, 0, &mut BTreeSet::new()).is_ok())
}

fn validate_extra_keywords(
    root: &Value,
    schema: &Value,
    val: &Value,
    d: usize,
    seen: &mut BTreeSet<(String, usize)>,
) -> Result<(), String> {
    if d > MAX_SCHEMA_DEPTH {
        return Err("schema validation exceeded maximum recursion depth".into());
    }
    let Some(obj) = schema.as_object() else {
        return Ok(());
    };
    if let Some(ptr) = obj.get("$ref").and_then(Value::as_str) {
        let target = resolve_json_ptr(root, ptr).ok_or_else(|| format!("unresolved '$ref' '{ptr}'"))?;
        let key = (ptr.to_owned(), std::ptr::from_ref(val) as usize);
        if !seen.insert(key.clone()) {
            return Err(format!("cyclic '$ref' '{ptr}' made no progress"));
        }
        let res = validate_extra_keywords(root, target, val, d + 1, seen);
        seen.remove(&key);
        res?;
    }
    if obj.get("not").is_some_and(|n| subschema_accepts(root, n, val, true)) {
        return Err("value violates 'not' schema constraint".into());
    }
    if let Some(a) = obj.get("allOf").and_then(Value::as_array) {
        for sub in a {
            validate_extra_keywords(root, sub, val, d + 1, seen)?;
        }
    }
    if obj.get("anyOf").and_then(Value::as_array).is_some_and(|a| !a.iter().any(|s| subschema_accepts(root, s, val, true))) {
        return Err("value matched none of anyOf variants".into());
    }
    if obj.get("oneOf").and_then(Value::as_array).is_some_and(|a| a.iter().filter(|s| subschema_accepts(root, s, val, true)).count() != 1) {
        return Err("value failed oneOf constraint".into());
    }
    if let Some(s) = val.as_str() {
        let (lo, hi) = (obj.get("minLength").and_then(Value::as_u64), obj.get("maxLength").and_then(Value::as_u64));
        if lo.is_some() || hi.is_some() {
            let n = s.chars().count() as u64;
            if let Some(m) = lo.filter(|&m| n < m) {
                return Err(format!("string length {n} is less than minLength {m}"));
            }
            if let Some(m) = hi.filter(|&m| n > m) {
                return Err(format!("string length {n} exceeds maxLength {m}"));
            }
        }
    }
    if let Some(arr) = val.as_array() {
        let pf = obj.get("prefixItems").and_then(Value::as_array);
        let pf_len = pf.map_or(0, Vec::len);
        for (sub, item) in pf.into_iter().flatten().zip(arr.iter()) {
            validate_extra_keywords(root, sub, item, d + 1, seen)?;
        }
        match obj.get("items") {
            Some(Value::Array(ts)) => {
                for (sub, item) in ts.iter().zip(arr.iter().skip(pf_len)) {
                    validate_extra_keywords(root, sub, item, d + 1, seen)?;
                }
            }
            Some(sub) => {
                for item in arr.iter().skip(pf_len) {
                    validate_extra_keywords(root, sub, item, d + 1, seen)?;
                }
            }
            None => {}
        }
    }
    if let Some(map) = val.as_object() {
        let props = obj.get("properties").and_then(Value::as_object);
        for (k, sub) in props.into_iter().flatten() {
            if let Some(v) = map.get(k) {
                validate_extra_keywords(root, sub, v, d + 1, seen)?;
            }
        }
        if let Some(addl) = obj.get("additionalProperties").filter(|a| a.is_object()) {
            for (k, v) in map.iter().filter(|(k, _)| !props.is_some_and(|p| p.contains_key(*k))) {
                validate_extra_keywords(root, addl, v, d + 1, seen)
                    .map_err(|e| format!("additional field '{k}': {e}"))?;
            }
        }
    }
    Ok(())
}

fn collect_allowed_object_keys<'a>(
    root: &'a Value,
    schema: &'a Value,
    body: &Value,
    has_extra: bool,
    allowed: &mut BTreeSet<&'a str>,
    d: usize,
    active: &mut BTreeSet<&'a str>,
) -> bool {
    let Some(obj) = schema.as_object().filter(|_| d <= MAX_SCHEMA_DEPTH) else {
        return false;
    };
    if let Some(ptr) = obj.get("$ref").and_then(Value::as_str).filter(|p| active.insert(*p)) {
        let open = resolve_json_ptr(root, ptr).is_some_and(|t| {
            collect_allowed_object_keys(root, t, body, has_extra, allowed, d + 1, active)
        });
        active.remove(ptr);
        if open {
            return true;
        }
    }
    if matches!(obj.get("additionalProperties"), Some(Value::Bool(true) | Value::Object(_))) {
        return true;
    }
    allowed.extend(obj.get("properties").and_then(Value::as_object).into_iter().flat_map(|p| p.keys().map(String::as_str)));
    allowed.extend(obj.get("required").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str));
    if obj.get("allOf").and_then(Value::as_array).is_some_and(|a| {
        a.iter().any(|s| collect_allowed_object_keys(root, s, body, has_extra, allowed, d + 1, active))
    }) {
        return true;
    }
    ["anyOf", "oneOf"].iter().any(|kw| {
        obj.get(*kw).and_then(Value::as_array).is_some_and(|a| {
            a.iter().filter(|s| subschema_accepts(root, s, body, has_extra)).any(|s| {
                collect_allowed_object_keys(root, s, body, has_extra, allowed, d + 1, active)
            })
        })
    })
}

fn compile_json_schema(raw: &Value, kind: &NodeKind) -> Result<CompiledJsonSchema, String> {
    if !raw.is_object() {
        return Err(format!("node schema '{kind}' json_schema must be a JSON object"));
    }
    validate_schema_definition(raw)
        .map_err(|e| format!("node schema '{kind}' invalid json_schema: {e}"))?;
    let mut has_extra_keywords = false;
    inspect_schema_node(raw, raw, kind, 0, &mut has_extra_keywords, &mut BTreeSet::new())?;
    if !schema_permits_object(raw, raw, 0, &mut BTreeSet::new()) {
        return Err(format!("node schema '{kind}' json_schema root must permit JSON objects"));
    }
    Ok(CompiledJsonSchema { has_extra_keywords })
}

fn fmt_node_label(node_id: Option<&str>) -> String {
    match node_id {
        Some(id) if !id.is_empty() => format!(" '{id}'"),
        _ => String::new(),
    }
}

impl CompiledNodeSchema {
    fn compile(mut schema: NodeSchema) -> Result<Self, String> {
        for field in &schema.required_fields {
            if field.trim().is_empty() {
                return Err(format!(
                    "node schema '{}' contains an empty required_fields entry",
                    schema.kind
                ));
            }
        }
        for field in schema.field_types.keys() {
            if field.trim().is_empty() {
                return Err(format!(
                    "node schema '{}' contains an empty field_types key",
                    schema.kind
                ));
            }
        }
        let mut canon_status = BTreeSet::new();
        for raw in &schema.allowed_status_tags {
            canon_status.insert(canonical_status_tag(raw)?);
        }
        schema.allowed_status_tags = canon_status;
        let json = match schema.json_schema {
            Some(ref js) => compile_json_schema(js, &schema.kind)?,
            None => CompiledJsonSchema::default(),
        };
        Ok(Self { schema, json })
    }

    fn validate(
        &self,
        node_id: Option<&str>,
        tags: &[String],
        body: &Value,
    ) -> Result<(), String> {
        let kind = &self.schema.kind;
        let Some(map) = body.as_object() else {
            return Err(format!(
                "node{} of kind '{kind}' must have a JSON object body",
                fmt_node_label(node_id)
            ));
        };

        for field in &self.schema.required_fields {
            match map.get(field.as_str()) {
                Some(v) if !v.is_null() => {}
                Some(_) => {
                    return Err(format!(
                        "node{} of kind '{kind}' required field '{field}' must not be null",
                        fmt_node_label(node_id)
                    ));
                }
                None => {
                    return Err(format!(
                        "node{} of kind '{kind}' missing required field '{field}'",
                        fmt_node_label(node_id)
                    ));
                }
            }
        }

        for (field, &expected_ty) in &self.schema.field_types {
            if let Some(val) = map.get(field.as_str()) {
                if !val.is_null() && !expected_ty.matches(val) {
                    return Err(format!(
                        "node{} of kind '{kind}' field '{field}' expects type '{}'",
                        fmt_node_label(node_id),
                        expected_ty.as_str()
                    ));
                }
            }
        }

        if let Some(ref js) = self.schema.json_schema {
            validate_json_schema(js, body).map_err(|e| {
                format!(
                    "node{} of kind '{kind}' violates json_schema: {e}",
                    fmt_node_label(node_id)
                )
            })?;
            if self.json.has_extra_keywords {
                validate_extra_keywords(js, js, body, 0, &mut BTreeSet::new()).map_err(|e| {
                    format!(
                        "node{} of kind '{kind}' violates json_schema: {e}",
                        fmt_node_label(node_id)
                    )
                })?;
            }
        }

        if self.schema.deny_unknown_fields {
            let mut schema_keys = BTreeSet::new();
            let allows_dynamic = self.schema.json_schema.as_ref().is_some_and(|js| {
                collect_allowed_object_keys(
                    js,
                    js,
                    body,
                    self.json.has_extra_keywords,
                    &mut schema_keys,
                    0,
                    &mut BTreeSet::new(),
                )
            });
            if !allows_dynamic {
                for key in map.keys() {
                    let declared = self.schema.required_fields.contains(key.as_str())
                        || self.schema.field_types.contains_key(key.as_str())
                        || schema_keys.contains(key.as_str());
                    if !declared {
                        return Err(format!(
                            "node{} of kind '{kind}' has unknown field '{key}'",
                            fmt_node_label(node_id)
                        ));
                    }
                }
            }
        }

        if !self.schema.allowed_status_tags.is_empty() || self.schema.require_status_tag {
            let mut status_count = 0usize;
            for tag in tags {
                if tag.starts_with("status:") {
                    if !self.schema.allowed_status_tags.is_empty()
                        && !self.schema.allowed_status_tags.contains(tag.as_str())
                    {
                        return Err(format!(
                            "node{} of kind '{kind}' has disallowed status tag '{tag}'",
                            fmt_node_label(node_id)
                        ));
                    }
                    status_count += 1;
                    if status_count > 1 {
                        return Err(format!(
                            "node{} of kind '{kind}' cannot carry multiple status:* tags",
                            fmt_node_label(node_id)
                        ));
                    }
                }
            }
            if self.schema.require_status_tag && status_count == 0 {
                return Err(format!(
                    "node{} of kind '{kind}' requires a status:* tag",
                    fmt_node_label(node_id)
                ));
            }
        }

        Ok(())
    }
}

/// Declarative, domain-free schema for directed edges of a single [`EdgeKind`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EdgeSchema {
    pub kind: EdgeKind,
    /// Allowed source [`NodeKind`]s. When both `from_kinds` and `from_actor_kinds` are empty,
    /// any source is permitted.
    #[serde(default)]
    pub from_kinds: BTreeSet<NodeKind>,
    /// Allowed target [`NodeKind`]s. When both `to_kinds` and `to_actor_kinds` are empty,
    /// any target is permitted.
    #[serde(default)]
    pub to_kinds: BTreeSet<NodeKind>,
    /// Optional source actor principals (`human:<id>`, `agent:<id>`) permitted without requiring
    /// a materialized actor node carrying one of `from_kinds`.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub from_actor_kinds: BTreeSet<ActorHandleKind>,
    /// Optional target actor handles (`human:<id>`, `agent:<id>`, `role:<r>`) permitted without
    /// requiring a materialized target node carrying one of `to_kinds`.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub to_actor_kinds: BTreeSet<ActorHandleKind>,
}

impl EdgeSchema {
    pub fn new<F, T>(kind: EdgeKind, from_kinds: F, to_kinds: T) -> Self
    where
        F: IntoIterator<Item = NodeKind>,
        T: IntoIterator<Item = NodeKind>,
    {
        Self {
            kind,
            from_kinds: from_kinds.into_iter().collect(),
            to_kinds: to_kinds.into_iter().collect(),
            from_actor_kinds: BTreeSet::new(),
            to_actor_kinds: BTreeSet::new(),
        }
    }

    /// Registers an [`EdgeKind`] with unconstrained source and target endpoints.
    pub fn any(kind: EdgeKind) -> Self {
        Self::new(kind, std::iter::empty(), std::iter::empty())
    }

    pub fn with_from_actors<I: IntoIterator<Item = ActorHandleKind>>(mut self, actors: I) -> Self {
        self.from_actor_kinds.extend(actors);
        self
    }

    pub fn with_to_actors<I: IntoIterator<Item = ActorHandleKind>>(mut self, actors: I) -> Self {
        self.to_actor_kinds.extend(actors);
        self
    }

    pub fn constrains_source(&self) -> bool {
        !self.from_kinds.is_empty() || !self.from_actor_kinds.is_empty()
    }

    pub fn constrains_target(&self) -> bool {
        !self.to_kinds.is_empty() || !self.to_actor_kinds.is_empty()
    }

    pub fn source_actor_allowed(&self, src: &str) -> bool {
        ActorHandleKind::from_principal(src).is_some_and(|ak| self.from_actor_kinds.contains(&ak))
    }

    pub fn target_actor_allowed(&self, dst: &Handle) -> bool {
        ActorHandleKind::from_handle(dst).is_some_and(|ak| self.to_actor_kinds.contains(&ak))
    }

    /// Pure O(1) endpoint check against pre-resolved source and target node tag slices.
    pub fn validate_endpoints(
        &self,
        src: &str,
        src_tags: Option<&[String]>,
        dst: &Handle,
        dst_tags: Option<&[String]>,
    ) -> Result<(), String> {
        if self.constrains_source() {
            let actor_ok = self.source_actor_allowed(src);
            let node_ok = !self.from_kinds.is_empty()
                && src_tags.is_some_and(|ts| ts.iter().any(|t| self.from_kinds.contains(t.as_str())));
            if !actor_ok && !node_ok {
                let allowed: Vec<&str> = self.from_kinds.iter().map(NodeKind::as_str).collect();
                return Err(format!(
                    "edge '{}' from '{src}' requires source kind in {allowed:?}",
                    self.kind
                ));
            }
        }
        if self.constrains_target() {
            let ok = match dst {
                Handle::Node(_) => {
                    !self.to_kinds.is_empty()
                        && dst_tags
                            .is_some_and(|ts| ts.iter().any(|t| self.to_kinds.contains(t.as_str())))
                }
                Handle::Human(_) | Handle::Agent(_) => {
                    self.target_actor_allowed(dst)
                        || (!self.to_kinds.is_empty()
                            && dst_tags.is_some_and(|ts| {
                                ts.iter().any(|t| self.to_kinds.contains(t.as_str()))
                            }))
                }
                Handle::Role(_) => self.target_actor_allowed(dst),
            };
            if !ok {
                let allowed: Vec<&str> = self.to_kinds.iter().map(NodeKind::as_str).collect();
                return Err(format!(
                    "edge '{}' to '{dst}' requires target kind in {allowed:?}",
                    self.kind
                ));
            }
        }
        Ok(())
    }
}

/// Declarative, domain-free registry of [`NodeSchema`]s and [`EdgeSchema`]s enforced in O(1)
/// inside `ProtectedWrites` with zero additional `store.commit.before` hooks.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct GraphSchemaRegistry {
    nodes: HashMap<NodeKind, CompiledNodeSchema>,
    edges: HashMap<EdgeKind, EdgeSchema>,
    /// When `true`, rejects writes of unregistered node/edge kinds (implies non-empty edge kinds).
    pub enforce_registered_schemas: bool,
    /// When `true` (or when `enforce_registered_schemas` is `true`), rejects untyped `PutEdge`
    /// (`kind: None` / `""`) and whitespace-padded edge kinds while keeping legacy reads/deletes
    /// working for idempotent migration via [`crate::backfill_typed_edges`].
    pub require_non_empty_edge_kinds: bool,
    /// Emergency rollback mode (`schema_mode = "warn"`): runs the full schema checks on commit and
    /// logs warnings instead of rejecting writes, while [`Store::validate_graph_against`] still
    /// reports every violation.
    pub warn_only: bool,
}

impl fmt::Debug for GraphSchemaRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GraphSchemaRegistry")
            .field("enforce_registered_schemas", &self.enforce_registered_schemas)
            .field("require_non_empty_edge_kinds", &self.require_non_empty_edge_kinds)
            .field("warn_only", &self.warn_only)
            .field("node_kinds", &self.node_schemas().iter().map(|s| &s.kind).collect::<Vec<_>>())
            .field("edge_kinds", &self.edge_schemas().iter().map(|s| &s.kind).collect::<Vec<_>>())
            .finish()
    }
}

#[derive(Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
struct GraphSchemaRegistryWire {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    enforce_registered_schemas: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    require_non_empty_edge_kinds: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    warn_only: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    nodes: Vec<NodeSchema>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    edges: Vec<EdgeSchema>,
}

impl Serialize for GraphSchemaRegistry {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let wire = GraphSchemaRegistryWire {
            enforce_registered_schemas: self.enforce_registered_schemas,
            require_non_empty_edge_kinds: self.require_non_empty_edge_kinds,
            warn_only: self.warn_only,
            nodes: self.node_schemas().into_iter().cloned().collect(),
            edges: self.edge_schemas().into_iter().cloned().collect(),
        };
        wire.serialize(s)
    }
}

impl<'de> Deserialize<'de> for GraphSchemaRegistry {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let wire = GraphSchemaRegistryWire::deserialize(d)?;
        let mut reg = Self {
            nodes: HashMap::with_capacity(wire.nodes.len()),
            edges: HashMap::with_capacity(wire.edges.len()),
            enforce_registered_schemas: wire.enforce_registered_schemas,
            require_non_empty_edge_kinds: wire.require_non_empty_edge_kinds,
            warn_only: wire.warn_only,
        };
        for ns in wire.nodes {
            reg.register_node(ns).map_err(serde::de::Error::custom)?;
        }
        for es in wire.edges {
            reg.register_edge(es).map_err(serde::de::Error::custom)?;
        }
        Ok(reg)
    }
}

impl JsonSchema for GraphSchemaRegistry {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("GraphSchemaRegistry")
    }

    fn json_schema(gen: &mut schemars::SchemaGenerator) -> schemars::Schema {
        GraphSchemaRegistryWire::json_schema(gen)
    }
}

impl GraphSchemaRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a registry with both `enforce_registered_schemas` and
    /// `require_non_empty_edge_kinds` enabled.
    pub fn strict() -> Self {
        Self {
            enforce_registered_schemas: true,
            require_non_empty_edge_kinds: true,
            ..Self::default()
        }
    }

    pub fn with_enforce_registered_schemas(mut self, enforce: bool) -> Self {
        self.enforce_registered_schemas = enforce;
        self
    }

    pub fn with_require_non_empty_edge_kinds(mut self, require: bool) -> Self {
        self.require_non_empty_edge_kinds = require;
        self
    }

    pub const fn requires_non_empty_edge_kinds(&self) -> bool {
        self.require_non_empty_edge_kinds || self.enforce_registered_schemas
    }

    pub fn is_inactive(&self) -> bool {
        !self.enforce_registered_schemas
            && !self.require_non_empty_edge_kinds
            && self.nodes.is_empty()
            && self.edges.is_empty()
    }

    /// Registers a [`NodeSchema`] (idempotent for identical schemas; rejects conflicting
    /// re-registration of the same [`NodeKind`]).
    pub fn register_node(&mut self, schema: NodeSchema) -> Result<(), String> {
        let compiled = CompiledNodeSchema::compile(schema)?;
        if let Some(existing) = self.nodes.get(&compiled.schema.kind) {
            if existing.schema != compiled.schema {
                return Err(format!(
                    "conflicting node schema registration for kind '{}'",
                    compiled.schema.kind
                ));
            }
            return Ok(());
        }
        self.nodes.insert(compiled.schema.kind.clone(), compiled);
        Ok(())
    }

    /// Registers an [`EdgeSchema`] (idempotent for identical schemas; rejects conflicting
    /// re-registration of the same [`EdgeKind`]).
    pub fn register_edge(&mut self, schema: EdgeSchema) -> Result<(), String> {
        if schema.from_actor_kinds.contains(&ActorHandleKind::Role) {
            return Err(format!(
                "edge schema '{}' cannot allow 'role' in from_actor_kinds",
                schema.kind
            ));
        }
        if let Some(existing) = self.edges.get(&schema.kind) {
            if existing != &schema {
                return Err(format!(
                    "conflicting edge schema registration for kind '{}'",
                    schema.kind
                ));
            }
            return Ok(());
        }
        self.edges.insert(schema.kind.clone(), schema);
        Ok(())
    }

    /// Registers `T::schema()` for a [`TypedNode`], verifying `T::KIND` matches `schema.kind`.
    pub fn register_typed_node<T: TypedNode>(&mut self) -> Result<(), String> {
        let kind = T::kind()?;
        let schema = T::schema();
        if schema.kind != kind {
            return Err(format!(
                "typed node KIND '{}' mismatches schema kind '{}'",
                kind, schema.kind
            ));
        }
        self.register_node(schema)
    }

    /// Registers `E::schema()` for a [`TypedEdge`], verifying `E::KIND` matches `schema.kind`.
    pub fn register_typed_edge<E: TypedEdge>(&mut self) -> Result<(), String> {
        let kind = E::kind()?;
        let schema = E::schema();
        if schema.kind != kind {
            return Err(format!(
                "typed edge KIND '{}' mismatches schema kind '{}'",
                kind, schema.kind
            ));
        }
        self.register_edge(schema)
    }

    /// Merges all schemas and monotonic strictness flags from `other` (all-or-nothing on conflict).
    pub fn extend(&mut self, other: Self) -> Result<(), String> {
        let mut next = self.clone();
        next.enforce_registered_schemas |= other.enforce_registered_schemas;
        next.require_non_empty_edge_kinds |= other.require_non_empty_edge_kinds;
        for (_, compiled) in other.nodes {
            next.register_node(compiled.schema)?;
        }
        for (_, edge) in other.edges {
            next.register_edge(edge)?;
        }
        *self = next;
        Ok(())
    }

    /// O(1) zero-allocation lookup of a registered [`NodeSchema`] by kind name.
    pub fn node_schema(&self, kind: &str) -> Option<&NodeSchema> {
        self.nodes.get(kind).map(|c| &c.schema)
    }

    /// O(1) zero-allocation lookup of a registered [`EdgeSchema`] by kind name.
    pub fn edge_schema(&self, kind: &str) -> Option<&EdgeSchema> {
        self.edges.get(kind)
    }

    pub fn node_schemas(&self) -> Vec<&NodeSchema> {
        let mut out: Vec<&NodeSchema> = self.nodes.values().map(|c| &c.schema).collect();
        out.sort_by(|a, b| a.kind.cmp(&b.kind));
        out
    }

    pub fn edge_schemas(&self) -> Vec<&EdgeSchema> {
        let mut out: Vec<&EdgeSchema> = self.edges.values().collect();
        out.sort_by(|a, b| a.kind.cmp(&b.kind));
        out
    }

    fn resolve_single_node_schema<'a>(
        &'a self,
        node_id: Option<&str>,
        tags: &[String],
    ) -> Result<Option<&'a CompiledNodeSchema>, String> {
        let mut matched: Option<&'a CompiledNodeSchema> = None;
        for tag in tags {
            if let Some(found) = self.nodes.get(tag.as_str()) {
                if let Some(prev) = matched {
                    return Err(format!(
                        "node{} cannot carry multiple registered node kinds ('{}', '{}')",
                        fmt_node_label(node_id),
                        prev.schema.kind,
                        found.schema.kind
                    ));
                }
                matched = Some(found);
            }
        }
        Ok(matched)
    }

    /// Returns the single registered [`NodeKind`] carried by `tags`, or `Err` if multiple
    /// conflicting registered kinds are attached.
    pub fn node_kind_of<'a>(&'a self, tags: &[String]) -> Result<Option<&'a NodeKind>, String> {
        Ok(self.resolve_single_node_schema(None, tags)?.map(|c| &c.schema.kind))
    }

    /// Pure O(1) node validation against registered [`NodeSchema`]s.
    pub fn validate_node(
        &self,
        node_id: Option<&str>,
        prev_tags: Option<&[String]>,
        tags: &[String],
        body: &Value,
    ) -> Result<(), String> {
        if self.nodes.is_empty() && !self.enforce_registered_schemas {
            return Ok(());
        }
        if let Some(prev) = prev_tags {
            match self.resolve_single_node_schema(node_id, prev) {
                Ok(Some(prev_compiled)) => {
                    let prev_k = prev_compiled.schema.kind.as_str();
                    if !tags.iter().any(|t| t == prev_k) {
                        return Err(format!(
                            "cannot remove registered node kind '{prev_k}' from node{}",
                            fmt_node_label(node_id)
                        ));
                    }
                }
                Ok(None) => {}
                // Allow legacy dual-kind rows to be repaired down to one of their existing
                // registered kinds (the `tags` match below enforces single-kind on the result).
                Err(_) => {
                    let kept_existing = prev
                        .iter()
                        .any(|t| self.nodes.contains_key(t.as_str()) && tags.iter().any(|nt| nt == t));
                    if !kept_existing {
                        return Err(format!(
                            "repairing multi-kind node{} must retain one of its existing registered node kinds",
                            fmt_node_label(node_id)
                        ));
                    }
                }
            }
        }
        match self.resolve_single_node_schema(node_id, tags)? {
            Some(compiled) => compiled.validate(node_id, tags, body),
            None if self.enforce_registered_schemas => Err(format!(
                "node{} must carry a registered node kind tag",
                fmt_node_label(node_id)
            )),
            None => Ok(()),
        }
    }

    /// Pure O(1) edge-kind validation returning the registered [`EdgeSchema`] when present.
    pub fn validate_put_edge_schema<'a>(
        &'a self,
        raw_kind: Option<&str>,
        canonical_kind: &str,
    ) -> Result<Option<&'a EdgeSchema>, String> {
        if canonical_kind.is_empty() {
            if self.requires_non_empty_edge_kinds() || raw_kind.is_some() {
                return Err("edge kind must not be empty".into());
            }
            return Ok(None);
        }
        if self.requires_non_empty_edge_kinds() {
            if let Some(raw) = raw_kind {
                validate_non_empty_edge_kind(raw)?;
            }
        }
        match self.edges.get(canonical_kind) {
            Some(schema) => Ok(Some(schema)),
            None if self.enforce_registered_schemas => {
                Err(format!("unregistered edge kind '{canonical_kind}'"))
            }
            None => Ok(None),
        }
    }
}

/// Optional registration contract for plugins declaring [`NodeSchema`]s and [`EdgeSchema`]s on a
/// [`GraphSchemaRegistry`] without installing extra `store.commit.before` hooks.
pub trait GraphSchemaProvider {
    fn register_graph_schemas(&self, registry: &mut GraphSchemaRegistry) -> Result<(), String>;
}

/// Lock-free-across-await handle storing an `Arc<GraphSchemaRegistry>` snapshot shared between
/// `ProtectedWrites` and `StoreHooks`.
#[derive(Debug)]
pub(crate) struct GraphSchemaHandle(Arc<RwLock<Arc<GraphSchemaRegistry>>>);

impl Default for GraphSchemaHandle {
    fn default() -> Self {
        Self::new(GraphSchemaRegistry::default())
    }
}

impl GraphSchemaHandle {
    pub(crate) fn new(reg: GraphSchemaRegistry) -> Self {
        Self(Arc::new(RwLock::new(Arc::new(reg))))
    }

    /// Clones the underlying `Arc` so mutations remain visible across `StoreHooks` and its
    /// installed `ProtectedWrites` pre-commit hook.
    pub(crate) fn share(&self) -> Self {
        Self(Arc::clone(&self.0))
    }

    /// Returns the current immutable `Arc<GraphSchemaRegistry>` snapshot in O(1).
    pub(crate) fn snapshot(&self) -> Arc<GraphSchemaRegistry> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub(crate) fn replace(&self, reg: GraphSchemaRegistry) {
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(reg);
    }

    pub(crate) fn try_mutate<R>(
        &self,
        f: impl FnOnce(&mut GraphSchemaRegistry) -> Result<R, String>,
    ) -> Result<R, String> {
        let mut guard = self.0.write().unwrap_or_else(|e| e.into_inner());
        let mut next = (**guard).clone();
        let out = f(&mut next)?;
        *guard = Arc::new(next);
        Ok(out)
    }

    pub(crate) fn mutate(&self, f: impl FnOnce(&mut GraphSchemaRegistry)) {
        let mut guard = self.0.write().unwrap_or_else(|e| e.into_inner());
        let mut next = (**guard).clone();
        f(&mut next);
        *guard = Arc::new(next);
    }

    pub fn has_node_kind(&self, kind: &str) -> bool {
        self.snapshot().node_schema(kind).is_some()
    }
}

/// Canonical tag namespace applied when a caller-supplied freeform topic tag collides with a
/// registered sibling [`NodeKind`] under single-kind strict [`GraphSchemaRegistry`] enforcement.
pub const TOPIC_TAG_PREFIX: &str = "topic:";

fn process_known_node_kinds() -> &'static RwLock<BTreeSet<String>> {
    static KNOWN: std::sync::OnceLock<RwLock<BTreeSet<String>>> = std::sync::OnceLock::new();
    KNOWN.get_or_init(|| RwLock::new(BTreeSet::new()))
}

/// Extends the process-wide set of registered application [`NodeKind`] tags so domain plugins
/// (including RPC clients whose local `Store` handle has no hook engine) can deterministically
/// namespace colliding freeform caller tags without coupling to sibling/overlay plugin crates.
pub fn register_known_node_kinds<I, S>(kinds: I)
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut guard = process_known_node_kinds().write().unwrap_or_else(|e| e.into_inner());
    for kind in kinds {
        let k = kind.as_ref().trim();
        if !k.is_empty() {
            guard.insert(k.to_string());
        }
    }
}

/// Returns `true` when `tag` was registered via [`register_known_node_kinds`].
pub fn is_known_node_kind_tag(tag: &str) -> bool {
    let guard = process_known_node_kinds().read().unwrap_or_else(|e| e.into_inner());
    guard.contains(tag)
}

/// If `tag` is a known sibling [`NodeKind`] distinct from `own_kind`, prefixes it with
/// [`TOPIC_TAG_PREFIX`] (`topic:<tag>`) so attaching it never violates single-kind strict mode.
pub fn namespace_sibling_kind_tag(tag: &str, own_kind: &str) -> String {
    if tag != own_kind && is_known_node_kind_tag(tag) {
        format!("{TOPIC_TAG_PREFIX}{tag}")
    } else {
        tag.to_string()
    }
}

impl Clone for GraphSchemaHandle {
    /// Independent value clone so mutating a cloned `ProtectedWrites` never aliases another store.
    fn clone(&self) -> Self {
        Self(Arc::new(RwLock::new(self.snapshot())))
    }
}

impl PartialEq for GraphSchemaHandle {
    fn eq(&self, other: &Self) -> bool {
        let (a, b) = (self.snapshot(), other.snapshot());
        Arc::ptr_eq(&a, &b) || *a == *b
    }
}

impl Eq for GraphSchemaHandle {}

impl Serialize for GraphSchemaHandle {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.snapshot().serialize(s)
    }
}

impl<'de> Deserialize<'de> for GraphSchemaHandle {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        GraphSchemaRegistry::deserialize(d).map(Self::new)
    }
}

/// Domain-agnostic contract for strongly typed graph nodes owned by external plugins.
pub trait TypedNode: Sized + Serialize + DeserializeOwned {
    const KIND: &'static str;

    fn kind() -> Result<NodeKind, String> {
        NodeKind::parse(Self::KIND)
    }

    fn schema() -> NodeSchema;

    /// Additional tags (such as `status:<state>`) projected onto `Node.tags` alongside `Self::KIND`.
    fn extra_tags(&self) -> Vec<String> {
        Vec::new()
    }

    fn to_body(&self) -> Result<Value, String> {
        let kind = Self::kind()?;
        let val = serde_json::to_value(self)
            .map_err(|e| format!("serialize typed node '{kind}': {e}"))?;
        if !val.is_object() {
            return Err(format!("typed node '{kind}' must serialize to a JSON object"));
        }
        Ok(val)
    }

    fn from_node(node: &Node) -> Result<Self, String> {
        let kind = Self::kind()?;
        if !node.has_tag(kind.as_str()) {
            return Err(format!(
                "node '{}' does not carry required kind tag '{kind}'",
                node.id
            ));
        }
        serde_json::from_value(node.body.clone())
            .map_err(|e| format!("deserialize typed node '{kind}' ('{}'): {e}", node.id))
    }
}

pub(crate) fn prepare_typed_node<T: TypedNode>(
    value: &T,
    extra_tags: &[String],
) -> Result<(Vec<String>, Value), String> {
    let kind = T::kind()?;
    let schema = T::schema();
    if schema.kind != kind {
        return Err(format!(
            "typed node KIND '{}' mismatches schema kind '{}'",
            kind, schema.kind
        ));
    }
    let body = value.to_body()?;
    let projected = value.extra_tags();
    let mut tags = Vec::with_capacity(1 + projected.len() + extra_tags.len());
    tags.push(String::from(kind));
    tags.extend(projected);
    tags.extend(extra_tags.iter().cloned());
    Ok((tags, body))
}

pub(crate) fn validated_typed_edge_kind<E: TypedEdge>() -> Result<EdgeKind, String> {
    let kind = E::kind()?;
    let schema = E::schema();
    if schema.kind != kind {
        return Err(format!(
            "typed edge KIND '{}' mismatches schema kind '{}'",
            kind, schema.kind
        ));
    }
    Ok(kind)
}

/// Hydrated [`TypedNode`] paired with its Store graph metadata (`id`, `kind`, `owner`, `tags`,
/// CAS `version`, `updated_at`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VersionedNode<T> {
    pub id: String,
    pub kind: NodeKind,
    pub owner: String,
    pub tags: Vec<String>,
    pub version: u64,
    pub updated_at: i64,
    pub data: T,
}

impl<T: TypedNode> VersionedNode<T> {
    pub fn from_node(node: Node) -> Result<Self, String> {
        let kind = T::kind()?;
        let data = T::from_node(&node)?;
        Ok(Self {
            id: node.id,
            kind,
            owner: node.owner,
            tags: node.tags,
            version: node.version,
            updated_at: node.updated_at,
            data,
        })
    }
}

/// Domain-agnostic contract for strongly typed directed graph edges owned by external plugins.
pub trait TypedEdge {
    const KIND: &'static str;

    fn kind() -> Result<EdgeKind, String> {
        EdgeKind::parse(Self::KIND)
    }

    fn schema() -> EdgeSchema;
}

/// Typed view of a stored [`Edge`] validated against `E::KIND` with a parsed [`Handle`] target.
pub struct TypedEdgeRecord<E: TypedEdge> {
    pub src: String,
    pub dst: Handle,
    pub kind: EdgeKind,
    pub created_at: i64,
    _marker: PhantomData<fn() -> E>,
}

impl<E: TypedEdge> TypedEdgeRecord<E> {
    pub fn try_from_edge(edge: Edge) -> Result<Self, String> {
        let expected = E::kind()?;
        if edge.kind != expected.as_str() {
            return Err(format!(
                "edge '{} -> {}' has kind '{}', expected '{expected}'",
                edge.src, edge.dst, edge.kind
            ));
        }
        let dst = Handle::parse(&edge.dst)?;
        Ok(Self {
            src: edge.src,
            dst,
            kind: expected,
            created_at: edge.created_at,
            _marker: PhantomData,
        })
    }

    pub fn to_edge(&self) -> Edge {
        Edge {
            src: self.src.clone(),
            dst: self.dst.as_str(),
            kind: self.kind.as_str().to_owned(),
            created_at: self.created_at,
        }
    }
}

impl<E: TypedEdge> fmt::Debug for TypedEdgeRecord<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TypedEdgeRecord")
            .field("src", &self.src)
            .field("dst", &self.dst)
            .field("kind", &self.kind)
            .field("created_at", &self.created_at)
            .finish()
    }
}

impl<E: TypedEdge> Clone for TypedEdgeRecord<E> {
    fn clone(&self) -> Self {
        Self { src: self.src.clone(), dst: self.dst.clone(), kind: self.kind.clone(), created_at: self.created_at, _marker: PhantomData }
    }
}
impl<E: TypedEdge> PartialEq for TypedEdgeRecord<E> {
    fn eq(&self, o: &Self) -> bool {
        (&self.src, &self.dst, &self.kind, self.created_at) == (&o.src, &o.dst, &o.kind, o.created_at)
    }
}
impl<E: TypedEdge> Eq for TypedEdgeRecord<E> {}
impl<E: TypedEdge> Serialize for TypedEdgeRecord<E> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> { self.to_edge().serialize(s) }
}

/// Caller-supplied, domain-free edge rewrite rule evaluated in order by
/// [`crate::backfill_typed_edges`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EdgeBackfillRule {
    /// Legacy edge kind to match (`""` matches untyped edges).
    pub from_kind: String,
    /// Optional source node-kind filter; empty matches any source.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub from_node_kinds: BTreeSet<NodeKind>,
    /// Optional target node-kind filter; empty (with empty `to_actor_kinds`) matches any target.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub to_node_kinds: BTreeSet<NodeKind>,
    /// Optional target actor-handle filter (`human` / `agent` / `role`).
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub to_actor_kinds: BTreeSet<ActorHandleKind>,
    /// Canonical non-empty replacement [`EdgeKind`].
    pub to_kind: EdgeKind,
}

impl EdgeBackfillRule {
    pub fn rename(from_kind: impl Into<String>, to_kind: EdgeKind) -> Self {
        Self {
            from_kind: from_kind.into(),
            from_node_kinds: BTreeSet::new(),
            to_node_kinds: BTreeSet::new(),
            to_actor_kinds: BTreeSet::new(),
            to_kind,
        }
    }

    pub fn when_from_kinds<I: IntoIterator<Item = NodeKind>>(mut self, kinds: I) -> Self {
        self.from_node_kinds.extend(kinds);
        self
    }

    pub fn when_to_kinds<I: IntoIterator<Item = NodeKind>>(mut self, kinds: I) -> Self {
        self.to_node_kinds.extend(kinds);
        self
    }

    pub fn when_to_actors<I: IntoIterator<Item = ActorHandleKind>>(mut self, actors: I) -> Self {
        self.to_actor_kinds.extend(actors);
        self
    }

    pub(crate) fn matches(
        &self,
        edge_kind: &str,
        src_tags: Option<&[String]>,
        dst: &Handle,
        dst_tags: Option<&[String]>,
    ) -> bool {
        if self.from_kind != edge_kind {
            return false;
        }
        if !self.from_node_kinds.is_empty()
            && !src_tags
                .is_some_and(|ts| ts.iter().any(|t| self.from_node_kinds.contains(t.as_str())))
        {
            return false;
        }
        if !self.to_node_kinds.is_empty() || !self.to_actor_kinds.is_empty() {
            let actor_ok = ActorHandleKind::from_handle(dst)
                .is_some_and(|ak| self.to_actor_kinds.contains(&ak));
            let node_ok = !self.to_node_kinds.is_empty()
                && dst_tags
                    .is_some_and(|ts| ts.iter().any(|t| self.to_node_kinds.contains(t.as_str())));
            if !actor_ok && !node_ok {
                return false;
            }
        }
        true
    }
}

/// Summary returned by [`crate::backfill_typed_edges`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EdgeBackfillReport {
    /// Total legacy edges inspected across the distinct `from_kind` values in `rules`.
    pub scanned: usize,
    /// Legacy edges atomically replaced with their canonical [`EdgeKind`].
    pub migrated: usize,
    /// Legacy edges removed without inserting a duplicate because `(src, dst, to_kind)` existed.
    pub deduplicated: usize,
    /// Legacy edges matching `from_kind` whose endpoints did not satisfy any rule filter.
    pub unmatched: usize,
    /// Count of newly inserted canonical edges grouped by destination [`EdgeKind`].
    pub per_kind: BTreeMap<EdgeKind, usize>,
}

/// Single node or edge violation produced by [`crate::Store::validate_graph_strict`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GraphValidationIssue {
    /// Subject identifier (`"<node_id>"` for nodes, `"<src> --<kind>--> <dst>"` for edges).
    pub subject: String,
    /// Human-readable validation failure from [`GraphSchemaRegistry`].
    pub message: String,
}

/// Full-store strict schema audit report returned by [`crate::Store::validate_graph_strict`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GraphValidationReport {
    pub nodes_scanned: usize,
    pub edges_scanned: usize,
    pub node_errors: Vec<GraphValidationIssue>,
    pub edge_errors: Vec<GraphValidationIssue>,
}

impl GraphValidationReport {
    pub fn is_clean(&self) -> bool {
        self.node_errors.is_empty() && self.edge_errors.is_empty()
    }

    pub fn error_count(&self) -> usize {
        self.node_errors.len() + self.edge_errors.len()
    }
}
