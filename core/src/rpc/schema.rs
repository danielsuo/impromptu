//! JSON Schema validation and `MethodSpec` contracts for `core::rpc`.

use super::{CancelParams, RPC_CANCEL_METHOD, RPC_METHODS_METHOD};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;

/// Generates a draft-07 JSON Schema value with inlined subschemas for `T`.
pub fn schema_for<T: JsonSchema>() -> Value {
    let mut s = schemars::generate::SchemaSettings::draft07();
    (s.meta_schema, s.inline_subschemas) = (None, true);
    s.into_generator().into_root_schema_for::<T>().to_value()
}

const MAX_SCHEMA_DEPTH: usize = 64;

/// Typed RPC method contract checked at registration and runtime.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MethodSpec {
    pub method: String,
    pub input_schema: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chunk_schema: Option<Value>,
}

impl MethodSpec {
    /// Builds a unary `rpc` method contract (`id` required, terminal `done: true` reply).
    pub fn rpc<In: JsonSchema, Out: JsonSchema>(method: impl Into<String>) -> Self {
        Self {
            method: method.into(),
            input_schema: schema_for::<In>(),
            output_schema: Some(schema_for::<Out>()),
            chunk_schema: None,
        }
    }

    /// Builds a streaming `rpc` method contract (`done: false` chunks followed by `done: true`).
    pub fn stream<In: JsonSchema, Chunk: JsonSchema, Out: JsonSchema>(
        method: impl Into<String>,
    ) -> Self {
        Self {
            method: method.into(),
            input_schema: schema_for::<In>(),
            output_schema: Some(schema_for::<Out>()),
            chunk_schema: Some(schema_for::<Chunk>()),
        }
    }

    /// Builds a fire-and-forget `notify` contract (`id` omitted, no response).
    pub fn notify<In: JsonSchema>(method: impl Into<String>) -> Self {
        Self {
            method: method.into(),
            input_schema: schema_for::<In>(),
            output_schema: None,
            chunk_schema: None,
        }
    }

    /// Returns `true` when this method is fire-and-forget (`output_schema.is_none()`).
    pub fn is_notify(&self) -> bool {
        self.output_schema.is_none()
    }

    /// Validates method name syntax, mode consistency, and embedded JSON Schemas.
    pub fn validate(&self) -> Result<(), String> {
        validate_method_name(&self.method)?;
        if self.output_schema.is_none() && self.chunk_schema.is_some() {
            return Err(format!(
                "method '{}': notify-only method (output_schema=None) cannot declare chunk_schema",
                self.method
            ));
        }
        validate_schema_definition(&self.input_schema)
            .map_err(|e| format!("method '{}' invalid input_schema: {e}", self.method))?;
        if let Some(out) = &self.output_schema {
            validate_schema_definition(out)
                .map_err(|e| format!("method '{}' invalid output_schema: {e}", self.method))?;
        }
        if let Some(chunk) = &self.chunk_schema {
            validate_schema_definition(chunk)
                .map_err(|e| format!("method '{}' invalid chunk_schema: {e}", self.method))?;
        }
        Ok(())
    }
}

/// Validates that an RPC method name is non-empty, `/`- or `.`-separated ASCII lowercase tokens
/// (e.g. `tools/list`, `model/complete`, `rpc/methods`, `event.handle`).
pub fn validate_method_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("RPC method name must not be empty".into());
    }
    if name.starts_with('/')
        || name.ends_with('/')
        || name.starts_with('.')
        || name.ends_with('.')
        || name.contains("//")
        || name.contains("..")
        || name.contains("/.")
        || name.contains("./")
    {
        return Err(format!("invalid RPC method name '{name}'"));
    }
    for seg in name.split(['/', '.']) {
        let mut chars = seg.chars();
        let Some(first) = chars.next() else {
            return Err(format!("invalid RPC method name '{name}'"));
        };
        if !first.is_ascii_lowercase() {
            return Err(format!(
                "RPC method segment '{seg}' in '{name}' must start with a-z"
            ));
        }
        if !chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-') {
            return Err(format!("invalid character in RPC method name '{name}'"));
        }
    }
    Ok(())
}

