//! Deterministic pure-Rust JSON Schema -> TypeScript `.d.ts` codegen (`imp pkg codegen`,
//! `specs/packages.md` §4.2, `INV-PKG-15`, `T-PKG-12`). Zero npm deps, zero runtime JS.

use super::verify::read_slot_submanifest_raw;
use crate::runtime::write_file_atomic;
use impromptu_core::pkg::{
    has_proto_key, is_proto_segment, sha256_hex_bytes, CapabilityRef, CapabilityRefKind,
    PackageManifest, PkgError, PkgErrorCode,
};
use impromptu_core::plugin::PluginManifest;
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

pub const MAX_SCHEMA_BYTES: usize = 12 * 1024;
pub const MAX_SCHEMA_DEPTH: usize = 16;
pub const MAX_EVAL_STEPS: usize = 4_096;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CodegenReport {
    pub package: String,
    pub out_path: PathBuf,
    pub source_sha256: String,
    pub schemas_processed: usize,
    pub tools_processed: usize,
    pub protocols_processed: usize,
    pub unchanged: bool,
    pub bytes: usize,
}

#[derive(Debug, Clone)]
pub struct CodegenOutput {
    pub dts: String,
    pub source_sha256: String,
    pub schemas_processed: usize,
    pub tools_processed: usize,
    pub protocols_processed: usize,
}

const SUPPORTED_KEYS: &[&str] = &[
    "$schema",
    "$id",
    "title",
    "description",
    "default",
    "examples",
    "$comment",
    "deprecated",
    "readOnly",
    "writeOnly",
    "type",
    "properties",
    "required",
    "additionalProperties",
    "items",
    "prefixItems",
    "minItems",
    "maxItems",
    "minimum",
    "maximum",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "const",
    "enum",
    "$defs",
    "definitions",
    "$ref",
    "anyOf",
    "oneOf",
    "allOf",
];

/// Canonicalizes JSON values by sorting all object keys lexicographically so shuffled input keys
/// produce byte-identical hashes and `.d.ts` output.
pub fn canonicalize_json(val: &Value) -> Value {
    match val {
        Value::Object(map) => {
            let mut sorted: BTreeMap<String, Value> = BTreeMap::new();
            for (k, v) in map {
                sorted.insert(k.clone(), canonicalize_json(v));
            }
            let mut out = serde_json::Map::with_capacity(sorted.len());
            for (k, v) in sorted {
                out.insert(k, v);
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(canonicalize_json).collect()),
        other => other.clone(),
    }
}

/// Decodes a local RFC 6901 JSON Pointer (`#/$defs/Foo`) into unescaped segments.
fn parse_local_json_pointer(raw_ref: &str) -> Result<Vec<String>, PkgError> {
    if raw_ref == "#" {
        return Ok(Vec::new());
    }
    let Some(rest) = raw_ref.strip_prefix("#/") else {
        return Err(PkgError::at(
            PkgErrorCode::SchemaInvalid,
            "$ref",
            format!("external or non-pointer $ref '{raw_ref}' is forbidden (only local #/... allowed)"),
        ));
    };
    let mut segs = Vec::new();
    for raw_seg in rest.split('/') {
        let mut decoded = String::with_capacity(raw_seg.len());
        let mut chars = raw_seg.chars();
        while let Some(c) = chars.next() {
            if c == '~' {
                match chars.next() {
                    Some('0') => decoded.push('~'),
                    Some('1') => decoded.push('/'),
                    _ => {
                        return Err(PkgError::at(
                            PkgErrorCode::SchemaInvalid,
                            "$ref",
                            format!("invalid RFC 6901 escape in $ref '{raw_ref}'"),
                        ));
                    }
                }
            } else {
                decoded.push(c);
            }
        }
        if is_proto_segment(&decoded) {
            return Err(PkgError::at(
                PkgErrorCode::SchemaInvalid,
                "$ref",
                format!("prototype segment '{decoded}' forbidden in $ref"),
            ));
        }
        segs.push(decoded);
    }
    Ok(segs)
}

fn resolve_local_pointer<'a>(root: &'a Value, raw_ref: &str) -> Result<&'a Value, PkgError> {
    let segs = parse_local_json_pointer(raw_ref)?;
    let mut cur = root;
    for seg in segs {
        cur = match cur {
            Value::Object(map) => map.get(&seg),
            Value::Array(arr) => seg.parse::<usize>().ok().and_then(|i| arr.get(i)),
            _ => None,
        }
        .ok_or_else(|| {
            PkgError::at(
                PkgErrorCode::SchemaInvalid,
                "$ref",
                format!("unresolvable local $ref '{raw_ref}'"),
            )
        })?;
    }
    Ok(cur)
}

