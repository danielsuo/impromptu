//! Single-pass streaming compact tape reader and lazy `$blob` decoders for branch reconstruction,
//! resume/fork, rewind, branch-lineage metadata, and abandoned-branch summaries.

use crate::branch_ops::extract_branch_indices;
use crate::{
    blob_ref, io_err, non_empty, read_blob_bytes, resolve_blob_slot, str_err,
    CompactionCheckpointRecord, MessagesPrefix, PluginStateDelta, SystemCheckpointRecord,
    SystemDeltaRecord, TapeHeader, TapeIndex, TapeLog, TapeNode, TapeRecord, BLOB_KEY,
    KIND_COMPACTION_CHECKPOINT, KIND_SYSTEM_CHECKPOINT, KIND_SYSTEM_DELTA, TAPE_STATE_KEY,
};
use serde::de::{DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::Deserialize;
use serde_json::{Map, Number, Value};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

pub(crate) const TAPE_READ_BUF_BYTES: usize = 256 * 1024;
/// The only `plugin_state` key consulted mid-fold (`apply_branch_model_record`) before a non-empty
/// terminal `plugin_state` snapshot overwrites `state.plugin_state`.
pub(crate) const MODEL_HINT_KEY: &str = "model_hint";

/// Cheap file-identity stamp used to reuse a precomputed `TapeBranchMeta` / `TapeIndex` only while
/// the underlying tape file is unchanged on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileStamp {
    len: u64,
    modified: SystemTime,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
}

impl FileStamp {
    pub(crate) fn from_metadata(meta: &fs::Metadata) -> Option<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt as _;
        Some(Self {
            len: meta.len(),
            modified: meta.modified().ok()?,
            #[cfg(unix)]
            dev: meta.dev(),
            #[cfg(unix)]
            ino: meta.ino(),
        })
    }

    pub(crate) fn of_path(path: &Path) -> Option<Self> {
        fs::metadata(path).ok().and_then(|m| Self::from_metadata(&m))
    }
}

#[derive(Deserialize)]
struct BorrowedKey<'a>(#[serde(borrow)] Cow<'a, str>);

fn drain_seq<'de, A: SeqAccess<'de>>(mut seq: A) -> Result<usize, A::Error> {
    let mut count = 0usize;
    while seq.next_element::<IgnoredAny>()?.is_some() {
        count += 1;
    }
    Ok(count)
}

fn drain_map<'de, A: MapAccess<'de>>(mut map: A) -> Result<(), A::Error> {
    while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
    Ok(())
}

macro_rules! ignore_primitives {
    ($($method:ident($ty:ty)),* $(,)?) => {
        $(
            fn $method<E: serde::de::Error>(self, _: $ty) -> Result<Self::Value, E> {
                Ok(Default::default())
            }
        )*
    };
}

macro_rules! ignore_unit_and_none {
    () => {
        fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok(Default::default())
        }
        fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok(Default::default())
        }
    };
}

#[derive(Default)]
struct OptString(Option<String>);

impl<'de> Deserialize<'de> for OptString {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = OptString;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
            ignore_primitives!(
                visit_bool(bool),
                visit_i64(i64),
                visit_i128(i128),
                visit_u64(u64),
                visit_u128(u128),
                visit_f64(f64),
                visit_bytes(&[u8]),
            );
            ignore_unit_and_none!();
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(OptString(Some(v.to_owned())))
            }
            fn visit_string<E: serde::de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(OptString(Some(v)))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq)?;
                Ok(OptString(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                drain_map(map)?;
                Ok(OptString(None))
            }
        }
        d.deserialize_any(V)
    }
}

#[derive(Default)]
struct OptBool(Option<bool>);

impl<'de> Deserialize<'de> for OptBool {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = OptBool;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
            ignore_primitives!(
                visit_i64(i64),
                visit_i128(i128),
                visit_u64(u64),
                visit_u128(u128),
                visit_f64(f64),
                visit_str(&str),
                visit_bytes(&[u8]),
            );
            ignore_unit_and_none!();
            fn visit_bool<E: serde::de::Error>(self, v: bool) -> Result<Self::Value, E> {
                Ok(OptBool(Some(v)))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq)?;
                Ok(OptBool(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                drain_map(map)?;
                Ok(OptBool(None))
            }
        }
        d.deserialize_any(V)
    }
}

#[derive(Default)]
struct OptArrayLen(Option<usize>);

impl<'de> Deserialize<'de> for OptArrayLen {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = OptArrayLen;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
            ignore_primitives!(
                visit_bool(bool),
                visit_i64(i64),
                visit_i128(i128),
                visit_u64(u64),
                visit_u128(u128),
                visit_f64(f64),
                visit_str(&str),
                visit_bytes(&[u8]),
            );
            ignore_unit_and_none!();
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                Ok(OptArrayLen(Some(drain_seq(seq)?)))
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                drain_map(map)?;
                Ok(OptArrayLen(None))
            }
        }
        d.deserialize_any(V)
    }
}

#[derive(Default)]
struct CompactCall {
    id: Option<String>,
}