/// Validates that a JSON Schema definition is a boolean or object with resolvable `$ref` pointers
/// and recognized `type` keywords.
pub fn validate_schema_definition(schema: &Value) -> Result<(), String> {
    if !schema.is_object() && !schema.is_boolean() {
        return Err("JSON Schema root must be an object or boolean".into());
    }
    check_schema_node(schema, schema, 0)
}

fn check_schema_node(root: &Value, node: &Value, depth: usize) -> Result<(), String> {
    if depth > MAX_SCHEMA_DEPTH {
        return Err("JSON Schema exceeds maximum nesting depth".into());
    }
    match node {
        Value::Bool(_) => Ok(()),
        Value::Object(obj) => {
            if let Some(r) = obj.get("$ref") {
                let r_str = r.as_str().ok_or("$ref must be a string")?;
                let _ = resolve_ref(root, r_str)?;
            }
            if let Some(ty) = obj.get("type") {
                check_type_decl(ty)?;
            }
            for (k, v) in obj {
                if matches!(k.as_str(), "enum" | "const" | "default" | "examples" | "type") {
                    continue;
                }
                if matches!(k.as_str(), "properties" | "$defs" | "definitions") {
                    if let Some(map) = v.as_object() {
                        for sub in map.values() {
                            check_schema_node(root, sub, depth + 1)?;
                        }
                    }
                    continue;
                }
                if k == "items" || k == "prefixItems" {
                    if let Some(arr) = v.as_array() {
                        for sub in arr {
                            check_schema_node(root, sub, depth + 1)?;
                        }
                    } else {
                        check_schema_node(root, v, depth + 1)?;
                    }
                    continue;
                }
                check_schema_node(root, v, depth + 1)?;
            }
            Ok(())
        }
        Value::Array(arr) => {
            for item in arr {
                check_schema_node(root, item, depth + 1)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn check_type_decl(ty: &Value) -> Result<(), String> {
    match ty {
        Value::String(s) => check_known_type_name(s),
        Value::Array(arr) => {
            for v in arr {
                let s = v.as_str().ok_or("schema type array elements must be strings")?;
                check_known_type_name(s)?;
            }
            Ok(())
        }
        _ => Err("schema 'type' must be a string or array of strings".into()),
    }
}

fn check_known_type_name(ty: &str) -> Result<(), String> {
    match ty.to_ascii_uppercase().as_str() {
        "STRING" | "BOOLEAN" | "INTEGER" | "NUMBER" | "NULL" | "ARRAY" | "OBJECT" => Ok(()),
        _ => Err(format!("unknown JSON Schema type '{ty}'")),
    }
}

fn resolve_ref<'a>(root: &'a Value, ptr: &str) -> Result<&'a Value, String> {
    let Some(rest) = ptr.strip_prefix('#') else {
        return Err(format!("unsupported external $ref '{ptr}' (only local '#' refs allowed)"));
    };
    if rest.is_empty() {
        return Ok(root);
    }
    let Some(path) = rest.strip_prefix('/') else {
        return Err(format!("invalid JSON Pointer $ref '{ptr}'"));
    };
    let mut cur = root;
    for raw_seg in path.split('/') {
        let seg = raw_seg.replace("~1", "/").replace("~0", "~");
        cur = cur
            .get(&seg)
            .ok_or_else(|| format!("unresolved $ref '{ptr}' (missing segment '{seg}')"))?;
    }
    Ok(cur)
}

type RefVisitSet = BTreeSet<(String, usize)>;

/// Validates a JSON value against a JSON Schema (supporting `type`, `enum`, `const`, `items`,
/// `prefixItems`, `minItems`, `maxItems`, `properties`, `required`, `additionalProperties`,
/// `$defs`/`$ref`, `anyOf`/`oneOf`/`allOf`, and numeric bounds).
pub fn validate_json_schema(schema: &Value, val: &Value) -> Result<(), String> {
    let mut seen_refs = RefVisitSet::new();
    validate_node(schema, schema, val, 0, &mut seen_refs)
}

fn validate_node(
    root: &Value,
    schema: &Value,
    val: &Value,
    depth: usize,
    seen_refs: &mut RefVisitSet,
) -> Result<(), String> {
    if depth > MAX_SCHEMA_DEPTH {
        return Err("schema validation exceeded maximum recursion depth".into());
    }
    if let Some(b) = schema.as_bool() {
        return b.then_some(()).ok_or_else(|| format!("value {val} disallowed by false schema"));
    }
    let Some(obj) = schema.as_object() else {
        return Ok(());
    };
    if let Some(r) = obj.get("$ref").and_then(Value::as_str) {
        let target = resolve_ref(root, r)?;
        let key = (r.to_string(), val as *const Value as usize);
        if !seen_refs.insert(key.clone()) {
            return Err(format!("cyclic $ref '{r}' made no progress"));
        }
        let res = validate_node(root, target, val, depth + 1, seen_refs);
        seen_refs.remove(&key);
        res?;
    }
    validate_combinators(root, obj, val, depth, seen_refs)?;
    if let Some(c) = obj.get("const").filter(|c| *c != val) {
        return Err(format!("expected const {c}, got {val}"));
    }
    if let Some(a) = obj.get("enum").and_then(Value::as_array).filter(|a| !a.contains(val)) {
        return Err(format!("value {val} is not one of allowed enum variants {a:?}"));
    }
    validate_type_field(obj.get("type"), val)?;
    validate_numeric_bounds(obj, val)?;
    if val.is_array() {
        validate_array(root, obj, val, depth, seen_refs)?;
    }
    if val.is_object() {
        validate_object(root, obj, val, depth, seen_refs)?;
    }
    Ok(())
}

fn validate_combinators(
    root: &Value,
    obj: &serde_json::Map<String, Value>,
    val: &Value,
    depth: usize,
    seen_refs: &mut RefVisitSet,
) -> Result<(), String> {
    if let Some(arr) = obj.get("allOf").and_then(Value::as_array) {
        for (i, sub) in arr.iter().enumerate() {
            validate_node(root, sub, val, depth + 1, seen_refs)
                .map_err(|e| format!("allOf[{i}]: {e}"))?;
        }
    }
    if let Some(arr) = obj.get("anyOf").and_then(Value::as_array) {
        if !arr.iter().any(|sub| validate_node(root, sub, val, depth + 1, seen_refs).is_ok()) {
            return Err(format!("value {val} matched none of anyOf variants"));
        }
    }
    if let Some(arr) = obj.get("oneOf").and_then(Value::as_array) {
        let matches = arr
            .iter()
            .filter(|sub| validate_node(root, sub, val, depth + 1, seen_refs).is_ok())
            .count();
        if matches != 1 {
            return Err(format!("value {val} matched {matches} of oneOf variants (expected 1)"));
        }
    }
    Ok(())
}

fn matches_type_name(ty: &str, val: &Value) -> Result<bool, String> {
    match ty.to_ascii_uppercase().as_str() {
        "STRING" => Ok(val.is_string()),
        "BOOLEAN" => Ok(val.is_boolean()),
        "INTEGER" => Ok(val.as_i64().is_some() || val.as_u64().is_some()),
        "NUMBER" => Ok(val.is_number()),
        "NULL" => Ok(val.is_null()),
        "ARRAY" => Ok(val.is_array()),
        "OBJECT" => Ok(val.is_object()),
        _ => Err(format!("unknown JSON Schema type '{ty}'")),
    }
}

fn validate_type_field(ty: Option<&Value>, val: &Value) -> Result<(), String> {
    match ty {
        None => Ok(()),
        Some(Value::String(s)) => {
            if matches_type_name(s, val)? {
                Ok(())
            } else {
                Err(format!("expected {}, got {val}", s.to_ascii_uppercase()))
            }
        }
        Some(Value::Array(arr)) => {
            let mut names = Vec::with_capacity(arr.len());
            for item in arr {
                let name = item.as_str().ok_or("schema type array elements must be strings")?;
                check_known_type_name(name)?;
                names.push(name);
            }
            if names.is_empty() {
                return Ok(());
            }
            for n in &names {
                if matches_type_name(n, val)? {
                    return Ok(());
                }
            }
            Err(format!("expected one of {names:?}, got {val}"))
        }
        Some(_) => Err("schema 'type' must be a string or array of strings".into()),
    }
}

fn validate_numeric_bounds(
    obj: &serde_json::Map<String, Value>,
    val: &Value,
) -> Result<(), String> {
    let Some(n) = val.as_f64() else {
        return Ok(());
    };
    if let Some(min) = obj.get("minimum").and_then(Value::as_f64) {
        if n < min {
            return Err(format!("value {n} is less than minimum {min}"));
        }
    }
    if let Some(ex_min) = obj.get("exclusiveMinimum").and_then(Value::as_f64) {
        if n <= ex_min {
            return Err(format!("value {n} must be > exclusiveMinimum {ex_min}"));
        }
    }
    if let Some(max) = obj.get("maximum").and_then(Value::as_f64) {
        if n > max {
            return Err(format!("value {n} exceeds maximum {max}"));
        }
    }
    if let Some(ex_max) = obj.get("exclusiveMaximum").and_then(Value::as_f64) {
        if n >= ex_max {
            return Err(format!("value {n} must be < exclusiveMaximum {ex_max}"));
        }
    }
    Ok(())
}

fn validate_array(
    root: &Value,
    obj: &serde_json::Map<String, Value>,
    val: &Value,
    depth: usize,
    seen_refs: &mut RefVisitSet,
) -> Result<(), String> {
    let Some(arr) = val.as_array() else {
        return Ok(());
    };
    if let Some(min) = obj.get("minItems").and_then(Value::as_u64) {
        if (arr.len() as u64) < min {
            return Err(format!("array length {} is less than minItems {min}", arr.len()));
        }
    }
    if let Some(max) = obj.get("maxItems").and_then(Value::as_u64) {
        if (arr.len() as u64) > max {
            return Err(format!("array length {} exceeds maxItems {max}", arr.len()));
        }
    }
    let mut prefix_len = 0usize;
    if let Some(prefix) = obj.get("prefixItems").and_then(Value::as_array) {
        prefix_len = prefix.len();
        for (i, sub) in prefix.iter().enumerate() {
            if let Some(item) = arr.get(i) {
                validate_node(root, sub, item, depth + 1, seen_refs)
                    .map_err(|e| format!("at index [{i}]: {e}"))?;
            }
        }
    }
    match obj.get("items") {
        Some(Value::Array(tuple_schemas)) => {
            for (offset, sub) in tuple_schemas.iter().enumerate() {
                let i = prefix_len + offset;
                if let Some(item) = arr.get(i) {
                    validate_node(root, sub, item, depth + 1, seen_refs)
                        .map_err(|e| format!("at index [{i}]: {e}"))?;
                }
            }
        }
        Some(items_schema) => {
            for (i, item) in arr.iter().enumerate().skip(prefix_len) {
                validate_node(root, items_schema, item, depth + 1, seen_refs)
                    .map_err(|e| format!("at index [{i}]: {e}"))?;
            }
        }
        None => {}
    }
    Ok(())
}

fn validate_object(
    root: &Value,
    obj_schema: &serde_json::Map<String, Value>,
    val: &Value,
    depth: usize,
    seen_refs: &mut RefVisitSet,
) -> Result<(), String> {
    let Some(obj) = val.as_object() else {
        return Ok(());
    };
    if let Some(req) = obj_schema.get("required").and_then(Value::as_array) {
        if let Some(missing) = req.iter().filter_map(Value::as_str).find(|r| !obj.contains_key(*r))
        {
            return Err(format!("missing required field '{missing}'"));
        }
    }
    let props = obj_schema.get("properties").and_then(Value::as_object);
    if let Some(props_map) = props {
        for (k, sub) in props_map {
            if let Some(v) = obj.get(k) {
                validate_node(root, sub, v, depth + 1, seen_refs)
                    .map_err(|e| format!("field '{k}': {e}"))?;
            }
        }
    }
    if let Some(addl) = obj_schema.get("additionalProperties") {
        for (k, v) in obj {
            if props.is_some_and(|p| p.contains_key(k)) {
                continue;
            }
            match addl {
                Value::Bool(false) => {
                    return Err(format!("unknown field '{k}' (additionalProperties=false)"));
                }
                Value::Bool(true) => {}
                sub if sub.is_object() => {
                    validate_node(root, sub, v, depth + 1, seen_refs)
                        .map_err(|e| format!("additional field '{k}': {e}"))?;
                }
                _ => {}
            }
        }
    }
    Ok(())
}

/// Returns a minimal empty-object schema `{}` for untyped JSON values.
pub fn any_value_schema() -> Value {
    json!({})
}

/// Direction of JSON Schema compatibility checking (contravariant input vs covariant output).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchemaDir {
    Input,
    Output,
}

fn str_list(v: Option<&Value>) -> Vec<&str> {
    match v {
        Some(Value::String(s)) => vec![s.as_str()],
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    }
}

fn schema_branches(v: &Value) -> Option<&Vec<Value>> {
    v.get("anyOf").or_else(|| v.get("oneOf")).and_then(Value::as_array)
}

/// Verifies backwards-compatible JSON Schema evolution between `base` and `cur` in direction `dir`.
pub fn check_schema_compatible(
    path: &str,
    base: &Value,
    cur: &Value,
    dir: SchemaDir,
) -> Result<(), String> {
    if base == cur {
        return Ok(());
    }
    if base.is_boolean() || cur.is_boolean() {
        return Err(format!("{path}: boolean schema changed from {base} to {cur}"));
    }
    if let (Some(bv), Some(cv)) = (schema_branches(base), schema_branches(cur)) {
        let (need, pool, label) =
            if dir == SchemaDir::Input { (bv, cv, "input") } else { (cv, bv, "output") };
        for (i, want) in need.iter().enumerate() {
            let p = format!("{path}[{i}]");
            if !pool.iter().any(|cand| {
                let (b, c) = if dir == SchemaDir::Input { (want, cand) } else { (cand, want) };
                check_schema_compatible(&p, b, c, dir).is_ok()
            }) {
                return Err(format!("{path}: incompatible {label} union variant [{i}]"));
            }
        }
        return Ok(());
    }
    if schema_branches(base).is_some() != schema_branches(cur).is_some() {
        return Err(format!("{path}: union structure changed incompatibly"));
    }
    let (bt, ct) = (str_list(base.get("type")), str_list(cur.get("type")));
    if bt.is_empty() != ct.is_empty() {
        return Err(format!("{path}: schema type presence changed"));
    }
    if !bt.is_empty() {
        let (sub, sup, lbl) =
            if dir == SchemaDir::Input { (&bt, &ct, "input") } else { (&ct, &bt, "output") };
        if let Some(bad) = sub.iter().find(|t| !sup.contains(t)) {
            return Err(format!("{path}: {lbl} type '{bad}' incompatible ({bt:?} -> {ct:?})"));
        }
    }
    if base.get("const") != cur.get("const") || base.get("format") != cur.get("format") {
        return Err(format!("{path}: const/format changed"));
    }
    if let (Some(be), Some(ce)) =
        (base.get("enum").and_then(Value::as_array), cur.get("enum").and_then(Value::as_array))
    {
        let (sub, sup, lbl) =
            if dir == SchemaDir::Input { (be, ce, "input") } else { (ce, be, "output") };
        if let Some(bad) = sub.iter().find(|v| !sup.contains(v)) {
            return Err(format!("{path}: {lbl} enum variant {bad} incompatible"));
        }
    }
    let (br, cr) = (str_list(base.get("required")), str_list(cur.get("required")));
    let (sub, sup, lbl) = if dir == SchemaDir::Input {
        (&cr, &br, "new required input")
    } else {
        (&br, &cr, "dropped required output")
    };
    if let Some(bad) = sub.iter().find(|r| !sup.contains(r)) {
        return Err(format!("{path}: {lbl} field '{bad}'"));
    }
    if let Some(bp) = base.get("properties").and_then(Value::as_object) {
        let cp = cur
            .get("properties")
            .and_then(Value::as_object)
            .ok_or_else(|| format!("{path}: properties removed"))?;
        for (k, bv) in bp {
            let cv = cp.get(k).ok_or_else(|| format!("{path}: property '{k}' removed"))?;
            check_schema_compatible(&format!("{path}.{k}"), bv, cv, dir)?;
        }
    }
    if let (Some(bi), Some(ci)) = (base.get("items"), cur.get("items")) {
        check_schema_compatible(&format!("{path}[]"), bi, ci, dir)?;
    }
    if let (Some(ba), Some(ca)) = (base.get("additionalProperties"), cur.get("additionalProperties"))
    {
        if ba.is_object() && ca.is_object() {
            check_schema_compatible(&format!("{path}.*"), ba, ca, dir)?;
        } else if ba != ca {
            return Err(format!("{path}: additionalProperties changed from {ba} to {ca}"));
        }
    }
    Ok(())
}

/// Checks whether an optional `actual` output/chunk schema satisfies `expected`.
pub fn schema_matches_contract(
    expected: &Option<Value>,
    actual: &Option<Value>,
    any_val_schema: &Value,
    dir: SchemaDir,
) -> bool {
    match (expected, actual) {
        (None, None) => true,
        (Some(exp), Some(act)) => {
            exp == act
                || exp == any_val_schema
                || check_schema_compatible("contract", act, exp, dir).is_ok()
        }
        _ => false,
    }
}

/// Looks up a [`MethodSpec`] by method name inside `catalog`.
pub fn find_contract_method<'a>(catalog: &'a [MethodSpec], method: &str) -> Option<&'a MethodSpec> {
    catalog.iter().find(|m| m.method == method)
}