struct EmitCtx<'a> {
    root: &'a Value,
    prefix: &'a str,
    steps: usize,
    ref_stack: Vec<String>,
    uses_json_value: bool,
    emitted_defs: BTreeMap<String, String>,
    def_origins: BTreeMap<String, String>,
    resolving_defs: BTreeSet<String>,
}

impl<'a> EmitCtx<'a> {
    fn new(root: &'a Value, prefix: &'a str) -> Self {
        Self {
            root,
            prefix,
            steps: 0,
            ref_stack: Vec::new(),
            uses_json_value: false,
            emitted_defs: BTreeMap::new(),
            def_origins: BTreeMap::new(),
            resolving_defs: BTreeSet::new(),
        }
    }

    fn register_def_origin(&mut self, ts_name: &str, raw_key: &str, path: &str) -> Result<(), PkgError> {
        if let Some(prev) = self.def_origins.get(ts_name) {
            if prev != raw_key {
                return Err(PkgError::at(
                    PkgErrorCode::SchemaInvalid,
                    path,
                    format!(
                        "TypeScript identifier collision '{ts_name}' between schema defs '{prev}' and '{raw_key}'"
                    ),
                ));
            }
        } else {
            self.def_origins.insert(ts_name.to_string(), raw_key.to_string());
        }
        Ok(())
    }

    fn tick(&mut self, depth: usize, path: &str) -> Result<(), PkgError> {
        self.steps += 1;
        if self.steps > MAX_EVAL_STEPS {
            return Err(PkgError::at(
                PkgErrorCode::SchemaInvalid,
                path,
                format!("schema evaluation exceeds MAX_EVAL_STEPS ({MAX_EVAL_STEPS})"),
            ));
        }
        if depth > MAX_SCHEMA_DEPTH {
            return Err(PkgError::at(
                PkgErrorCode::SchemaInvalid,
                path,
                format!("schema nesting depth {depth} exceeds MAX_SCHEMA_DEPTH ({MAX_SCHEMA_DEPTH})"),
            ));
        }
        Ok(())
    }