impl<'de> Deserialize<'de> for CompactCall {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = CompactCall;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
            ignore_primitives!(
                visit_bool(bool),
                visit_i64(i64),
                visit_i128(i128),
                visit_u64(u64),
                visit_u128(u128),
                visit_f64(f64),
                visit_str(&str),
                visit_bytes(&[u8]),
            );
            ignore_unit_and_none!();
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq)?;
                Ok(CompactCall::default())
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut out = CompactCall::default();
                while let Some(BorrowedKey(k)) = map.next_key::<BorrowedKey<'de>>()? {
                    if k.as_ref() == "id" {
                        out.id = map.next_value::<OptString>()?.0;
                    } else {
                        let _ = map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(out)
            }
        }
        d.deserialize_any(V)
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct CompactPayload {
    pub(crate) model: Option<String>,
    pub(crate) id: Option<String>,
    pub(crate) name: Option<String>,
    pub(crate) call_id: Option<String>,
}

impl CompactPayload {
    fn into_opt_box(self) -> Option<Box<Self>> {
        (self.model.is_some()
            || self.id.is_some()
            || self.name.is_some()
            || self.call_id.is_some())
        .then(|| Box::new(self))
    }
}

impl<'de> Deserialize<'de> for CompactPayload {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = CompactPayload;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
            ignore_primitives!(
                visit_bool(bool),
                visit_i64(i64),
                visit_i128(i128),
                visit_u64(u64),
                visit_u128(u128),
                visit_f64(f64),
                visit_str(&str),
                visit_bytes(&[u8]),
            );
            ignore_unit_and_none!();
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq)?;
                Ok(CompactPayload::default())
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut out = CompactPayload::default();
                while let Some(BorrowedKey(k)) = map.next_key::<BorrowedKey<'de>>()? {
                    match k.as_ref() {
                        "model" => out.model = map.next_value::<OptString>()?.0,
                        "id" => out.id = map.next_value::<OptString>()?.0,
                        "name" => out.name = map.next_value::<OptString>()?.0,
                        "call" => out.call_id = map.next_value::<CompactCall>()?.id,
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(out)
            }
        }
        d.deserialize_any(V)
    }
}

/// Minimal projection of `TapeRecord::input` containing every field inspected by prefix validation,
/// branch reconstruction, and abandoned-branch summarization. All other fields are syntax-checked
/// and discarded via `IgnoredAny` without allocating.
#[derive(Debug, Clone, Default)]
pub(crate) struct CompactInput {
    pub(crate) blob: Option<String>,
    pub(crate) messages_len: Option<usize>,
    pub(crate) mid_turn: bool,
    pub(crate) status: Option<String>,
    pub(crate) kind: Option<String>,
    pub(crate) payload: Option<Box<CompactPayload>>,
}

impl CompactInput {
    pub(crate) fn payload_model(&self) -> Option<&str> {
        self.payload.as_deref().and_then(|p| p.model.as_deref())
    }

    pub(crate) fn payload_id(&self) -> Option<&str> {
        self.payload.as_deref().and_then(|p| p.id.as_deref())
    }

    pub(crate) fn payload_name(&self) -> Option<&str> {
        self.payload.as_deref().and_then(|p| p.name.as_deref())
    }

    pub(crate) fn payload_call_id(&self) -> Option<&str> {
        self.payload.as_deref().and_then(|p| p.call_id.as_deref())
    }
}

impl<'de> Deserialize<'de> for CompactInput {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = CompactInput;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
            ignore_primitives!(
                visit_bool(bool),
                visit_i64(i64),
                visit_i128(i128),
                visit_u64(u64),
                visit_u128(u128),
                visit_f64(f64),
                visit_str(&str),
                visit_bytes(&[u8]),
            );
            ignore_unit_and_none!();
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq)?;
                Ok(CompactInput::default())
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut out = CompactInput::default();
                let mut blob_candidate = None;
                let mut has_non_blob_key = false;
                while let Some(BorrowedKey(k)) = map.next_key::<BorrowedKey<'de>>()? {
                    match k.as_ref() {
                        BLOB_KEY => blob_candidate = map.next_value::<OptString>()?.0,
                        other => {
                            has_non_blob_key = true;
                            match other {
                                "messages" => {
                                    out.messages_len = map.next_value::<OptArrayLen>()?.0;
                                }
                                "mid_turn" => {
                                    out.mid_turn = map.next_value::<OptBool>()?.0 == Some(true);
                                }
                                "status" => out.status = map.next_value::<OptString>()?.0,
                                "kind" => out.kind = map.next_value::<OptString>()?.0,
                                "payload" => {
                                    out.payload =
                                        map.next_value::<CompactPayload>()?.into_opt_box();
                                }
                                _ => {
                                    let _ = map.next_value::<IgnoredAny>()?;
                                }
                            }
                        }
                    }
                }
                if !has_non_blob_key {
                    out.blob = blob_candidate;
                }
                Ok(out)
            }
        }
        d.deserialize_any(V)
    }
}

/// Reads and caches a spilled `record.input` blob as a [`CompactInput`].
pub(crate) fn resolve_compact_input<'a>(
    tape: &Path,
    input: &'a CompactInput,
    cache: &'a mut HashMap<String, CompactInput>,
) -> Result<&'a CompactInput, String> {
    let Some(sha) = input.blob.as_deref() else {
        return Ok(input);
    };
    if !cache.contains_key(sha) {
        let bytes = read_blob_bytes(tape, sha)?;
        let parsed: CompactInput = serde_json::from_slice(&bytes).map_err(str_err)?;
        cache.insert(sha.to_owned(), parsed);
    }
    Ok(&cache[sha])
}