/// Returns the LLM-free built-in `core::rpc` contract methods (`rpc/methods`, `rpc/cancel`).
pub fn core_contract_methods() -> Vec<MethodSpec> {
    vec![
        MethodSpec::rpc::<(), Vec<MethodSpec>>(RPC_METHODS_METHOD),
        MethodSpec::notify::<CancelParams>(RPC_CANCEL_METHOD),
    ]
}

/// Looks up an LLM-free built-in `core::rpc` [`MethodSpec`] by method name.
pub fn contract_method_spec(method: &str) -> Option<MethodSpec> {
    core_contract_methods().into_iter().find(|m| m.method == method)
}

/// Validates live `MethodSpec` entries advertised in a plugin handshake against `contracts`,
/// requiring lifecycle methods in `required_methods`.
pub fn validate_hello_methods_against(
    plugin: &str,
    methods: &[MethodSpec],
    contracts: &[MethodSpec],
    required_methods: &[&str],
) -> Result<(), String> {
    if methods.is_empty() {
        return Ok(());
    }
    let any_val_schema = schema_for::<Value>();
    let mut seen = BTreeSet::new();
    for spec in methods {
        spec.validate()
            .map_err(|e| format!("plugin '{plugin}': invalid HelloReply MethodSpec: {e}"))?;
        if !seen.insert(spec.method.as_str()) {
            return Err(format!(
                "plugin '{plugin}': duplicate method '{}' in HelloReply.methods",
                spec.method
            ));
        }
        if let Some(expected) = find_contract_method(contracts, &spec.method) {
            if spec.is_notify() != expected.is_notify() {
                return Err(format!(
                    "plugin '{plugin}': method '{}' notify/rpc mode mismatch with core::rpc contract",
                    spec.method
                ));
            }
            if spec.chunk_schema.is_some() != expected.chunk_schema.is_some() {
                return Err(format!(
                    "plugin '{plugin}': method '{}' streaming chunk_schema mismatch with core::rpc contract",
                    spec.method
                ));
            }
            let in_ok = expected.input_schema == spec.input_schema
                || expected.input_schema == any_val_schema
                || check_schema_compatible(
                    "input",
                    &spec.input_schema,
                    &expected.input_schema,
                    SchemaDir::Input,
                )
                .is_ok();
            let out_ok = schema_matches_contract(
                &expected.output_schema,
                &spec.output_schema,
                &any_val_schema,
                SchemaDir::Output,
            );
            let chunk_ok = schema_matches_contract(
                &expected.chunk_schema,
                &spec.chunk_schema,
                &any_val_schema,
                SchemaDir::Output,
            );
            if !in_ok || !out_ok || !chunk_ok {
                return Err(format!(
                    "plugin '{plugin}': method '{}' schema drift vs core::rpc contract",
                    spec.method
                ));
            }
        }
    }
    for req in required_methods {
        if !seen.contains(req) {
            return Err(format!(
                "plugin '{plugin}': HelloReply.methods missing lifecycle method '{req}'"
            ));
        }
    }
    Ok(())
}