    fn validate_and_emit_type(&mut self, node: &Value, depth: usize, path: &str) -> Result<String, PkgError> {
        self.tick(depth, path)?;
        match node {
            Value::Bool(true) => {
                self.uses_json_value = true;
                Ok("JsonValue".to_string())
            }
            Value::Bool(false) => Ok("never".to_string()),
            Value::Object(obj) => {
                for key in obj.keys() {
                    if is_proto_segment(key) {
                        return Err(PkgError::at(
                            PkgErrorCode::SchemaInvalid,
                            path,
                            format!("forbidden prototype key '{key}' in schema"),
                        ));
                    }
                    if !SUPPORTED_KEYS.contains(&key.as_str()) {
                        return Err(PkgError::at(
                            PkgErrorCode::SchemaInvalid,
                            format!("{path}.{key}"),
                            format!("unsupported JSON Schema keyword '{key}'"),
                        ));
                    }
                }

                let mut constraints: Vec<String> = Vec::new();

                // Local $ref resolution (with cycle check + step cap + RFC 6901 unescaping).
                if let Some(ref_val) = obj.get("$ref") {
                    let ref_str = ref_val.as_str().ok_or_else(|| {
                        PkgError::at(PkgErrorCode::SchemaInvalid, format!("{path}.$ref"), "$ref must be a string")
                    })?;
                    if self.ref_stack.iter().any(|r| r == ref_str) {
                        return Err(PkgError::at(
                            PkgErrorCode::SchemaInvalid,
                            format!("{path}.$ref"),
                            format!("cyclic $ref detected: {} -> {ref_str}", self.ref_stack.join(" -> ")),
                        ));
                    }
                    let target = resolve_local_pointer(self.root, ref_str)?;
                    self.ref_stack.push(ref_str.to_string());
                    let resolved_ts = self.validate_and_emit_type(target, depth + 1, ref_str)?;
                    self.ref_stack.pop();

                    // If referencing a top-level $defs/<Name> or definitions/<Name>, emit named alias.
                    let segs = parse_local_json_pointer(ref_str)?;
                    let ref_ts = if segs.len() == 2 && matches!(segs[0].as_str(), "$defs" | "definitions") {
                        let def_key = &segs[1];
                        let ts_name = format!("{}{}", self.prefix, to_pascal_ident(def_key));
                        self.register_def_origin(&ts_name, def_key, &format!("{path}.$ref"))?;
                        if !self.emitted_defs.contains_key(&ts_name)
                            && !self.resolving_defs.contains(&ts_name)
                        {
                            self.resolving_defs.insert(ts_name.clone());
                            self.emitted_defs.insert(ts_name.clone(), resolved_ts);
                            self.resolving_defs.remove(&ts_name);
                        }
                        ts_name
                    } else {
                        resolved_ts
                    };
                    constraints.push(ref_ts);
                }

                if let Some(c_val) = obj.get("const") {
                    if has_proto_key(c_val, 0) {
                        return Err(PkgError::at(
                            PkgErrorCode::SchemaInvalid,
                            format!("{path}.const"),
                            "const contains prototype key",
                        ));
                    }
                    constraints.push(json_literal_ts(c_val));
                }

                if let Some(e_val) = obj.get("enum") {
                    let arr = e_val.as_array().ok_or_else(|| {
                        PkgError::at(PkgErrorCode::SchemaInvalid, format!("{path}.enum"), "enum must be an array")
                    })?;
                    if arr.is_empty() {
                        constraints.push("never".to_string());
                    } else {
                        let mut lits = BTreeSet::new();
                        for item in arr {
                            if has_proto_key(item, 0) {
                                return Err(PkgError::at(
                                    PkgErrorCode::SchemaInvalid,
                                    format!("{path}.enum"),
                                    "enum entry contains prototype key",
                                ));
                            }
                            lits.insert(json_literal_ts(item));
                        }
                        constraints.push(format!("({})", lits.into_iter().collect::<Vec<_>>().join(" | ")));
                    }
                }

                if let Some(any_val) = obj.get("anyOf") {
                    constraints.push(self.emit_combinator(any_val, " | ", depth, &format!("{path}.anyOf"))?);
                }
                if let Some(one_val) = obj.get("oneOf") {
                    constraints.push(self.emit_combinator(one_val, " | ", depth, &format!("{path}.oneOf"))?);
                }
                if let Some(all_val) = obj.get("allOf") {
                    constraints.push(self.emit_combinator(all_val, " & ", depth, &format!("{path}.allOf"))?);
                }

                if let Some(ty_val) = obj.get("type") {
                    match ty_val {
                        Value::String(s) => constraints.push(self.emit_typed_schema(s, obj, depth, path)?),
                        Value::Array(arr) => {
                            if arr.is_empty() {
                                return Err(PkgError::at(
                                    PkgErrorCode::SchemaInvalid,
                                    format!("{path}.type"),
                                    "type array must not be empty",
                                ));
                            }
                            let mut parts = BTreeSet::new();
                            for item in arr {
                                let s = item.as_str().ok_or_else(|| {
                                    PkgError::at(
                                        PkgErrorCode::SchemaInvalid,
                                        format!("{path}.type"),
                                        "type array elements must be strings",
                                    )
                                })?;
                                parts.insert(self.emit_typed_schema(s, obj, depth, path)?);
                            }
                            constraints.push(parts.into_iter().collect::<Vec<_>>().join(" | "));
                        }
                        _ => {
                            return Err(PkgError::at(
                                PkgErrorCode::SchemaInvalid,
                                format!("{path}.type"),
                                "type must be a string or array of strings",
                            ));
                        }
                    }
                } else if obj.contains_key("properties") || obj.contains_key("additionalProperties") {
                    constraints.push(self.emit_object_schema(obj, depth, path)?);
                } else if obj.contains_key("items") || obj.contains_key("prefixItems") {
                    constraints.push(self.emit_array_schema(obj, depth, path)?);
                }

                if constraints.is_empty() {
                    // Empty schema `{}` -> `JsonValue`
                    self.uses_json_value = true;
                    Ok("JsonValue".to_string())
                } else if constraints.len() == 1 {
                    Ok(constraints.into_iter().next().unwrap())
                } else {
                    Ok(constraints.join(" & "))
                }
            }
            _ => Err(PkgError::at(
                PkgErrorCode::SchemaInvalid,
                path,
                "JSON Schema node must be a boolean or object",
            )),
        }
    }

    fn emit_combinator(
        &mut self,
        val: &Value,
        sep: &str,
        depth: usize,
        path: &str,
    ) -> Result<String, PkgError> {
        let arr = val.as_array().ok_or_else(|| {
            PkgError::at(PkgErrorCode::SchemaInvalid, path, "combinator must be an array")
        })?;
        if arr.is_empty() {
            return Err(PkgError::at(
                PkgErrorCode::SchemaInvalid,
                path,
                "combinator array must not be empty",
            ));
        }
        let mut parts = Vec::with_capacity(arr.len());
        for (i, sub) in arr.iter().enumerate() {
            parts.push(self.validate_and_emit_type(sub, depth + 1, &format!("{path}[{i}]"))?);
        }
        Ok(format!("({})", parts.join(sep)))
    }

    fn emit_typed_schema(
        &mut self,
        ty: &str,
        obj: &serde_json::Map<String, Value>,
        depth: usize,
        path: &str,
    ) -> Result<String, PkgError> {
        match ty.to_ascii_lowercase().as_str() {
            "string" => Ok("string".to_string()),
            "number" | "integer" => Ok("number".to_string()),
            "boolean" => Ok("boolean".to_string()),
            "null" => Ok("null".to_string()),
            "array" => self.emit_array_schema(obj, depth, path),
            "object" => self.emit_object_schema(obj, depth, path),
            other => Err(PkgError::at(
                PkgErrorCode::SchemaInvalid,
                format!("{path}.type"),
                format!("unknown JSON Schema type '{other}'"),
            )),
        }
    }