#[derive(Clone, Copy)]
enum SlimKind {
    Root,
    Output,
    Patch,
    Next,
    ModelHintMap,
}

impl<'de> DeserializeSeed<'de> for SlimKind {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Value, D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for SlimKind {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }

    fn visit_bool<E: serde::de::Error>(self, v: bool) -> Result<Value, E> {
        Ok(Value::Bool(v))
    }

    fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<Value, E> {
        Ok(Value::Number(v.into()))
    }

    fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Value, E> {
        Ok(Value::Number(v.into()))
    }

    fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<Value, E> {
        Ok(Number::from_f64(v).map_or(Value::Null, Value::Number))
    }

    fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Value, E> {
        Ok(Value::String(v.to_owned()))
    }

    fn visit_string<E: serde::de::Error>(self, v: String) -> Result<Value, E> {
        Ok(Value::String(v))
    }

    fn visit_none<E: serde::de::Error>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_unit<E: serde::de::Error>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut out = Vec::new();
        while let Some(elem) = seq.next_element::<Value>()? {
            out.push(elem);
        }
        Ok(Value::Array(out))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut out = Map::new();
        while let Some(BorrowedKey(k)) = map.next_key::<BorrowedKey<'de>>()? {
            let val = match (self, k.as_ref()) {
                (Self::ModelHintMap, MODEL_HINT_KEY) => map.next_value::<Value>()?,
                (Self::ModelHintMap, _) => {
                    let _ = map.next_value::<IgnoredAny>()?;
                    continue;
                }
                (Self::Root, "Ok") => map.next_value_seed(Self::Output)?,
                (Self::Root | Self::Output, "state_patch") => {
                    map.next_value_seed(Self::ModelHintMap)?
                }
                (Self::Root | Self::Output, "patch") => map.next_value_seed(Self::Patch)?,
                (Self::Root | Self::Output, "next") => map.next_value_seed(Self::Next)?,
                (Self::Patch, "plugin_state_patch") => map.next_value_seed(Self::ModelHintMap)?,
                (Self::Next, "plugin_state") => map.next_value_seed(Self::ModelHintMap)?,
                _ => map.next_value::<Value>()?,
            };
            out.insert(k.into_owned(), val);
        }
        Ok(Value::Object(out))
    }
}

fn retain_model_hint(val: Option<&mut Value>) {
    if let Some(map) = val.and_then(Value::as_object_mut) {
        map.retain(|k, _| k == MODEL_HINT_KEY);
    }
}

fn strip_output_obj_plugin_state(obj: &mut Map<String, Value>) {
    retain_model_hint(obj.get_mut("state_patch"));
    if let Some(patch) = obj.get_mut("patch").and_then(Value::as_object_mut) {
        retain_model_hint(patch.get_mut("plugin_state_patch"));
    }
    if let Some(next) = obj.get_mut("next").and_then(Value::as_object_mut) {
        retain_model_hint(next.get_mut("plugin_state"));
    }
}

/// Drops all `plugin_state` keys other than [`MODEL_HINT_KEY`] from an inline callback output when
/// the branch has a non-empty terminal `plugin_state` snapshot that will overwrite it after folding.
pub(crate) fn strip_callback_output_plugin_state(val: &mut Value) {
    let Some(obj) = val.as_object_mut() else {
        return;
    };
    if obj.len() == 1 {
        if let Some(ok) = obj.get_mut("Ok").and_then(Value::as_object_mut) {
            strip_output_obj_plugin_state(ok);
            return;
        }
    }
    strip_output_obj_plugin_state(obj);
}

/// Resolves a callback `record.output` (borrowing from `cache` without cloning on hits). When
/// `keep_full_plugin_state` is `false`, spilled blobs discard non-`model_hint` `plugin_state`
/// entries via `IgnoredAny` while still validating full JSON syntax.
pub(crate) fn resolve_callback_output<'a>(
    tape: &Path,
    slot: &'a mut Value,
    keep_full_plugin_state: bool,
    cache: &'a mut HashMap<String, Value>,
) -> Result<&'a Value, String> {
    if let Some(sha) = blob_ref(slot) {
        if !cache.contains_key(sha) {
            let bytes = read_blob_bytes(tape, sha)?;
            let parsed = if keep_full_plugin_state {
                serde_json::from_slice(&bytes).map_err(str_err)?
            } else {
                let mut de = serde_json::Deserializer::from_slice(&bytes);
                let val = SlimKind::Root.deserialize(&mut de).map_err(str_err)?;
                de.end().map_err(str_err)?;
                val
            };
            cache.insert(sha.to_owned(), parsed);
        }
        return Ok(&cache[sha]);
    }
    if !keep_full_plugin_state {
        strip_callback_output_plugin_state(slot);
    }
    Ok(slot)
}

/// Resolves a spilled `record.output` blob and returns a borrowed reference without cloning on
/// cache hits.
pub(crate) fn resolve_blob_ref<'a>(
    tape: &Path,
    slot: &'a Value,
    cache: &'a mut HashMap<String, Value>,
) -> Result<&'a Value, String> {
    let Some(sha) = blob_ref(slot) else {
        return Ok(slot);
    };
    if !cache.contains_key(sha) {
        let bytes = read_blob_bytes(tape, sha)?;
        let parsed: Value = serde_json::from_slice(&bytes).map_err(str_err)?;
        cache.insert(sha.to_owned(), parsed);
    }
    Ok(&cache[sha])
}

