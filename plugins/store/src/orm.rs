//! Minimal unopinionated ORM primitives: schemas, typed values, queries, and [`StoreRecord`].

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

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