    fn emit_array_schema(
        &mut self,
        obj: &serde_json::Map<String, Value>,
        depth: usize,
        path: &str,
    ) -> Result<String, PkgError> {
        if let Some(prefix_val) = obj.get("prefixItems") {
            let arr = prefix_val.as_array().ok_or_else(|| {
                PkgError::at(
                    PkgErrorCode::SchemaInvalid,
                    format!("{path}.prefixItems"),
                    "prefixItems must be an array",
                )
            })?;
            let mut elems = Vec::with_capacity(arr.len());
            for (i, sub) in arr.iter().enumerate() {
                elems.push(self.validate_and_emit_type(
                    sub,
                    depth + 1,
                    &format!("{path}.prefixItems[{i}]"),
                )?);
            }
            if let Some(items_val) = obj.get("items") {
                if !matches!(items_val, Value::Bool(false)) {
                    let tail = self.validate_and_emit_type(
                        items_val,
                        depth + 1,
                        &format!("{path}.items"),
                    )?;
                    elems.push(format!("...{tail}[]"));
                }
            }
            return Ok(format!("readonly [{}]", elems.join(", ")));
        }
        let item_ty = match obj.get("items") {
            Some(v) => self.validate_and_emit_type(v, depth + 1, &format!("{path}.items"))?,
            None => {
                self.uses_json_value = true;
                "JsonValue".to_string()
            }
        };
        if item_ty.contains(' ') || item_ty.contains('|') || item_ty.contains('&') {
            Ok(format!("readonly ({item_ty})[]"))
        } else {
            Ok(format!("readonly {item_ty}[]"))
        }
    }

    fn emit_object_schema(
        &mut self,
        obj: &serde_json::Map<String, Value>,
        depth: usize,
        path: &str,
    ) -> Result<String, PkgError> {
        let mut required: BTreeSet<String> = BTreeSet::new();
        if let Some(req_val) = obj.get("required") {
            let arr = req_val.as_array().ok_or_else(|| {
                PkgError::at(
                    PkgErrorCode::SchemaInvalid,
                    format!("{path}.required"),
                    "required must be an array of strings",
                )
            })?;
            for item in arr {
                let s = item.as_str().ok_or_else(|| {
                    PkgError::at(
                        PkgErrorCode::SchemaInvalid,
                        format!("{path}.required"),
                        "required entries must be strings",
                    )
                })?;
                if is_proto_segment(s) {
                    return Err(PkgError::at(
                        PkgErrorCode::SchemaInvalid,
                        format!("{path}.required"),
                        format!("forbidden prototype key '{s}' in required"),
                    ));
                }
                required.insert(s.to_string());
            }
        }

        let mut props: BTreeMap<String, (String, Option<String>)> = BTreeMap::new();
        if let Some(props_val) = obj.get("properties") {
            let map = props_val.as_object().ok_or_else(|| {
                PkgError::at(
                    PkgErrorCode::SchemaInvalid,
                    format!("{path}.properties"),
                    "properties must be an object",
                )
            })?;
            for (k, v) in map {
                if is_proto_segment(k) {
                    return Err(PkgError::at(
                        PkgErrorCode::SchemaInvalid,
                        format!("{path}.properties.{k}"),
                        format!("forbidden prototype key '{k}' in properties"),
                    ));
                }
                let prop_ts = self.validate_and_emit_type(
                    v,
                    depth + 1,
                    &format!("{path}.properties.{k}"),
                )?;
                let jsdoc = build_prop_jsdoc(v);
                props.insert(k.clone(), (prop_ts, jsdoc));
            }
        }

        let addl_ts = match obj.get("additionalProperties") {
            None => {
                if props.is_empty() {
                    self.uses_json_value = true;
                    Some("JsonValue".to_string())
                } else {
                    None
                }
            }
            Some(Value::Bool(false)) => None,
            Some(Value::Bool(true)) => {
                self.uses_json_value = true;
                Some("JsonValue".to_string())
            }
            Some(sub) => Some(self.validate_and_emit_type(
                sub,
                depth + 1,
                &format!("{path}.additionalProperties"),
            )?),
        };

        if props.is_empty() {
            return Ok(match addl_ts {
                Some(s) => format!("{{ readonly [key: string]: {s}; }}"),
                None => "Record<string, never>".to_string(),
            });
        }

        let mut fields = String::from("{");
        for (k, (ty, jsdoc)) in &props {
            if let Some(doc) = jsdoc {
                let _ = write!(fields, " /** {doc} */");
            }
            let opt = if required.contains(k) { "" } else { "?" };
            let prop_key = format_ts_prop_key(k);
            let _ = write!(fields, " readonly {prop_key}{opt}: {ty};");
        }
        fields.push_str(" }");

        match addl_ts {
            Some(s) => Ok(format!("{fields} & {{ readonly [key: string]: {s}; }}")),
            None => Ok(fields),
        }
    }
}