/// Reads only the `"Err"` string (if any) from a spilled callback output blob, skipping `"Ok"`.
pub(crate) fn read_callback_err_blob(tape: &Path, sha: &str) -> Result<Option<String>, String> {
    #[derive(Default)]
    struct ErrOnly(Option<String>);
    impl<'de> Deserialize<'de> for ErrOnly {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                type Value = ErrOnly;
                fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str("any JSON value")
                }
                ignore_primitives!(
                    visit_bool(bool),
                    visit_i64(i64),
                    visit_i128(i128),
                    visit_u64(u64),
                    visit_u128(u128),
                    visit_f64(f64),
                    visit_str(&str),
                    visit_bytes(&[u8]),
                );
                ignore_unit_and_none!();
                fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                    drain_seq(seq)?;
                    Ok(ErrOnly(None))
                }
                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                    let mut out = None;
                    while let Some(BorrowedKey(k)) = map.next_key::<BorrowedKey<'de>>()? {
                        if k.as_ref() == "Err" {
                            out = map.next_value::<OptString>()?.0;
                        } else {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                    Ok(ErrOnly(out))
                }
            }
            d.deserialize_any(V)
        }
    }
    let bytes = read_blob_bytes(tape, sha)?;
    let parsed: ErrOnly = serde_json::from_slice(&bytes).map_err(str_err)?;
    Ok(parsed.0)
}

/// Returns `true` when a resolved callback output cannot modify `TurnState`, `pending_calls`, or
/// `pending_tools` during branch folding. Always returns `false` for unresolved `$blob` refs.
pub(crate) fn is_noop_callback_output(val: &Value) -> bool {
    if blob_ref(val).is_some() {
        return false;
    }
    let Some(obj) = val.as_object() else {
        return false;
    };
    let ok = if obj.len() == 1 {
        if obj.contains_key("Err") {
            return false;
        }
        match obj.get("Ok") {
            Some(v) => match v.as_object() {
                Some(m) => m,
                None => return false,
            },
            None => obj,
        }
    } else {
        obj
    };
    for (k, v) in ok {
        match k.as_str() {
            "text" | "value" | "parts" | "next" => return false,
            "state_patch" => {
                if !v.as_object().is_some_and(Map::is_empty) {
                    return false;
                }
            }
            "patch" => {
                if v.is_null() {
                    continue;
                }
                let Some(pm) = v.as_object() else {
                    return false;
                };
                for (pk, pv) in pm {
                    if pk == "plugin_state_patch" && pv.as_object().is_some_and(Map::is_empty) {
                        continue;
                    }
                    return false;
                }
            }
            _ => {}
        }
    }
    true
}