fn build_prop_jsdoc(node: &Value) -> Option<String> {
    let obj = node.as_object()?;
    let mut tags = Vec::new();
    if obj.get("type").and_then(Value::as_str) == Some("integer") {
        tags.push("@integer".to_string());
    }
    for (kw, tag) in [
        ("minimum", "@minimum"),
        ("maximum", "@maximum"),
        ("exclusiveMinimum", "@exclusiveMinimum"),
        ("exclusiveMaximum", "@exclusiveMaximum"),
        ("minItems", "@minItems"),
        ("maxItems", "@maxItems"),
    ] {
        if let Some(v) = obj.get(kw) {
            if v.is_number() {
                tags.push(format!("{tag} {v}"));
            }
        }
    }
    if tags.is_empty() { None } else { Some(tags.join(" ")) }
}

fn json_literal_ts(val: &Value) -> String {
    serde_json::to_string(val).unwrap_or_else(|_| "never".to_string())
}

fn format_ts_prop_key(k: &str) -> String {
    let bytes = k.as_bytes();
    let valid_ident = !bytes.is_empty()
        && (bytes[0].is_ascii_alphabetic() || matches!(bytes[0], b'_' | b'$'))
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$'));
    if valid_ident {
        k.to_string()
    } else {
        serde_json::to_string(k).unwrap_or_else(|_| format!("\"{k}\""))
    }
}

fn to_pascal_ident(raw: &str) -> String {
    let mut out = String::new();
    for seg in raw.split(|c: char| !c.is_ascii_alphanumeric()) {
        if seg.is_empty() {
            continue;
        }
        let mut chars = seg.chars();
        if let Some(first) = chars.next() {
            out.push(first.to_ascii_uppercase());
            out.extend(chars);
        }
    }
    if out.is_empty() || out.as_bytes()[0].is_ascii_digit() {
        format!("T{out}")
    } else {
        out
    }
}

/// Validates and compiles a single JSON Schema byte slice into deterministic TypeScript declarations.
pub fn generate_dts_from_schema(root_name: &str, raw_bytes: &[u8]) -> Result<String, PkgError> {
    if raw_bytes.len() > MAX_SCHEMA_BYTES {
        return Err(PkgError::at(
            PkgErrorCode::SchemaInvalid,
            root_name,
            format!("schema size {} exceeds MAX_SCHEMA_BYTES ({MAX_SCHEMA_BYTES})", raw_bytes.len()),
        ));
    }
    let parsed: Value = serde_json::from_slice(raw_bytes).map_err(|e| {
        PkgError::at(PkgErrorCode::SchemaInvalid, root_name, format!("invalid JSON schema: {e}"))
    })?;
    if has_proto_key(&parsed, 0) {
        return Err(PkgError::at(
            PkgErrorCode::SchemaInvalid,
            root_name,
            "schema contains forbidden prototype key or exceeds nesting depth",
        ));
    }
    let canon = canonicalize_json(&parsed);
    let canon_bytes = serde_json::to_vec(&canon).unwrap_or_default();
    let sha = sha256_hex_bytes(&canon_bytes);

    let mut ctx = EmitCtx::new(&canon, root_name);
    // Validate and emit top-level $defs / definitions first (sorted deterministically).
    if let Some(obj) = canon.as_object() {
        for container in ["$defs", "definitions"] {
            if let Some(defs_val) = obj.get(container) {
                let defs_map = defs_val.as_object().ok_or_else(|| {
                    PkgError::at(
                        PkgErrorCode::SchemaInvalid,
                        container,
                        format!("{container} must be an object"),
                    )
                })?;
                for (def_name, def_schema) in defs_map {
                    let ts = ctx.validate_and_emit_type(
                        def_schema,
                        1,
                        &format!("{container}.{def_name}"),
                    )?;
                    let full_name = format!("{root_name}{}", to_pascal_ident(def_name));
                    ctx.emitted_defs.entry(full_name).or_insert(ts);
                }
            }
        }
    }

    let root_ts = emit_named_declaration(&mut ctx, root_name, &canon)?;
    let mut out = String::new();
    out.push_str("// GENERATED BY imp pkg codegen — DO NOT EDIT.\n");
    let _ = writeln!(out, "// source-sha256: {sha}");
    if ctx.uses_json_value {
        out.push_str("import type { JsonValue } from '@imp/core/idb';\n");
    }
    out.push('\n');
    for (def_name, def_ts) in &ctx.emitted_defs {
        let _ = writeln!(out, "export type {def_name} = {def_ts};");
    }
    out.push_str(&root_ts);
    Ok(out)
}