fn deserialize_some<'de, T, D>(d: D) -> Result<Option<T>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    T::deserialize(d).map(Some)
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct CompactWireLine {
    #[serde(deserialize_with = "deserialize_some")]
    header: Option<TapeHeader>,
    id: Option<String>,
    parent_id: Option<String>,
    seq: u64,
    ts_ms: u64,
    kind: String,
    input: CompactInput,
    output: Value,
    duration_ms: u64,
    model: Option<String>,
    plugin_state: BTreeMap<String, Value>,
    plugin_state_delta: Option<PluginStateDelta>,
    input_messages_prefix: Option<MessagesPrefix>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct MetaWireLine {
    #[serde(deserialize_with = "deserialize_some")]
    header: Option<TapeHeader>,
    id: Option<String>,
    parent_id: Option<String>,
    seq: u64,
    kind: String,
    plugin_state: BTreeMap<String, Value>,
    plugin_state_delta: Option<PluginStateDelta>,
}

pub(crate) type SharedPluginState = Arc<BTreeMap<String, Arc<Value>>>;

/// Memory-compact decoded tape log used by branch reconstruction, fork/resume, rewind, and
/// abandoned-branch summaries.
///
/// Unlike [`crate::read_tape_log`], each node's `record.plugin_state` is kept empty while
/// `plugin_states[i]` shares unchanged entries structurally via `Arc` (O(1) on empty deltas).
/// `record.input` is projected into `inputs[i]` ([`CompactInput`]) during a single flat parse pass,
/// and all `$blob` references (`input`, `output`, and `plugin_state`) remain unresolved until the
/// caller actually inspects a winning branch or abandoned node.
#[derive(Default)]
pub(crate) struct CompactTapeLog {
    pub(crate) log: TapeLog,
    pub(crate) inputs: Vec<CompactInput>,
    pub(crate) plugin_states: Vec<SharedPluginState>,
    pub(crate) stamp: Option<FileStamp>,
}

impl CompactTapeLog {
    pub(crate) fn to_tape_index(&self) -> TapeIndex {
        let mut known_ids = HashSet::with_capacity(self.log.nodes.len());
        let mut tail_id = None;
        let mut max_seq = 0u64;
        for node in &self.log.nodes {
            max_seq = max_seq.max(node.record.seq);
            if let Some(id) = node.id.as_deref().and_then(non_empty) {
                known_ids.insert(id.to_owned());
                tail_id = Some(id.to_owned());
            }
        }
        TapeIndex {
            session_id: self.log.header.session_id.clone(),
            known_ids,
            tail_id,
            max_seq,
        }
    }

    pub(crate) fn materialize_plugin_state(
        &self,
        path: &Path,
        idx: usize,
    ) -> Result<BTreeMap<String, Value>, String> {
        let mut blob_cache = HashMap::new();
        let mut out = BTreeMap::new();
        for (k, v) in self.plugin_states[idx].iter() {
            let mut val = (**v).clone();
            resolve_blob_slot(path, &mut val, &mut blob_cache)?;
            out.insert(k.clone(), val);
        }
        Ok(out)
    }

    pub(crate) fn last_non_empty_plugin_state(
        &self,
        path: &Path,
        branch: &[usize],
    ) -> Result<BTreeMap<String, Value>, String> {
        match branch.iter().rev().find(|&&i| !self.plugin_states[i].is_empty()) {
            Some(&idx) => self.materialize_plugin_state(path, idx),
            None => Ok(BTreeMap::new()),
        }
    }

    pub(crate) fn branch_id_at(
        &self,
        path: &Path,
        idx: usize,
        blob_cache: &mut HashMap<String, Value>,
    ) -> Option<String> {
        let raw = self.plugin_states[idx].get(TAPE_STATE_KEY)?;
        if blob_ref(raw).is_some() {
            let mut resolved = (**raw).clone();
            resolve_blob_slot(path, &mut resolved, blob_cache).ok()?;
            return resolved
                .get("branch_id")
                .and_then(Value::as_str)
                .and_then(non_empty)
                .map(String::from);
        }
        raw.get("branch_id").and_then(Value::as_str).and_then(non_empty).map(String::from)
    }
}

fn fold_shared_plugin_state(
    label: &str,
    parent_id: Option<&str>,
    full: BTreeMap<String, Value>,
    delta: Option<PluginStateDelta>,
    id_to_idx: &HashMap<String, usize>,
    states: &[SharedPluginState],
    empty_ps: &SharedPluginState,
) -> Result<SharedPluginState, String> {
    if let Some(delta) = delta {
        if !full.is_empty() {
            return Err(format!(
                "tape node '{label}' specifies both plugin_state and plugin_state_delta"
            ));
        }
        let pid = parent_id
            .and_then(non_empty)
            .ok_or_else(|| format!("tape node '{label}' has plugin_state_delta without parent_id"))?;
        let parent_idx = *id_to_idx.get(pid).ok_or_else(|| {
            format!("tape node '{label}' plugin_state_delta references missing parent '{pid}'")
        })?;
        if delta.removed.is_empty() && delta.set.is_empty() {
            Ok(Arc::clone(&states[parent_idx]))
        } else {
            let mut next = (*states[parent_idx]).clone();
            for k in delta.removed {
                next.remove(&k);
            }
            for (k, v) in delta.set {
                next.insert(k, Arc::new(v));
            }
            Ok(Arc::new(next))
        }
    } else if full.is_empty() {
        Ok(Arc::clone(empty_ps))
    } else {
        Ok(Arc::new(full.into_iter().map(|(k, v)| (k, Arc::new(v))).collect()))
    }
}

fn validate_model_prefix(
    label: &str,
    input: &CompactInput,
    prefix: Option<MessagesPrefix>,
    id_to_idx: &HashMap<String, usize>,
    model_msg_lens: &[Option<usize>],
) -> Result<Option<usize>, String> {
    let Some(prefix) = prefix else {
        return Ok(input.messages_len);
    };
    let base_idx = *id_to_idx.get(&prefix.base).ok_or_else(|| {
        format!("tape node '{label}' references missing messages base '{}'", prefix.base)
    })?;
    if let Some(base_len) = model_msg_lens[base_idx] {
        if prefix.len > base_len {
            return Err(format!(
                "tape node '{label}' messages prefix len {} exceeds base '{}' len {base_len}",
                prefix.len, prefix.base
            ));
        }
    }
    match input.messages_len {
        Some(sl) => Ok(Some(prefix.len + sl)),
        None if input.blob.is_some() => Ok(None),
        None => Err(format!("tape node '{label}' has input_messages_prefix without messages array")),
    }
}

fn read_compact_inner(path: &Path, include_payloads: bool) -> Result<CompactTapeLog, String> {
    let mut out = CompactTapeLog::default();
    let mut id_to_idx: HashMap<String, usize> = HashMap::new();
    let mut model_msg_lens: Vec<Option<usize>> = Vec::new();
    let empty_ps: SharedPluginState = Arc::new(BTreeMap::new());
    let file = File::open(path).map_err(io_err(path))?;
    let stamp_before = file.metadata().ok().and_then(|m| FileStamp::from_metadata(&m));
    let mut reader = BufReader::with_capacity(TAPE_READ_BUF_BYTES, file);
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).map_err(io_err(path))? == 0 {
            break;
        }
        if line.trim().is_empty() {
            continue;
        }
        if include_payloads {
            let wire: CompactWireLine = serde_json::from_str(&line).map_err(str_err)?;
            if let Some(hdr) = wire.header {
                out.log.header = hdr;
                continue;
            }
            let label = wire.id.as_deref().unwrap_or("<unnamed>");
            let (msg_len, compact_input) = if wire.kind == "model" {
                let len = validate_model_prefix(
                    label,
                    &wire.input,
                    wire.input_messages_prefix,
                    &id_to_idx,
                    &model_msg_lens,
                )?;
                (len, CompactInput::default())
            } else if matches!(wire.kind.as_str(), "tool" | "config") {
                (None, CompactInput::default())
            } else {
                (None, wire.input)
            };
            let ps = fold_shared_plugin_state(
                label,
                wire.parent_id.as_deref(),
                wire.plugin_state,
                wire.plugin_state_delta,
                &id_to_idx,
                &out.plugin_states,
                &empty_ps,
            )?;
            if let Some(id) = wire.id.as_deref().and_then(non_empty) {
                id_to_idx.insert(id.to_owned(), out.log.nodes.len());
            }
            model_msg_lens.push(msg_len);
            out.inputs.push(compact_input);
            out.plugin_states.push(ps);
            out.log.nodes.push(TapeNode {
                id: wire.id,
                parent_id: wire.parent_id,
                record: TapeRecord {
                    seq: wire.seq,
                    ts_ms: wire.ts_ms,
                    kind: wire.kind,
                    input: Value::Null,
                    output: wire.output,
                    duration_ms: wire.duration_ms,
                    model: wire.model,
                    plugin_state: BTreeMap::new(),
                },
            });
        } else {
            let wire: MetaWireLine = serde_json::from_str(&line).map_err(str_err)?;
            if let Some(hdr) = wire.header {
                out.log.header = hdr;
                continue;
            }
            let label = wire.id.as_deref().unwrap_or("<unnamed>");
            let ps = fold_shared_plugin_state(
                label,
                wire.parent_id.as_deref(),
                wire.plugin_state,
                wire.plugin_state_delta,
                &id_to_idx,
                &out.plugin_states,
                &empty_ps,
            )?;
            if let Some(id) = wire.id.as_deref().and_then(non_empty) {
                id_to_idx.insert(id.to_owned(), out.log.nodes.len());
            }
            out.plugin_states.push(ps);
            out.log.nodes.push(TapeNode {
                id: wire.id,
                parent_id: wire.parent_id,
                record: TapeRecord { seq: wire.seq, kind: wire.kind, ..Default::default() },
            });
        }
    }
    let stamp_after = reader.get_ref().metadata().ok().and_then(|m| FileStamp::from_metadata(&m));
    out.stamp = stamp_before.filter(|b| Some(*b) == stamp_after);
    Ok(out)
}

pub(crate) fn read_compact_tape_log(path: &Path) -> Result<CompactTapeLog, String> {
    read_compact_inner(path, true)
}

/// Reads only header, lineage (`id`, `parent_id`, `seq`, `kind`), and structurally shared
/// `plugin_state` deltas, discarding `input` and `output` payloads without allocating or reading
/// any `$blob` files.
pub(crate) fn read_tape_meta_log(path: &Path) -> Result<CompactTapeLog, String> {
    read_compact_inner(path, false)
}

fn is_context_delta_kind(kind: &str) -> bool {
    matches!(
        kind,
        KIND_SYSTEM_CHECKPOINT | KIND_COMPACTION_CHECKPOINT | KIND_SYSTEM_DELTA
    )
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ContextDeltaHeader {
    parent_node_id: Option<String>,
}

#[derive(Default)]
struct ContextDeltaWireLine {
    header: Option<ContextDeltaHeader>,
    id: Option<String>,
    parent_id: Option<String>,
    kind: String,
    output: Value,
}

impl<'de> Deserialize<'de> for ContextDeltaWireLine {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = ContextDeltaWireLine;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON object representing a tape line")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut header = None;
                let mut id = None;
                let mut parent_id = None;
                let mut kind: Option<String> = None;
                let mut output = Value::Null;
                while let Some(BorrowedKey(k)) = map.next_key::<BorrowedKey<'de>>()? {
                    match k.as_ref() {
                        "header" => header = map.next_value::<Option<ContextDeltaHeader>>()?,
                        "id" => id = map.next_value::<Option<String>>()?,
                        "parent_id" => parent_id = map.next_value::<Option<String>>()?,
                        "kind" => kind = Some(map.next_value::<String>()?),
                        "output" => {
                            if kind.as_deref().is_some_and(|k| !is_context_delta_kind(k)) {
                                let _ = map.next_value::<IgnoredAny>()?;
                            } else {
                                output = map.next_value::<Value>()?;
                            }
                        }
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                let kind = kind.unwrap_or_default();
                if !is_context_delta_kind(&kind) {
                    output = Value::Null;
                }
                Ok(ContextDeltaWireLine { header, id, parent_id, kind, output })
            }
        }
        d.deserialize_map(V)
    }
}

/// Streams only `header.parent_node_id`, branch lineage (`id`, `parent_id`, `kind`), and raw
/// `output` strictly for `system.checkpoint`, `compaction.checkpoint`, and `system.delta`.
///
/// Discards `plugin_state`, `plugin_state_delta`, `input`, `input_messages_prefix`, and all other
/// `output` payloads via `IgnoredAny` without allocating or reading any `$blob` files.
pub(crate) fn read_context_delta_tape_log(path: &Path) -> Result<TapeLog, String> {
    let mut log = TapeLog::default();
    let file = File::open(path).map_err(io_err(path))?;
    let mut reader = BufReader::with_capacity(TAPE_READ_BUF_BYTES, file);
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).map_err(io_err(path))? == 0 {
            break;
        }
        if line.trim().is_empty() {
            continue;
        }
        let wire: ContextDeltaWireLine = serde_json::from_str(&line).map_err(str_err)?;
        if let Some(hdr) = wire.header {
            log.header.parent_node_id = hdr.parent_node_id;
            continue;
        }
        log.nodes.push(TapeNode {
            id: wire.id,
            parent_id: wire.parent_id,
            record: TapeRecord { kind: wire.kind, output: wire.output, ..Default::default() },
        });
    }
    Ok(log)
}