fn emit_named_declaration(
    ctx: &mut EmitCtx<'_>,
    name: &str,
    schema: &Value,
) -> Result<String, PkgError> {
    let ts_expr = ctx.validate_and_emit_type(schema, 0, name)?;
    if let Value::Object(obj) = schema {
        // Validate any $defs / definitions even if unreferenced.
        for container in ["$defs", "definitions"] {
            if let Some(defs_val) = obj.get(container) {
                let defs_map = defs_val.as_object().ok_or_else(|| {
                    PkgError::at(
                        PkgErrorCode::SchemaInvalid,
                        container,
                        format!("{container} must be an object"),
                    )
                })?;
                for (def_name, def_schema) in defs_map {
                    let ts = ctx.validate_and_emit_type(
                        def_schema,
                        1,
                        &format!("{container}.{def_name}"),
                    )?;
                    let full_name = format!("{}{}", ctx.prefix, to_pascal_ident(def_name));
                    ctx.register_def_origin(&full_name, def_name, &format!("{container}.{def_name}"))?;
                    ctx.emitted_defs.entry(full_name).or_insert(ts);
                }
            }
        }
    }

    // Prefer `export interface <Name> { ... }` when ts_expr is a single brace-enclosed object
    // (no intersection `& { ... }`), else emit `export type <Name> = ...;`.
    if ts_expr.starts_with("{ ")
        && ts_expr.ends_with(" }")
        && !ts_expr.contains("} & {")
        && !ts_expr.contains("} | ")
    {
        let inner = ts_expr.trim_start_matches("{ ").trim_end_matches(" }").trim();
        let mut s = String::new();
        let _ = writeln!(s, "export interface {name} {{");
        if !inner.is_empty() {
            for stmt in split_top_level_fields(inner) {
                let _ = writeln!(s, "  {stmt}");
            }
        }
        s.push_str("}\n");
        Ok(s)
    } else {
        Ok(format!("export type {name} = {ts_expr};\n"))
    }
}