/// Branch-local context-delta state tracked by [`crate::TapeRecorder`] so `compaction.done` can
/// fold `system.delta`s strictly through `boundary_record_id` without re-reading the tape.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ContextDeltaTracking {
    pub(crate) active_system_checkpoint: Option<SystemCheckpointRecord>,
    pub(crate) pending_system_deltas: Vec<(u64, SystemDeltaRecord)>,
    pub(crate) recorded_node_seqs: HashMap<String, u64>,
    pub(crate) branch_ordinal: u64,
}

impl ContextDeltaTracking {
    pub(crate) fn record_node_ordinal(&mut self, id: Option<&str>) -> u64 {
        self.branch_ordinal = self.branch_ordinal.saturating_add(1);
        let ord = self.branch_ordinal;
        if let Some(id) = id.and_then(non_empty) {
            self.recorded_node_seqs.insert(id.to_string(), ord);
        }
        ord
    }
}

/// Extracts [`ContextDeltaTracking`] for the branch ending at `branch_tip_id` from an already
/// decoded [`TapeLog`], lazily resolving `$blob` references strictly for `system.checkpoint`,
/// `compaction.checkpoint`, and `system.delta` outputs on the selected branch.
pub(crate) fn extract_context_delta_tracking_from_log(
    path: &Path,
    log: &TapeLog,
    branch_tip_id: Option<&str>,
) -> Result<ContextDeltaTracking, String> {
    let branch_idx = extract_branch_indices(log, branch_tip_id)?;
    let mut tracking = ContextDeltaTracking::default();
    let mut blob_cache = HashMap::new();
    for idx in branch_idx {
        let node = &log.nodes[idx];
        let ord = tracking.record_node_ordinal(node.id.as_deref());
        match node.record.kind.as_str() {
            KIND_SYSTEM_CHECKPOINT => {
                let out = resolve_blob_ref(path, &node.record.output, &mut blob_cache)?;
                if let Ok(sc) = SystemCheckpointRecord::deserialize(out) {
                    tracking.active_system_checkpoint = Some(sc);
                    tracking.pending_system_deltas.clear();
                }
            }
            KIND_COMPACTION_CHECKPOINT => {
                let out = resolve_blob_ref(path, &node.record.output, &mut blob_cache)?;
                if let Ok(ckpt) = CompactionCheckpointRecord::deserialize(out) {
                    let bord = tracking
                        .recorded_node_seqs
                        .get(&ckpt.boundary_record_id)
                        .copied()
                        .unwrap_or(u64::MAX);
                    tracking.active_system_checkpoint = Some(ckpt.system_checkpoint);
                    tracking.pending_system_deltas.retain(|(s, _)| *s > bord);
                }
            }
            KIND_SYSTEM_DELTA => {
                let out = resolve_blob_ref(path, &node.record.output, &mut blob_cache)?;
                if let Ok(delta) = SystemDeltaRecord::deserialize(out) {
                    tracking.pending_system_deltas.push((ord, delta));
                }
            }
            _ => {}
        }
    }
    Ok(tracking)
}

#[cfg(test)]
mod tests {
    use super::{extract_context_delta_tracking_from_log, read_context_delta_tape_log};
    use crate::{
        CompactionCheckpointRecord, SystemCheckpointRecord, SystemDeltaRecord,
        KIND_COMPACTION_CHECKPOINT, KIND_SYSTEM_CHECKPOINT, KIND_SYSTEM_DELTA,
    };
    use impromptu_core::agent::Message;
    use serde_json::{json, Value};
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::PathBuf;
    use std::time::SystemTime;

    struct TempDirGuard(PathBuf);

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn context_delta_reader_handles_key_order_unnamed_nodes_and_absent_boundary() {
        let dir = std::env::temp_dir().join(format!(
            "impromptu-tape-compact-deltas-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let tmp = TempDirGuard(dir);
        let tape = tmp.0.join("deltas.jsonl");

        let sc1 = SystemCheckpointRecord::new(
            BTreeMap::from([("system".into(), "s1".into())]),
            Vec::new(),
        );
        let sc2 = SystemCheckpointRecord::new(
            BTreeMap::from([("system".into(), "s2".into())]),
            Vec::new(),
        );
        let d1 = SystemDeltaRecord {
            record_id: "d1".into(),
            parent_id: Some("n1".into()),
            section_patches: BTreeMap::from([("k".into(), Some("v1".into()))]),
            tool_patches: BTreeMap::new(),
        };
        let d2 = SystemDeltaRecord {
            record_id: "d2".into(),
            parent_id: Some("n2".into()),
            section_patches: BTreeMap::from([("k".into(), Some("v2".into()))]),
            tool_patches: BTreeMap::new(),
        };
        let ckpt_absent_boundary = CompactionCheckpointRecord {
            boundary_record_id: "missing_boundary".into(),
            head_record_id: None,
            summary_message: Message::user("sum"),
            system_checkpoint: sc2.clone(),
            strategy: "background".into(),
            pre_tokens: 100,
            post_tokens: 10,
        };

        // Put `output` BEFORE `kind` on a raw JSONL line to verify key-order independence,
        // include an unnamed node, and include a compaction checkpoint with an absent
        // `boundary_record_id` (must drop all prior deltas via `u64::MAX` ordinal).
        let sc1_out = serde_json::to_string(&sc1).unwrap();
        let raw = [
            json!({"header": {"session_id": "s", "parent_node_id": "ext:root"}}).to_string(),
            format!(
                "{{\"output\":{sc1_out},\"kind\":\"{KIND_SYSTEM_CHECKPOINT}\",\"id\":\"n1\",\"parent_id\":\"ext:root\",\"plugin_state\":{{\"huge\":{{\"$blob\":\"missing\"}}}}}}"
            ),
            json!({
                "output": {"$blob": "missing_non_delta_out"},
                "kind": "model",
                "parent_id": "n1",
                "input": {"$blob": "missing_non_delta_in"}
            })
            .to_string(),
            json!({
                "id": "n2",
                "parent_id": "n1",
                "kind": KIND_SYSTEM_DELTA,
                "output": serde_json::to_value(&d1).unwrap()
            })
            .to_string(),
            json!({
                "id": "n3",
                "parent_id": "n2",
                "kind": KIND_COMPACTION_CHECKPOINT,
                "output": serde_json::to_value(&ckpt_absent_boundary).unwrap()
            })
            .to_string(),
            json!({
                "id": "n4",
                "parent_id": "n3",
                "kind": KIND_SYSTEM_DELTA,
                "output": serde_json::to_value(&d2).unwrap()
            })
            .to_string(),
        ]
        .join("\n")
            + "\n";
        fs::write(&tape, raw).unwrap();

        let log = read_context_delta_tape_log(&tape).unwrap();
        assert_eq!(log.header.parent_node_id.as_deref(), Some("ext:root"));
        assert_eq!(log.nodes.len(), 5);
        assert_eq!(log.nodes[1].record.output, Value::Null, "non-delta output must be dropped");

        // Explicit tip `n4` walks `n4 -> n3 -> n2 -> n1` (skipping unnamed sibling at idx 1).
        let tracking = extract_context_delta_tracking_from_log(&tape, &log, Some("n4")).unwrap();
        assert_eq!(tracking.active_system_checkpoint.as_ref(), Some(&sc2));
        assert_eq!(tracking.pending_system_deltas.len(), 1);
        assert_eq!(tracking.pending_system_deltas[0].1.record_id, "d2");
        assert_eq!(tracking.branch_ordinal, 4);

        // Unbranched tape with an unnamed node still advances `branch_ordinal`.
        let linear_tape = tmp.0.join("linear-unnamed.jsonl");
        let strict_linear = [
            json!({"header": {"session_id": "s"}}),
            json!({"kind": "event", "output": {"ignored": true}}),
            json!({"id": "n1", "kind": KIND_SYSTEM_CHECKPOINT, "output": serde_json::to_value(&sc1).unwrap()}),
            json!({"id": "n2", "parent_id": "n1", "kind": KIND_SYSTEM_DELTA, "output": serde_json::to_value(&d1).unwrap()}),
        ];
        fs::write(
            &linear_tape,
            strict_linear.iter().map(Value::to_string).collect::<Vec<_>>().join("\n") + "\n",
        )
        .unwrap();
        let linear_log = read_context_delta_tape_log(&linear_tape).unwrap();
        let linear_tracking =
            extract_context_delta_tracking_from_log(&linear_tape, &linear_log, None).unwrap();
        // Two roots (unnamed at idx 0, n1 at idx 1) triggers branched default-tip selection
        // (last node `n2` -> `n1`), whereas an all-unnamed tape uses `0..nodes.len()`.
        assert_eq!(linear_tracking.branch_ordinal, 2);

        let all_unnamed_tape = tmp.0.join("all-unnamed.jsonl");
        let all_unnamed = [
            json!({"header": {"session_id": "s"}}),
            json!({"kind": "event", "output": {"ignored": true}}),
            json!({"kind": KIND_SYSTEM_CHECKPOINT, "output": serde_json::to_value(&sc1).unwrap()}),
            json!({"kind": KIND_SYSTEM_DELTA, "output": serde_json::to_value(&d1).unwrap()}),
        ];
        fs::write(
            &all_unnamed_tape,
            all_unnamed.iter().map(Value::to_string).collect::<Vec<_>>().join("\n") + "\n",
        )
        .unwrap();
        let unnamed_log = read_context_delta_tape_log(&all_unnamed_tape).unwrap();
        let unnamed_tracking =
            extract_context_delta_tracking_from_log(&all_unnamed_tape, &unnamed_log, None).unwrap();
        assert_eq!(unnamed_tracking.branch_ordinal, 3);
        assert_eq!(unnamed_tracking.active_system_checkpoint.as_ref(), Some(&sc1));
        assert_eq!(unnamed_tracking.pending_system_deltas, vec![(3, d1)]);
    }
}