fn split_top_level_fields(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut depth = 0usize;
    let mut in_str = false;
    let mut esc = false;
    for c in s.chars() {
        cur.push(c);
        if in_str {
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        match c {
            '"' => in_str = true,
            '{' | '[' | '(' => depth += 1,
            '}' | ']' | ')' => depth = depth.saturating_sub(1),
            ';' if depth == 0 => {
                let trimmed = cur.trim().to_string();
                if !trimmed.is_empty() {
                    out.push(trimmed);
                }
                cur.clear();
            }
            _ => {}
        }
    }
    let rem = cur.trim();
    if !rem.is_empty() {
        out.push(rem.to_string());
    }
    out
}

/// Validates all JSON schemas inside a package (state schemas + tool parameter schemas) and
/// deterministically renders `ui/types.gen.d.ts` in memory (`specs/packages.md` §4.2).
pub fn render_package_types(
    pkg_dir: &Path,
    pkg: &PackageManifest,
) -> Result<CodegenOutput, PkgError> {
    let mut state_schemas: Vec<(String, Value)> = Vec::new();
    for st in &pkg.slots.state {
        for rel in &st.schemas {
            let path = pkg_dir.join(rel);
            let bytes = fs::read(&path).map_err(|e| {
                PkgError::at(
                    PkgErrorCode::SchemaInvalid,
                    rel.clone(),
                    format!("failed to read state schema: {e}"),
                )
            })?;
            if bytes.len() > MAX_SCHEMA_BYTES {
                return Err(PkgError::at(
                    PkgErrorCode::SchemaInvalid,
                    rel.clone(),
                    format!("schema size {} exceeds MAX_SCHEMA_BYTES ({MAX_SCHEMA_BYTES})", bytes.len()),
                ));
            }
            let val: Value = serde_json::from_slice(&bytes).map_err(|e| {
                PkgError::at(PkgErrorCode::SchemaInvalid, rel.clone(), format!("invalid JSON: {e}"))
            })?;
            if has_proto_key(&val, 0) {
                return Err(PkgError::at(
                    PkgErrorCode::SchemaInvalid,
                    rel.clone(),
                    "schema contains forbidden prototype key or exceeds depth",
                ));
            }
            state_schemas.push((rel.clone(), canonicalize_json(&val)));
        }
    }
    state_schemas.sort_by(|a, b| a.0.cmp(&b.0));

    let mut tool_schemas: BTreeMap<String, Value> = BTreeMap::new();
    let mut submanifest_paths: Vec<String> = Vec::new();
    if let Some(proto) = &pkg.slots.protocol {
        if let Some(coord) = &proto.coordinator {
            submanifest_paths.push(coord.clone());
        }
    }
    for t in &pkg.slots.tool {
        submanifest_paths.push(t.manifest.clone());
    }
    for st in &pkg.slots.state {
        if let Some(m) = &st.manifest {
            submanifest_paths.push(m.clone());
        }
    }
    for ag in &pkg.slots.agent {
        submanifest_paths.push(ag.manifest.clone());
    }
    submanifest_paths.sort();

    for rel in submanifest_paths {
        let raw = read_slot_submanifest_raw(pkg_dir, &rel)?;
        let manifest: PluginManifest = toml::from_str(&raw).map_err(|e| {
            PkgError::at(PkgErrorCode::ManifestInvalid, rel.clone(), format!("invalid sub-manifest: {e}"))
        })?;
        for tool in &manifest.tools {
            let params_val = if tool.parameters.is_null() {
                serde_json::json!({ "type": "object", "additionalProperties": false })
            } else {
                tool.parameters.clone()
            };
            let encoded = serde_json::to_vec(&params_val).unwrap_or_default();
            if encoded.len() > MAX_SCHEMA_BYTES {
                return Err(PkgError::at(
                    PkgErrorCode::SchemaInvalid,
                    format!("{rel}:{}", tool.name),
                    format!("tool parameters schema exceeds MAX_SCHEMA_BYTES ({MAX_SCHEMA_BYTES})"),
                ));
            }
            if has_proto_key(&params_val, 0) {
                return Err(PkgError::at(
                    PkgErrorCode::SchemaInvalid,
                    format!("{rel}:{}", tool.name),
                    "tool parameters schema contains prototype key",
                ));
            }
            tool_schemas.insert(tool.name.clone(), canonicalize_json(&params_val));
        }
    }

    let mut protocol_refs: Vec<(String, u16)> = Vec::new();
    for item in &pkg.provides.items {
        let cap = CapabilityRef::parse(item)?;
        if cap.kind == CapabilityRefKind::Protocol {
            protocol_refs.push((cap.ident, cap.major));
        }
    }
    protocol_refs.sort();
    protocol_refs.dedup();

    // Canonical source hash over sorted inputs.
    let hash_input = serde_json::json!({
        "namespace": pkg.namespace,
        "state_schemas": state_schemas,
        "tool_schemas": tool_schemas,
        "protocol_refs": protocol_refs,
    });
    let hash_bytes = serde_json::to_vec(&canonicalize_json(&hash_input)).unwrap_or_default();
    let source_sha256 = sha256_hex_bytes(&hash_bytes);

    let mut uses_json_value = false;
    let mut defs_block = BTreeMap::<String, String>::new();
    let mut def_sources = BTreeMap::<String, String>::new();
    let mut top_level_sources = BTreeMap::<String, String>::new();
    let mut decls = Vec::new();

    for (rel, schema) in &state_schemas {
        let stem = Path::new(rel)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("Schema")
            .strip_suffix(".schema.json")
            .unwrap_or("Schema");
        let type_name = to_pascal_ident(stem);
        if let Some(prev) = top_level_sources.insert(type_name.clone(), rel.clone()) {
            return Err(PkgError::at(
                PkgErrorCode::SchemaInvalid,
                rel.clone(),
                format!("TypeScript identifier collision '{type_name}' between '{prev}' and '{rel}'"),
            ));
        }
        let mut ctx = EmitCtx::new(schema, &type_name);
        let decl = emit_named_declaration(&mut ctx, &type_name, schema)?;
        uses_json_value |= ctx.uses_json_value;
        for (def_k, def_v) in ctx.emitted_defs {
            let origin = format!("{rel}:{}", ctx.def_origins.get(&def_k).map(String::as_str).unwrap_or(&def_k));
            if let Some(prev) = def_sources.insert(def_k.clone(), origin.clone()) {
                return Err(PkgError::at(
                    PkgErrorCode::SchemaInvalid,
                    rel.clone(),
                    format!("TypeScript def collision '{def_k}' between '{prev}' and '{origin}'"),
                ));
            }
            defs_block.insert(def_k, def_v);
        }
        decls.push(decl);
    }

    let mut tool_map_fields = Vec::new();
    for (tool_name, schema) in &tool_schemas {
        let type_name = format!("{}Params", to_pascal_ident(tool_name));
        if let Some(prev) = top_level_sources.insert(type_name.clone(), format!("tool:{tool_name}")) {
            return Err(PkgError::at(
                PkgErrorCode::SchemaInvalid,
                tool_name.clone(),
                format!("TypeScript identifier collision '{type_name}' between '{prev}' and 'tool:{tool_name}'"),
            ));
        }
        let mut ctx = EmitCtx::new(schema, &type_name);
        let decl = emit_named_declaration(&mut ctx, &type_name, schema)?;
        uses_json_value |= ctx.uses_json_value;
        for (def_k, def_v) in ctx.emitted_defs {
            let origin = format!("tool:{tool_name}:{}", ctx.def_origins.get(&def_k).map(String::as_str).unwrap_or(&def_k));
            if let Some(prev) = def_sources.insert(def_k.clone(), origin.clone()) {
                return Err(PkgError::at(
                    PkgErrorCode::SchemaInvalid,
                    tool_name.clone(),
                    format!("TypeScript def collision '{def_k}' between '{prev}' and '{origin}'"),
                ));
            }
            defs_block.insert(def_k, def_v);
        }
        decls.push(decl);
        tool_map_fields.push((tool_name.clone(), type_name));
    }

    if !tool_map_fields.is_empty() {
        let ns_pascal = to_pascal_ident(&pkg.namespace);
        let mut s = format!("export interface {ns_pascal}ToolParams {{\n");
        for (tool_name, type_name) in &tool_map_fields {
            let key = format_ts_prop_key(tool_name);
            let _ = writeln!(s, "  readonly {key}: {type_name};");
        }
        s.push_str("}\n");
        decls.push(s);
    }

    for (ident, major) in &protocol_refs {
        let proto_pascal = to_pascal_ident(ident);
        decls.push(format!("export type {proto_pascal}ProtocolRef = '{ident}@{major}';\n"));
    }

    let mut dts = String::new();
    dts.push_str("// GENERATED BY imp pkg codegen — DO NOT EDIT.\n");
    let _ = writeln!(dts, "// source-sha256: {source_sha256}");
    if uses_json_value {
        dts.push_str("import type { JsonValue } from '@imp/core/idb';\n");
    }
    dts.push('\n');
    for (def_name, def_ts) in &defs_block {
        let _ = writeln!(dts, "export type {def_name} = {def_ts};");
    }
    if !defs_block.is_empty() && !decls.is_empty() {
        dts.push('\n');
    }
    for (idx, d) in decls.iter().enumerate() {
        if idx > 0 {
            dts.push('\n');
        }
        dts.push_str(d);
    }

    Ok(CodegenOutput {
        dts,
        source_sha256,
        schemas_processed: state_schemas.len(),
        tools_processed: tool_schemas.len(),
        protocols_processed: protocol_refs.len(),
    })
}

pub fn package_types_out_rel(pkg: &PackageManifest) -> String {
    pkg.slots
        .ui
        .as_ref()
        .map(|u| u.effective_types_out().to_string())
        .unwrap_or_else(|| "ui/types.gen.d.ts".to_string())
}

pub fn package_has_codegen_inputs(pkg: &PackageManifest) -> bool {
    pkg.slots.state.iter().any(|s| !s.schemas.is_empty()) || pkg.slots.ui.is_some()
}

pub fn generate_package_types(
    pkg_dir: &Path,
    pkg: &PackageManifest,
    out_override: Option<&Path>,
    check_only: bool,
) -> Result<CodegenReport, PkgError> {
    let rendered = render_package_types(pkg_dir, pkg)?;
    let out_rel = package_types_out_rel(pkg);
    if out_override.is_none() {
        impromptu_core::pkg::validate_archive_rel_path(&out_rel)?;
    }
    let out_path = out_override
        .map(Path::to_path_buf)
        .unwrap_or_else(|| pkg_dir.join(&out_rel));

    let existing = fs::read_to_string(&out_path).ok();
    let unchanged = existing.as_deref() == Some(rendered.dts.as_str());

    if check_only {
        if !unchanged {
            return Err(PkgError::at(
                PkgErrorCode::CodegenStale,
                out_path.display().to_string(),
                format!("generated TypeScript types at '{}' are missing or stale (run `imp pkg codegen`)", out_path.display()),
            ));
        }
    } else if !unchanged {
        write_file_atomic(&out_path, rendered.dts.as_bytes()).map_err(|e| {
            PkgError::at(PkgErrorCode::SchemaInvalid, out_path.display().to_string(), e)
        })?;
    }

    Ok(CodegenReport {
        package: pkg.name.clone(),
        out_path,
        source_sha256: rendered.source_sha256,
        schemas_processed: rendered.schemas_processed,
        tools_processed: rendered.tools_processed,
        protocols_processed: rendered.protocols_processed,
        unchanged,
        bytes: rendered.dts.len(),
    })
}

/// Checks `E_PKG_CODEGEN_STALE` during `validate --strict` when schemas/UI types are declared.
pub fn check_package_codegen_freshness(
    pkg_dir: &Path,
    pkg: &PackageManifest,
) -> Result<(), PkgError> {
    let has_schemas = pkg.slots.state.iter().any(|s| !s.schemas.is_empty());
    let out_rel = package_types_out_rel(pkg);
    let out_path = pkg_dir.join(&out_rel);
    if has_schemas || out_path.exists() {
        let _ = generate_package_types(pkg_dir, pkg, None, true)?;
    } else {
        // Still validate tool schemas even if no ui/types.gen.d.ts file exists.
        let _ = render_package_types(pkg_dir, pkg)?;
    }
    Ok(())
}
