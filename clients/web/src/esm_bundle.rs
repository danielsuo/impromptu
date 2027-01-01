//! Deterministic, zero-dependency coarse ES2022 module chunk packer.
//!
//! Lexes and parses compiled ES2022 modules (strings, nested template literals,
//! comments, regex literals, private identifiers, optional chaining, and numeric
//! separators/BigInts), resolves canonical export origins across re-exports and
//! cycles, compacts comments and redundant whitespace while preserving newlines
//! for exact ASI, and emits strict-mode per-module arrow-IIFE closures with live
//! bindings. Any unsupported or ambiguous syntax fails closed with
//! [`BundleError`] so callers fall back cleanly to standalone module serving.

use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt;

/// Bundler format version folded into deterministic packed plugin hashes.
pub const ESM_PACK_VERSION: &str = "imp-esm-pack-v2";

/// Maximum decoded byte size of a single packed ESM chunk (matches
/// `MAX_PLUGIN_ASSET_BYTES` and the iOS offline shell warmer 2 MiB asset cap).
pub const MAX_ESM_CHUNK_BYTES: usize = 2 * 1024 * 1024;

/// Failure reason when a module or chunk cannot be packed soundly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleError {
    pub module: String,
    pub reason: String,
}

impl BundleError {
    fn new(module: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            module: module.into(),
            reason: reason.into(),
        }
    }
}

impl fmt::Display for BundleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.module, self.reason)
    }
}

mod parse;

pub(crate) use parse::relative_posix;
use parse::{
    collect_module_mutations, has_top_level_ref, in_ranges, is_after_dot, is_ascii_id_cont,
    is_clean_segment, js_quote, parse_module, resolve_relative_posix,
    DefaultAnonKind, DynImportArg, ExportItem, ImportKind, MutationEdit, ParsedModule, TokKind,
    ANON_DEFAULT_KEY,
};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum ExportOrigin {
    Local { module: String, local: String },
    InternalNs { module: String },
    External { spec: String, name: String },
    ExternalNs { spec: String, source_key: String },
}

#[derive(Debug, Clone)]
enum ResolvedTarget {
    Internal(String),
    External {
        /// Specifier emitted in the chunk's `import` / `export` statement.
        spec: String,
        /// Optional logical key for looking up exact export lists/aliases/mutability.
        source_key: String,
    },
}

#[derive(Debug, Clone, Default)]
struct ExternalHints {
    /// `source_key -> sorted export names` (used for `export *` and exact `import * as`).
    exports: BTreeMap<String, Vec<String>>,
    /// `(source_key, remote_name) -> emitted_remote_name` (used for lazy->eager shared aliases).
    aliases: BTreeMap<(String, String), String>,
    /// `(source_key, remote_name)` known to be mutated after initialization.
    mutable: BTreeSet<(String, String)>,
    /// Allow unresolved `export * from '<external>'` passthrough on single-entry chunks.
    allow_unknown_star: bool,
}

#[derive(Debug, Clone)]
enum ChunkExportMode {
    /// Export the union of all member modules' exports (requires zero origin collisions).
    AllMembers,
    /// Export the named entries' exports plus optional `(export_name, module, remote_name)` extras.
    Entries {
        entries: Vec<String>,
        extras: Vec<(String, String, String)>,
    },
}

/// Single 0-indexed ECMA-426 Source Map v3 mapping point (UTF-16 columns).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceMapSegment {
    pub gen_line: usize,
    pub gen_col: usize,
    pub src_idx: usize,
    pub src_line: usize,
    pub src_col: usize,
}

const VLQ_BASE64: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn push_vlq(value: i64, out: &mut String) {
    let mut vlq = (value.unsigned_abs() << 1) | u64::from(value < 0);
    loop {
        let digit = (vlq & 0x1f) as usize;
        vlq >>= 5;
        out.push(VLQ_BASE64[if vlq > 0 { digit | 0x20 } else { digit }] as char);
        if vlq == 0 {
            break;
        }
    }
}

/// Encodes sorted [`SourceMapSegment`]s into a deterministic Source Map v3 `mappings` string.
pub fn encode_sourcemap_mappings(segments: &[SourceMapSegment]) -> String {
    let mut out = String::with_capacity(segments.len() * 6);
    let (mut cur_line, mut first_on_line) = (0usize, true);
    let (mut prev_gc, mut prev_src, mut prev_sl, mut prev_sc) = (0i64, 0i64, 0i64, 0i64);
    for seg in segments {
        while cur_line < seg.gen_line {
            out.push(';');
            cur_line += 1;
            (prev_gc, first_on_line) = (0, true);
        }
        if !first_on_line {
            out.push(',');
        }
        first_on_line = false;
        let (gc, si, sl, sc) = (
            seg.gen_col as i64,
            seg.src_idx as i64,
            seg.src_line as i64,
            seg.src_col as i64,
        );
        for d in [gc - prev_gc, si - prev_src, sl - prev_sl, sc - prev_sc] {
            push_vlq(d, &mut out);
        }
        (prev_gc, prev_src, prev_sl, prev_sc) = (gc, si, sl, sc);
    }
    out
}

/// Serializes a deterministic, timestamp-free Source Map v3 JSON payload.
pub fn render_sourcemap_v3(file: &str, sources: &[String], mappings: &str) -> Vec<u8> {
    let file_json = serde_json::to_string(file).unwrap_or_else(|_| "\"\"".to_string());
    let sources_json = serde_json::to_string(sources).unwrap_or_else(|_| "[]".to_string());
    let mappings_json = serde_json::to_string(mappings).unwrap_or_else(|_| "\"\"".to_string());
    format!(
        "{{\"version\":3,\"file\":{file_json},\"sources\":{sources_json},\"names\":[],\"mappings\":{mappings_json}}}\n"
    )
    .into_bytes()
}

/// Output of packing a single deterministic ESM chunk.
#[derive(Debug, Clone)]
pub struct PackedChunk {
    pub bytes: Vec<u8>,
    pub sha256: [u8; 32],
    pub sha16: String,
    pub members: Vec<String>,
    pub external_imports: Vec<String>,
    pub source_map_sources: Vec<String>,
    pub source_map_mappings: String,
    #[cfg(test)]
    pub(crate) exports: Vec<String>,
    pub mutable_exports: BTreeSet<String>,
}

impl PackedChunk {
    /// Renders a deterministic Source Map v3 JSON document for `file_name`.
    pub fn source_map_bytes(&self, file_name: &str) -> Vec<u8> {
        render_sourcemap_v3(file_name, &self.source_map_sources, &self.source_map_mappings)
    }
}

struct ResolvedGraph {
    exports: BTreeMap<String, BTreeMap<String, ExportOrigin>>,
    unknown_stars: BTreeMap<String, Vec<String>>,
}

fn resolve_module_exports<F>(
    modules: &BTreeMap<String, &ParsedModule>,
    resolve: &F,
    hints: &ExternalHints,
) -> Result<ResolvedGraph, BundleError>
where
    F: Fn(&str, &str) -> Result<ResolvedTarget, BundleError>,
{
    let mut resolved_map: BTreeMap<String, BTreeMap<String, ExportOrigin>> = BTreeMap::new();
    let mut unknown_stars: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut targets_cache: BTreeMap<(String, String), ResolvedTarget> = BTreeMap::new();
    for (path, pm) in modules {
        for dep in &pm.deps {
            let t = resolve(path, dep)?;
            targets_cache.insert((path.clone(), dep.clone()), t);
        }
    }

    let map_ext_name = |source_key: &str, name: &str| -> String {
        hints
            .aliases
            .get(&(source_key.to_string(), name.to_string()))
            .cloned()
            .unwrap_or_else(|| name.to_string())
    };

    // Fixed-point expansion of explicit exports and `export *` across internal modules.
    let mut explicit_names: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (path, pm) in modules {
        let mut set = BTreeSet::new();
        let mut ustars = Vec::new();
        for item in &pm.exports {
            match item {
                ExportItem::Local { export_name, .. }
                | ExportItem::Reexport { export_name, .. }
                | ExportItem::ReexportNs { export_name, .. } => {
                    set.insert(export_name.clone());
                }
                ExportItem::Star { spec } => {
                    if let Some(ResolvedTarget::External {
                        spec: ext_spec,
                        source_key,
                    }) = targets_cache.get(&(path.clone(), spec.clone()))
                    {
                        if !hints.exports.contains_key(source_key) {
                            if !hints.allow_unknown_star {
                                return Err(BundleError::new(
                                    path,
                                    format!("unsupported external export * from '{spec}'"),
                                ));
                            }
                            if !ustars.contains(ext_spec) {
                                ustars.push(ext_spec.clone());
                            }
                        }
                    }
                }
            }
        }
        explicit_names.insert(path.clone(), set);
        if !ustars.is_empty() {
            unknown_stars.insert(path.clone(), ustars);
        }
        resolved_map.insert(path.clone(), BTreeMap::new());
    }

    let max_iters = modules.len().saturating_mul(2) + 4;
    for _ in 0..max_iters {
        let mut changed = false;
        let mut ambiguous: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for (path, pm) in modules {
            let mut next = BTreeMap::new();
            let mut star_cands: BTreeMap<String, ExportOrigin> = BTreeMap::new();
            let mut amb = BTreeSet::new();
            let lookup_remote = |spec: &str, remote: &str| -> Option<ExportOrigin> {
                match targets_cache.get(&(path.clone(), spec.to_string()))? {
                    ResolvedTarget::Internal(target) => {
                        resolved_map.get(target)?.get(remote).cloned()
                    }
                    ResolvedTarget::External {
                        spec: ext_spec,
                        source_key,
                    } => Some(ExportOrigin::External {
                        spec: ext_spec.clone(),
                        name: map_ext_name(source_key, remote),
                    }),
                }
            };
            let lookup_ns = |spec: &str| -> Option<ExportOrigin> {
                match targets_cache.get(&(path.clone(), spec.to_string()))? {
                    ResolvedTarget::Internal(target) => Some(ExportOrigin::InternalNs {
                        module: target.clone(),
                    }),
                    ResolvedTarget::External {
                        spec: ext_spec,
                        source_key,
                    } => Some(ExportOrigin::ExternalNs {
                        spec: ext_spec.clone(),
                        source_key: source_key.clone(),
                    }),
                }
            };
            for item in &pm.exports {
                match item {
                    ExportItem::Local {
                        export_name,
                        local_name,
                    } => {
                        let orig = if let Some(&imp_idx) = pm.import_by_local.get(local_name) {
                            let imp = &pm.imports[imp_idx];
                            match &imp.kind {
                                ImportKind::Named(r) => lookup_remote(&imp.spec, r),
                                ImportKind::Namespace => lookup_ns(&imp.spec),
                            }
                        } else {
                            Some(ExportOrigin::Local {
                                module: path.clone(),
                                local: local_name.clone(),
                            })
                        };
                        if let Some(o) = orig {
                            next.insert(export_name.clone(), o);
                        }
                    }
                    ExportItem::Reexport {
                        export_name,
                        spec,
                        remote_name,
                    } => {
                        if let Some(o) = lookup_remote(spec, remote_name) {
                            next.insert(export_name.clone(), o);
                        }
                    }
                    ExportItem::ReexportNs { export_name, spec } => {
                        if let Some(o) = lookup_ns(spec) {
                            next.insert(export_name.clone(), o);
                        }
                    }
                    ExportItem::Star { spec } => {
                        match targets_cache.get(&(path.clone(), spec.clone())) {
                            Some(ResolvedTarget::Internal(target)) => {
                                if let Some(tmap) = resolved_map.get(target) {
                                    for (k, v) in tmap {
                                        if k == "default" {
                                            continue;
                                        }
                                        match star_cands.get(k) {
                                            None => {
                                                star_cands.insert(k.clone(), v.clone());
                                            }
                                            Some(prev) if prev != v => {
                                                amb.insert(k.clone());
                                            }
                                            _ => {}
                                        }
                                    }
                                }
                                if let Some(tu) = unknown_stars.get(target).cloned() {
                                    let entry = unknown_stars.entry(path.clone()).or_default();
                                    for s in tu {
                                        if !entry.contains(&s) {
                                            entry.push(s);
                                            changed = true;
                                        }
                                    }
                                }
                            }
                            Some(ResolvedTarget::External {
                                spec: ext_spec,
                                source_key,
                            }) => {
                                if let Some(names) = hints.exports.get(source_key) {
                                    for k in names {
                                        if k == "default" {
                                            continue;
                                        }
                                        let v = ExportOrigin::External {
                                            spec: ext_spec.clone(),
                                            name: map_ext_name(source_key, k),
                                        };
                                        match star_cands.get(k) {
                                            None => {
                                                star_cands.insert(k.clone(), v);
                                            }
                                            Some(prev) if prev != &v => {
                                                amb.insert(k.clone());
                                            }
                                            _ => {}
                                        }
                                    }
                                }
                            }
                            None => {}
                        }
                    }
                }
            }
            let exp_set = &explicit_names[path];
            for (k, v) in star_cands {
                if !exp_set.contains(&k) && !amb.contains(&k) {
                    next.insert(k, v);
                }
            }
            if !amb.is_empty() {
                ambiguous.insert(path.clone(), amb);
            }
            if resolved_map.get(path) != Some(&next) {
                resolved_map.insert(path.clone(), next);
                changed = true;
            }
        }
        if !changed {
            // Reject any unresolved explicit export (cycle/missing/ambiguous).
            for (path, exp_set) in &explicit_names {
                let got = &resolved_map[path];
                for name in exp_set {
                    if !got.contains_key(name) {
                        return Err(BundleError::new(
                            path,
                            format!("unresolved export '{name}'"),
                        ));
                    }
                }
            }
            let _ = ambiguous;
            return Ok(ResolvedGraph {
                exports: resolved_map,
                unknown_stars,
            });
        }
    }
    Err(BundleError::new("<chunk>", "export resolution did not converge"))
}

fn choose_prefix(modules: &BTreeMap<String, &ParsedModule>) -> String {
    for short in ["_$", "$$", "$_"] {
        if !modules.values().any(|m| m.src.contains(short)) {
            return short.to_string();
        }
    }
    let mut n = 0usize;
    loop {
        let cand = format!("_${n}_");
        if !modules.values().any(|m| m.src.contains(&cand)) {
            return cand;
        }
        n += 1;
    }
}

fn needs_space(prev_kind: TokKind, prev: &str, cur_kind: TokKind, cur: &str) -> bool {
    let (Some(&a), Some(&b)) = (prev.as_bytes().last(), cur.as_bytes().first()) else {
        return false;
    };
    if is_ascii_id_cont(a) && (is_ascii_id_cont(b) || b == b'#' || b == b'\\') {
        return true;
    }
    if prev_kind == TokKind::Regex && is_ascii_id_cont(b) {
        return true;
    }
    if prev_kind == TokKind::Num && b == b'.' {
        return true;
    }
    if cur_kind == TokKind::Regex && a == b'/' {
        return true;
    }
    matches!(
        (a, b),
        (b'+', b'+')
            | (b'-', b'-')
            | (b'/', b'/')
            | (b'/', b'*')
            | (b'<', b'!')
            | (b'?', b'.')
            | (b'?', b'?')
    ) || (prev == "--" && b == b'>')
}

struct BodyEdits {
    /// Sorted non-overlapping `[start, end) -> replacement` (empty string drops tokens).
    replaces: BTreeMap<usize, (usize, String)>,
    /// Inserted right before token `idx` (after any newline preceding `idx`).
    before: BTreeMap<usize, Vec<String>>,
    /// Inserted right after token `idx - 1` (before any newline preceding `idx`).
    after: BTreeMap<usize, Vec<String>>,
    /// Statements emitted right after token `idx - 1` (at top-level declaration end).
    publish: BTreeMap<usize, Vec<String>>,
}

fn advance_line_col(text: &str, line: &mut usize, col: &mut usize) {
    for ch in text.chars() {
        if ch == '\n' {
            *line += 1;
            *col = 0;
        } else {
            *col += ch.len_utf16();
        }
    }
}

struct EmitCursor<'a> {
    out: &'a mut String,
    prev_kind: TokKind,
    prev_text: String,
    pending_nl: bool,
    gen_line: usize,
    gen_col: usize,
}

impl EmitCursor<'_> {
    fn emit_sep(&mut self, kind: TokKind, text: &str) {
        if !self.prev_text.is_empty() {
            if self.pending_nl {
                if !self.out.ends_with('\n') {
                    self.out.push('\n');
                    self.gen_line += 1;
                    self.gen_col = 0;
                }
            } else if needs_space(self.prev_kind, &self.prev_text, kind, text) {
                self.out.push(' ');
                self.gen_col += 1;
            }
        }
    }

    fn push_piece(&mut self, kind: TokKind, text: &str) {
        if text.is_empty() {
            return;
        }
        self.emit_sep(kind, text);
        self.out.push_str(text);
        advance_line_col(text, &mut self.gen_line, &mut self.gen_col);
        self.prev_kind = kind;
        self.prev_text.clear();
        let tail_start = text.len().saturating_sub(2);
        if text.is_char_boundary(tail_start) {
            self.prev_text.push_str(&text[tail_start..]);
        } else if let Some(ch) = text.chars().next_back() {
            self.prev_text.push(ch);
        }
        self.pending_nl = false;
    }
}

fn emit_compact_body(
    pm: &ParsedModule,
    edits: &BodyEdits,
    out: &mut String,
    src_idx: usize,
    gen_line_base: usize,
    segments: &mut Vec<SourceMapSegment>,
) {
    let src = pm.src.as_str();
    let toks = pm.toks.as_slice();
    let mut i = 0usize;
    let mut cur = EmitCursor {
        out,
        prev_kind: TokKind::Punct,
        prev_text: String::new(),
        pending_nl: false,
        gen_line: gen_line_base,
        gen_col: 0,
    };
    let mut src_cursor = 0usize;
    let mut src_line = 0usize;
    let mut src_col = 0usize;
    let mut last_mapped: Option<(usize, usize)> = None;

    while i < toks.len() {
        if toks[i].nl_before {
            cur.pending_nl = true;
        }
        if let Some(items) = edits.before.get(&i) {
            for s in items {
                cur.push_piece(TokKind::Punct, s);
            }
        }
        let next_i = if let Some((end, rep)) = edits.replaces.get(&i) {
            if !rep.is_empty() {
                cur.push_piece(TokKind::Ident, rep);
            }
            *end
        } else {
            let t = &toks[i];
            let text = t.text(src);
            if !text.is_empty() {
                let off = text.as_ptr() as usize - src.as_ptr() as usize;
                if off >= src_cursor && off <= src.len() {
                    advance_line_col(&src[src_cursor..off], &mut src_line, &mut src_col);
                    src_cursor = off;
                }
                cur.emit_sep(t.kind, text);
                if last_mapped != Some((cur.gen_line, src_line)) {
                    segments.push(SourceMapSegment {
                        gen_line: cur.gen_line,
                        gen_col: cur.gen_col,
                        src_idx,
                        src_line,
                        src_col,
                    });
                    last_mapped = Some((cur.gen_line, src_line));
                }
                cur.out.push_str(text);
                advance_line_col(text, &mut cur.gen_line, &mut cur.gen_col);
                cur.prev_kind = t.kind;
                cur.prev_text.clear();
                let tail_start = text.len().saturating_sub(2);
                if text.is_char_boundary(tail_start) {
                    cur.prev_text.push_str(&text[tail_start..]);
                } else if let Some(ch) = text.chars().next_back() {
                    cur.prev_text.push(ch);
                }
                cur.pending_nl = false;
            }
            i + 1
        };
        for pos in (i + 1)..=next_i {
            if let Some(items) = edits.after.get(&pos) {
                for s in items {
                    cur.push_piece(TokKind::Punct, s);
                }
            }
            if let Some(stmts) = edits.publish.get(&pos) {
                if !cur.prev_text.is_empty()
                    && !cur.out.ends_with(';')
                    && !cur.out.ends_with('\n')
                {
                    cur.out.push(';');
                    cur.gen_col += 1;
                }
                for st in stmts {
                    cur.out.push('\n');
                    cur.gen_line += 1;
                    cur.gen_col = 0;
                    cur.out.push_str(st);
                    advance_line_col(st, &mut cur.gen_line, &mut cur.gen_col);
                    cur.out.push(';');
                    cur.gen_col += 1;
                }
                cur.prev_kind = TokKind::Punct;
                cur.prev_text.clear();
                cur.prev_text.push(';');
                cur.pending_nl = true;
            }
        }
        i = next_i;
    }
    if !cur.out.ends_with('\n') {
        cur.out.push('\n');
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UiLayerKind {
    Theme,
    Core,
    ComponentsShell,
    ComponentsExtra,
}

type ResolvedImport = (String, ExportOrigin, Option<(String, String)>);
type ExtNsSubset = (String, String, Vec<(String, String)>);
type UiChunkLayer = (UiLayerKind, BTreeSet<String>, BTreeMap<String, ExportOrigin>, usize);

struct PackChunkReq<'a> {
    chunk_path: &'a str,
    modules: &'a BTreeMap<String, &'a ParsedModule>,
    roots: &'a [String],
    export_mode: ChunkExportMode,
    hints: &'a ExternalHints,
    max_bytes: usize,
    preamble: Option<&'a str>,
}

fn pack_chunk<F>(req: &PackChunkReq<'_>, resolve: F) -> Result<PackedChunk, BundleError>
where
    F: Fn(&str, &str) -> Result<ResolvedTarget, BundleError>,
{
    let modules = req.modules;
    if modules.is_empty() {
        return Err(BundleError::new(req.chunk_path, "empty chunk"));
    }
    let graph = resolve_module_exports(modules, &resolve, req.hints)?;

    // DFS post-order evaluation (matching ESM ModuleEvaluation) + first-seen external order.
    let mut order = Vec::with_capacity(modules.len());
    let mut ext_order = Vec::new();
    let mut visited = HashSet::new();
    fn dfs<F>(
        path: &str,
        modules: &BTreeMap<String, &ParsedModule>,
        resolve: &F,
        visited: &mut HashSet<String>,
        order: &mut Vec<String>,
        ext_order: &mut Vec<String>,
    ) -> Result<(), BundleError>
    where
        F: Fn(&str, &str) -> Result<ResolvedTarget, BundleError>,
    {
        if !visited.insert(path.to_string()) {
            return Ok(());
        }
        let Some(pm) = modules.get(path) else {
            return Err(BundleError::new(path, "missing chunk module"));
        };
        for dep in &pm.deps {
            match resolve(path, dep)? {
                ResolvedTarget::Internal(t) => dfs(&t, modules, resolve, visited, order, ext_order)?,
                ResolvedTarget::External { spec, .. } => {
                    if !ext_order.contains(&spec) {
                        ext_order.push(spec);
                    }
                }
            }
        }
        order.push(path.to_string());
        Ok(())
    }
    for r in req.roots {
        dfs(r, modules, &resolve, &mut visited, &mut order, &mut ext_order)?;
    }
    for k in modules.keys() {
        dfs(k, modules, &resolve, &mut visited, &mut order, &mut ext_order)?;
    }
    let order_pos: HashMap<&str, usize> =
        order.iter().enumerate().map(|(i, p)| (p.as_str(), i)).collect();

    // Resolve every module's imports to canonical ExportOrigins.
    let mut mod_imports: BTreeMap<String, Vec<ResolvedImport>> = BTreeMap::new();
    for path in &order {
        let pm = modules[path];
        let mut list = Vec::with_capacity(pm.imports.len());
        for imp in &pm.imports {
            let (orig, ext_mut_key) = match resolve(path, &imp.spec)? {
                ResolvedTarget::Internal(target) => match &imp.kind {
                    ImportKind::Namespace => (ExportOrigin::InternalNs { module: target }, None),
                    ImportKind::Named(remote) => {
                        let Some(o) = graph.exports.get(&target).and_then(|m| m.get(remote)) else {
                            return Err(BundleError::new(
                                path,
                                format!("missing export '{remote}' from '{target}'"),
                            ));
                        };
                        (o.clone(), None)
                    }
                },
                ResolvedTarget::External { spec, source_key } => match &imp.kind {
                    ImportKind::Namespace => (
                        ExportOrigin::ExternalNs { spec, source_key },
                        None,
                    ),
                    ImportKind::Named(remote) => {
                        let mapped = req
                            .hints
                            .aliases
                            .get(&(source_key.clone(), remote.clone()))
                            .cloned()
                            .unwrap_or_else(|| remote.clone());
                        (
                            ExportOrigin::External { spec, name: mapped },
                            Some((source_key, remote.clone())),
                        )
                    }
                },
            };
            list.push((imp.local.clone(), orig, ext_mut_key));
        }
        mod_imports.insert(path.clone(), list);
    }

    // Build public chunk export map.
    let mut public_exports: BTreeMap<String, ExportOrigin> = BTreeMap::new();
    let mut passthrough_stars: BTreeSet<String> = BTreeSet::new();
    match &req.export_mode {
        ChunkExportMode::AllMembers => {
            for (path, emap) in &graph.exports {
                for (name, orig) in emap {
                    if let Some(prev) = public_exports.get(name) {
                        if prev != orig {
                            return Err(BundleError::new(
                                path,
                                format!("export name collision '{name}'"),
                            ));
                        }
                    } else {
                        public_exports.insert(name.clone(), orig.clone());
                    }
                }
            }
        }
        ChunkExportMode::Entries { entries, extras } => {
            for entry in entries {
                if let Some(emap) = graph.exports.get(entry) {
                    for (name, orig) in emap {
                        if let Some(prev) = public_exports.get(name) {
                            if prev != orig {
                                return Err(BundleError::new(
                                    entry,
                                    format!("entry export collision '{name}'"),
                                ));
                            }
                        } else {
                            public_exports.insert(name.clone(), orig.clone());
                        }
                    }
                }
                if let Some(us) = graph.unknown_stars.get(entry) {
                    passthrough_stars.extend(us.iter().cloned());
                }
            }
            for (exp_name, mod_path, remote) in extras {
                let Some(orig) = graph.exports.get(mod_path).and_then(|m| m.get(remote)) else {
                    return Err(BundleError::new(
                        mod_path,
                        format!("missing shared export '{remote}'"),
                    ));
                };
                if let Some(prev) = public_exports.get(exp_name) {
                    if prev != orig {
                        return Err(BundleError::new(
                            mod_path,
                            format!("shared export collision '{exp_name}'"),
                        ));
                    }
                } else {
                    public_exports.insert(exp_name.clone(), orig.clone());
                }
            }
        }
    }

    // Collect needed internal namespaces (transitively), local slots, and external imports.
    let mut needed_ns: BTreeSet<String> = BTreeSet::new();
    let mut ns_queue: VecDeque<String> = VecDeque::new();
    let mut needed_locals: BTreeSet<(String, String)> = BTreeSet::new();
    let mut needed_ext_named: BTreeSet<(String, String)> = BTreeSet::new();
    let mut needed_ext_ns: BTreeSet<(String, String)> = BTreeSet::new();

    let mut touch_origin = |orig: &ExportOrigin, q: &mut VecDeque<String>| match orig {
        ExportOrigin::Local { module, local } => {
            needed_locals.insert((module.clone(), local.clone()));
        }
        ExportOrigin::InternalNs { module } => {
            if needed_ns.insert(module.clone()) {
                q.push_back(module.clone());
            }
        }
        ExportOrigin::External { spec, name } => {
            needed_ext_named.insert((spec.clone(), name.clone()));
        }
        ExportOrigin::ExternalNs { spec, source_key } => {
            needed_ext_ns.insert((spec.clone(), source_key.clone()));
        }
    };
    for list in mod_imports.values() {
        for (_, orig, _) in list {
            touch_origin(orig, &mut ns_queue);
        }
    }
    for orig in public_exports.values() {
        touch_origin(orig, &mut ns_queue);
    }
    for path in &order {
        let pm = modules[path];
        for di in &pm.dyn_imports {
            if let DynImportArg::Literal(spec) = &di.arg {
                if let Ok(ResolvedTarget::Internal(target)) = resolve(path, spec) {
                    touch_origin(&ExportOrigin::InternalNs { module: target }, &mut ns_queue);
                }
            }
        }
    }
    while let Some(ns_mod) = ns_queue.pop_front() {
        if graph.unknown_stars.contains_key(&ns_mod) {
            return Err(BundleError::new(
                &ns_mod,
                "cannot synthesize namespace with unknown external export *",
            ));
        }
        if let Some(emap) = graph.exports.get(&ns_mod) {
            for orig in emap.values() {
                touch_origin(orig, &mut ns_queue);
            }
        }
    }

    // Detect mutations on all needed local exports and back-edge cyclic imports.
    let mut mod_mutations: BTreeMap<String, Vec<MutationEdit>> = BTreeMap::new();
    let mut mutated_locals: BTreeSet<(String, String)> = BTreeSet::new();
    let mut locals_by_mod: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (m, l) in &needed_locals {
        locals_by_mod.entry(m.clone()).or_default().insert(l.clone());
    }
    for (m, lset) in &locals_by_mod {
        let (edits, muts) = collect_module_mutations(modules[m], lset)?;
        for l in muts {
            mutated_locals.insert((m.clone(), l));
        }
        if !edits.is_empty() {
            mod_mutations.insert(m.clone(), edits);
        }
    }
    let mut live_locals: BTreeSet<(String, String)> = mutated_locals.clone();
    for (path, list) in &mod_imports {
        let my_pos = order_pos[path.as_str()];
        let mut back_names: HashSet<&str> = HashSet::new();
        for (local, orig, _) in list {
            if let ExportOrigin::Local { module, local: rl } = orig {
                if order_pos[module.as_str()] >= my_pos {
                    live_locals.insert((module.clone(), rl.clone()));
                    back_names.insert(local.as_str());
                }
            }
        }
        if has_top_level_ref(modules[path], &back_names) {
            return Err(BundleError::new(
                path,
                "unsupported top-level reference to cyclic import",
            ));
        }
    }

    // Determine which external named imports can bind directly at chunk top level
    // (preserving native live ESM bindings and avoiding per-module snapshot copies).
    let mut ext_local_cand: BTreeMap<String, Option<(String, String)>> = BTreeMap::new();
    for list in mod_imports.values() {
        for (local, orig, _) in list {
            if let ExportOrigin::External { spec, name } = orig {
                let pair = (spec.clone(), name.clone());
                ext_local_cand
                    .entry(local.clone())
                    .and_modify(|cur| {
                        if cur.as_ref() != Some(&pair) {
                            *cur = None;
                        }
                    })
                    .or_insert(Some(pair));
            }
        }
    }
    let mut direct_ext_locals: BTreeMap<String, (String, String)> = ext_local_cand
        .into_iter()
        .filter_map(|(k, v)| v.map(|p| (k, p)))
        .collect();
    if !direct_ext_locals.is_empty() {
        for pm in modules.values() {
            let mut drop_names = Vec::new();
            for (idx, tok) in pm.toks.iter().enumerate() {
                if tok.kind != TokKind::Ident || is_after_dot(&pm.src, &pm.toks, idx) {
                    continue;
                }
                let name = tok.text(&pm.src);
                if direct_ext_locals.contains_key(name)
                    && !pm.import_by_local.contains_key(name)
                    && !pm.decls.contains_key(name)
                    && !in_ranges(&pm.drop_ranges, idx)
                {
                    drop_names.push(name.to_string());
                }
            }
            for n in drop_names {
                direct_ext_locals.remove(&n);
            }
        }
    }
    // Fail closed if a known-mutable external binding cannot be bound directly.
    for (path, list) in &mod_imports {
        for (local, _, mut_key) in list {
            if let Some(mk) = mut_key {
                if req.hints.mutable.contains(mk) && !direct_ext_locals.contains_key(local) {
                    return Err(BundleError::new(
                        path,
                        format!("cannot snapshot mutable external binding '{local}'"),
                    ));
                }
            }
        }
    }

    let pfx = choose_prefix(modules);
    let slot_id: BTreeMap<(String, String), usize> = needed_locals
        .iter()
        .enumerate()
        .map(|(i, k)| (k.clone(), i))
        .collect();
    let ns_id: BTreeMap<String, usize> = needed_ns
        .iter()
        .enumerate()
        .map(|(i, k)| (k.clone(), i))
        .collect();

    // Assign canonical chunk-level identifiers for external imports.
    // Any external binding referenced inside a module IIFE via `const_binds`
    // gets a synthetic `{pfx}e{n}` alias so a sibling module's local binding
    // with the same name as another module's direct import can never shadow it.
    let mut needed_synth_ext: BTreeSet<(String, String)> = BTreeSet::new();
    for list in mod_imports.values() {
        for (local, orig, _) in list {
            if let ExportOrigin::External { spec, name } = orig {
                if !direct_ext_locals.contains_key(local) {
                    needed_synth_ext.insert((spec.clone(), name.clone()));
                }
            }
        }
    }
    let mut ext_named_ident: BTreeMap<(String, String), String> = BTreeMap::new();
    let mut ext_spec_clauses: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    let mut next_ext = 0usize;
    for pair in &needed_synth_ext {
        let id = format!("{pfx}e{next_ext}");
        next_ext += 1;
        ext_spec_clauses
            .entry(pair.0.clone())
            .or_default()
            .push((pair.1.clone(), id.clone()));
        ext_named_ident.insert(pair.clone(), id);
    }
    for (local, pair) in &direct_ext_locals {
        ext_spec_clauses
            .entry(pair.0.clone())
            .or_default()
            .push((pair.1.clone(), local.clone()));
        ext_named_ident
            .entry(pair.clone())
            .or_insert_with(|| local.clone());
    }
    for pair in &needed_ext_named {
        if !ext_named_ident.contains_key(pair) {
            let id = format!("{pfx}e{next_ext}");
            next_ext += 1;
            ext_spec_clauses
                .entry(pair.0.clone())
                .or_default()
                .push((pair.1.clone(), id.clone()));
            ext_named_ident.insert(pair.clone(), id);
        }
    }
    let mut ext_raw_ns: BTreeMap<String, String> = BTreeMap::new();
    let mut ext_ns_ident: BTreeMap<(String, String), String> = BTreeMap::new();
    let mut ext_ns_subsets: Vec<ExtNsSubset> = Vec::new();
    for (spec, source_key) in &needed_ext_ns {
        let raw_id = ext_raw_ns
            .entry(spec.clone())
            .or_insert_with(|| {
                let id = format!("{pfx}en{next_ext}");
                next_ext += 1;
                id
            })
            .clone();
        if let Some(names) = req.hints.exports.get(source_key) {
            let sub_id = format!("{pfx}es{next_ext}");
            next_ext += 1;
            let pairs = names
                .iter()
                .map(|n| {
                    let mapped = req
                        .hints
                        .aliases
                        .get(&(source_key.clone(), n.clone()))
                        .cloned()
                        .unwrap_or_else(|| n.clone());
                    (n.clone(), mapped)
                })
                .collect();
            ext_ns_subsets.push((sub_id.clone(), raw_id, pairs));
            ext_ns_ident.insert((spec.clone(), source_key.clone()), sub_id);
        } else {
            ext_ns_ident.insert((spec.clone(), source_key.clone()), raw_id);
        }
    }

    let origin_expr = |orig: &ExportOrigin| -> String {
        match orig {
            ExportOrigin::Local { module, local } => {
                format!("{pfx}v{}", slot_id[&(module.clone(), local.clone())])
            }
            ExportOrigin::InternalNs { module } => format!("{pfx}ns{}", ns_id[module]),
            ExportOrigin::External { spec, name } => {
                ext_named_ident[&(spec.clone(), name.clone())].clone()
            }
            ExportOrigin::ExternalNs { spec, source_key } => {
                ext_ns_ident[&(spec.clone(), source_key.clone())].clone()
            }
        }
    };

    let mut out = String::with_capacity(
        modules.values().map(|m| m.src.len()).sum::<usize>() * 4 / 5 + 1024,
    );
    for spec in &ext_order {
        let clauses = ext_spec_clauses.get(spec);
        let raw_ns = ext_raw_ns.get(spec);
        if let Some(cs) = clauses {
            out.push_str("import{");
            for (idx, (remote, local)) in cs.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                if remote == local {
                    out.push_str(local);
                } else {
                    out.push_str(remote);
                    out.push_str(" as ");
                    out.push_str(local);
                }
            }
            out.push_str("}from");
            out.push_str(&js_quote(spec));
            out.push_str(";\n");
        }
        if let Some(ns) = raw_ns {
            out.push_str("import*as ");
            out.push_str(ns);
            out.push_str(" from");
            out.push_str(&js_quote(spec));
            out.push_str(";\n");
        }
        if clauses.is_none() && raw_ns.is_none() {
            out.push_str("import");
            out.push_str(&js_quote(spec));
            out.push_str(";\n");
        }
    }

    if let Some(pre) = req.preamble {
        out.push_str(pre);
        if !out.ends_with('\n') {
            out.push('\n');
        }
    }

    if !slot_id.is_empty() {
        out.push_str("let ");
        for idx in 0..slot_id.len() {
            if idx > 0 {
                out.push(',');
            }
            out.push_str(&format!("{pfx}v{idx}"));
        }
        out.push_str(";\n");
    }
    if !live_locals.is_empty() {
        for key in &live_locals {
            let s = slot_id[key];
            out.push_str(&format!(
                "const {pfx}l{s}=[],{pfx}w{s}=v=>{{{pfx}v{s}=v;for(let i=0;i<{pfx}l{s}.length;i++){pfx}l{s}[i](v);return v}};\n"
            ));
        }
    }
    let has_postfix = mod_mutations
        .values()
        .flatten()
        .any(|e| matches!(e, MutationEdit::Postfix { .. }));
    if has_postfix {
        out.push_str(&format!("const {pfx}p=r=>r;\n"));
    }
    let needs_mkns = !needed_ns.is_empty() || !ext_ns_subsets.is_empty();
    if needs_mkns {
        out.push_str(&format!(
            "const {pfx}mkns=g=>{{const d={{[Symbol.toStringTag]:{{value:'Module'}}}};for(const k of Object.keys(g))d[k]={{enumerable:true,get:g[k]}};return Object.freeze(Object.defineProperties(Object.create(null),d))}};\n"
        ));
    }
    for (sub_id, raw_id, pairs) in &ext_ns_subsets {
        out.push_str(&format!("const {sub_id}={pfx}mkns({{"));
        for (idx, (exp, mapped)) in pairs.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            out.push_str(&format!(
                "{}:()=>{raw_id}[{}]",
                js_quote(exp),
                js_quote(mapped)
            ));
        }
        out.push_str("});\n");
    }
    for (ns_mod, &id) in &ns_id {
        out.push_str(&format!("const {pfx}ns{id}={pfx}mkns({{"));
        if let Some(emap) = graph.exports.get(ns_mod) {
            for (idx, (exp, orig)) in emap.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                out.push_str(&format!("{}:()=>{}", js_quote(exp), origin_expr(orig)));
            }
        }
        out.push_str("});\n");
    }
    let chunk_dir = req.chunk_path.rsplit_once('/').map_or("", |(d, _)| d);
    let any_meta = modules.values().any(|m| !m.import_metas.is_empty());
    let any_rebase_dyn = modules.values().any(|m| {
        m.path.rsplit_once('/').map_or("", |(d, _)| d) != chunk_dir
            && m.dyn_imports
                .iter()
                .any(|d| matches!(d.arg, DynImportArg::Expr { .. }))
    });
    if any_meta || any_rebase_dyn {
        out.push_str(&format!(
            "const {pfx}rb=(s,b)=>typeof s==='string'&&(s.startsWith('./')||s.startsWith('../'))?new URL(s,b).href:s;\n"
        ));
    }
    if any_meta {
        out.push_str(&format!(
            "const {pfx}mm=r=>{{const u=new URL(r,import.meta.url).href,m=Object.assign(Object.create(null),import.meta,{{url:u}});if(typeof import.meta.resolve==='function')m.resolve=s=>import.meta.resolve({pfx}rb(s,u));return m}};\n"
        ));
    }

    // Emit each module in DFS post-order inside a strict-mode arrow IIFE.
    let mut source_map_sources = Vec::with_capacity(order.len());
    let mut source_map_segments = Vec::new();
    let mut counted_bytes = 0usize;
    let mut counted_lines = 0usize;
    for (src_idx, path) in order.iter().enumerate() {
        let pm = modules[path];
        let def_ident = format!("{pfx}def");
        let meta_ident = format!("{pfx}meta");
        let rel_to_mod = relative_posix(req.chunk_path, path);
        source_map_sources.push(rel_to_mod.clone());
        let same_dir = path.rsplit_once('/').map_or("", |(d, _)| d) == chunk_dir;

        out.push_str("(()=>{\n");
        let mut const_binds = Vec::new();
        let mut live_binds = Vec::new();
        for (local, orig, _) in &mod_imports[path] {
            match orig {
                ExportOrigin::External { .. } if direct_ext_locals.contains_key(local) => {}
                ExportOrigin::Local { module, local: rl }
                    if live_locals.contains(&(module.clone(), rl.clone())) =>
                {
                    let s = slot_id[&(module.clone(), rl.clone())];
                    live_binds.push((local.as_str(), s));
                }
                _ => const_binds.push(format!("{local}={}", origin_expr(orig))),
            }
        }
        if !const_binds.is_empty() {
            out.push_str("const ");
            out.push_str(&const_binds.join(","));
            out.push_str(";\n");
        }
        if !live_binds.is_empty() {
            out.push_str("let ");
            for (idx, (local, s)) in live_binds.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                out.push_str(&format!("{local}={pfx}v{s}"));
            }
            out.push_str(";\n");
            for (local, s) in &live_binds {
                out.push_str(&format!("{pfx}l{s}.push({pfx}x=>{{{local}={pfx}x}});\n"));
            }
        }
        if !pm.import_metas.is_empty() {
            out.push_str(&format!(
                "const {meta_ident}={pfx}mm({});\n",
                js_quote(&rel_to_mod)
            ));
        }

        let mut edits = BodyEdits {
            replaces: BTreeMap::new(),
            before: BTreeMap::new(),
            after: BTreeMap::new(),
            publish: BTreeMap::new(),
        };
        for &(s, e) in &pm.drop_ranges {
            edits.replaces.insert(s, (e, String::new()));
        }
        if let Some(da) = &pm.default_anon {
            let rep = match da.kind {
                DefaultAnonKind::Function { prefix } => format!("{prefix}{def_ident}"),
                DefaultAnonKind::Class => format!("const {def_ident}=class "),
                DefaultAnonKind::Expr => format!("const {def_ident}="),
            };
            edits.replaces.insert(da.start, (da.end, rep));
        }
        for &mi in &pm.import_metas {
            edits.replaces.insert(mi, (mi + 3, meta_ident.clone()));
        }
        for di in &pm.dyn_imports {
            match &di.arg {
                DynImportArg::Literal(spec) => match resolve(path, spec) {
                    Ok(ResolvedTarget::Internal(target)) => {
                        edits.replaces.insert(
                            di.start,
                            (di.end, format!("Promise.resolve({pfx}ns{})", ns_id[&target])),
                        );
                    }
                    Ok(ResolvedTarget::External { spec: ext_spec, .. }) => {
                        if ext_spec != *spec {
                            edits.replaces.insert(
                                di.start,
                                (di.end, format!("import({})", js_quote(&ext_spec))),
                            );
                        }
                    }
                    Err(_) => {}
                },
                DynImportArg::Expr { start, end } if !same_dir => {
                    edits
                        .before
                        .entry(*start)
                        .or_default()
                        .push(format!("{pfx}rb(("));
                    edits.after.entry(*end).or_default().push(format!(
                        "),new URL({},import.meta.url).href)",
                        js_quote(&rel_to_mod)
                    ));
                }
                DynImportArg::Expr { .. } => {}
            }
        }

        if let Some(lset) = locals_by_mod.get(path) {
            let mut hoisted_pub = Vec::new();
            for local in lset {
                let decl = &pm.decls[local];
                let key = (path.clone(), local.clone());
                let s = slot_id[&key];
                let js_name = if local == ANON_DEFAULT_KEY {
                    def_ident.as_str()
                } else {
                    local.as_str()
                };
                let stmt = if live_locals.contains(&key) {
                    format!("{pfx}w{s}({js_name})")
                } else {
                    format!("{pfx}v{s}={js_name}")
                };
                if decl.hoisted {
                    hoisted_pub.push(stmt);
                } else {
                    for &pos in &decl.publish_after {
                        edits.publish.entry(pos).or_default().push(stmt.clone());
                    }
                }
            }
            if !hoisted_pub.is_empty() {
                out.push_str(&hoisted_pub.join(";"));
                out.push_str(";\n");
            }
        }

        if let Some(muts) = mod_mutations.get(path) {
            // Sort outer-first for `before` and reverse for `after` so nested wraps balance.
            let mut sorted = muts.clone();
            sorted.sort_by_key(|e| match e {
                MutationEdit::Wrap { start, end, .. }
                | MutationEdit::Postfix { start, end, .. } => (*start, std::cmp::Reverse(*end)),
            });
            for m in &sorted {
                match m {
                    MutationEdit::Wrap { local, start, .. } => {
                        let s = slot_id[&(path.clone(), local.clone())];
                        edits.before.entry(*start).or_default().push(format!("{pfx}w{s}("));
                    }
                    MutationEdit::Postfix { start, .. } => {
                        edits.before.entry(*start).or_default().push(format!("{pfx}p("));
                    }
                }
            }
            for m in sorted.iter().rev() {
                match m {
                    MutationEdit::Wrap { end, .. } => {
                        edits.after.entry(*end).or_default().push(")".to_string());
                    }
                    MutationEdit::Postfix { local, end, .. } => {
                        let s = slot_id[&(path.clone(), local.clone())];
                        edits
                            .after
                            .entry(*end)
                            .or_default()
                            .push(format!(",{pfx}w{s}({local}))"));
                    }
                }
            }
        }

        if !out.ends_with('\n') {
            out.push('\n');
        }
        counted_lines += out.as_bytes()[counted_bytes..]
            .iter()
            .filter(|&&b| b == b'\n')
            .count();
        counted_bytes = out.len();
        emit_compact_body(
            pm,
            &edits,
            &mut out,
            src_idx,
            counted_lines,
            &mut source_map_segments,
        );
        out.push_str("})();\n");
    }

    if !public_exports.is_empty() {
        out.push_str("export{");
        for (idx, (exp_name, orig)) in public_exports.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            let local = origin_expr(orig);
            if &local == exp_name {
                out.push_str(exp_name);
            } else {
                out.push_str(&local);
                out.push_str(" as ");
                out.push_str(exp_name);
            }
        }
        out.push_str("};\n");
    }
    for star_spec in &passthrough_stars {
        out.push_str("export*from");
        out.push_str(&js_quote(star_spec));
        out.push_str(";\n");
    }

    let bytes = out.into_bytes();
    if bytes.len() > req.max_bytes {
        return Err(BundleError::new(
            req.chunk_path,
            format!("packed chunk {}B exceeds {}B limit", bytes.len(), req.max_bytes),
        ));
    }
    let sha256: [u8; 32] = Sha256::digest(&bytes).into();
    let sha16 = hex::encode(&sha256[..8]);
    let mut mutable_exports = BTreeSet::new();
    for (exp_name, orig) in &public_exports {
        if let ExportOrigin::Local { module, local } = orig {
            if mutated_locals.contains(&(module.clone(), local.clone())) {
                mutable_exports.insert(exp_name.clone());
            }
        }
    }
    let source_map_mappings = encode_sourcemap_mappings(&source_map_segments);
    Ok(PackedChunk {
        bytes,
        sha256,
        sha16,
        members: order,
        external_imports: ext_order,
        source_map_sources,
        source_map_mappings,
        #[cfg(test)]
        exports: public_exports.keys().cloned().collect(),
        mutable_exports,
    })
}

/// Resolves a bare `@imp/*` or relative specifier inside `ui/` to a logical `ui/...` path.
pub fn resolve_ui_specifier(from_logical: &str, spec: &str) -> Option<String> {
    if spec == "@imp/theme" {
        return Some("ui/theme/index.js".to_string());
    }
    for (pfx, target) in [
        ("@imp/core/", "ui/core/"),
        ("@imp/components/", "ui/components/"),
    ] {
        if let Some(tail) = spec.strip_prefix(pfx) {
            if !tail.is_empty() && tail.split('/').all(is_clean_segment) {
                return Some(if tail.ends_with(".js") || tail.ends_with(".mjs") {
                    format!("{target}{tail}")
                } else {
                    format!("{target}{tail}.js")
                });
            }
        }
    }
    if spec.starts_with("./") || spec.starts_with("../") {
        let mut resolved = resolve_relative_posix(from_logical, spec)?;
        if !resolved.ends_with(".js") && !resolved.ends_with(".mjs") {
            resolved.push_str(".js");
        }
        return Some(resolved);
    }
    None
}

/// Inline preamble attached to `chunk-components-extra-*.js` (and `ui/components/*` modules in
/// `EXTRA_UI_JS` served directly by `StaticUiHost`) when `ui/components-extra.css` is present so
/// dynamic imports attach the companion stylesheet right after `ui/bundle.css` and wait for it to
/// settle (bounded at 1500 ms) before evaluating, preventing unstyled first-paint CLS while
/// preserving `@layer` cascade order and remaining a no-op when unbundled or SSR-linked.
/// Marks the link `data-imp-css-state="loading"` before insertion so post-load stylesheet recovery
/// waits on an in-flight lazy fetch instead of treating it as failed once `readyState === 'complete'`.
pub(crate) const EXTRA_CSS_PREAMBLE: &str = "if(typeof document!=='undefined'){let l=document.querySelector('link[data-imp-ui-extra-bundle]');if(!l){const b=document.querySelector('link[data-imp-ui-bundle]');if(b&&b.parentNode&&b.href){l=document.createElement('link');l.rel='stylesheet';l.href=new URL('components-extra.css',b.href).href;l.setAttribute('data-imp-ui-extra-bundle','1');l.setAttribute('data-imp-css-state','loading');b.parentNode.insertBefore(l,b.nextSibling);}}if(l&&!l.sheet&&l.addEventListener&&!l.dataset?.impDone){await new Promise((r)=>{const d=(s)=>{clearTimeout(t);l.removeEventListener?.('load',ol);l.removeEventListener?.('error',oe);if(l.dataset){l.dataset.impDone='1';if(s==='error'||(s&&l.dataset.impCssState==='loading'))l.dataset.impCssState=s;}r();},ol=()=>d('loaded'),oe=()=>d('error'),t=setTimeout(()=>d(''),1500);l.addEventListener('load',ol,{once:true});l.addEventListener('error',oe,{once:true});});}}";

/// Returns true when `logical_path` matches a synthetic packed UI ESM chunk path.
pub fn is_ui_esm_chunk_path(logical_path: &str) -> bool {
    let rest = logical_path
        .strip_prefix("ui/theme/chunk-")
        .or_else(|| logical_path.strip_prefix("ui/core/host/chunk-"))
        .or_else(|| logical_path.strip_prefix("ui/components/chunk-"));
    rest.is_some_and(|r| !r.contains('/') && r.ends_with(".js"))
}

fn is_ui_standalone_js(logical: &str, lazy_js: &[&str]) -> bool {
    // Note: `ui/core/sw.js` is listed in `LAZY_UI_JS`, so it stays standalone (served verbatim at
    // `/sw.js` and `/assets/<h>/ui/core/sw.js`, retained in offline precache, and loaded lazily
    // via `import('../sw.js')` from `ui/core/host/sw.js` inside `chunk-core`).
    if lazy_js.contains(&logical)
        || matches!(
            logical,
            "ui/boot.js" | "ui/shell_boot.js" | "ui/core/host/sse_worker.js"
        )
    {
        return true;
    }
    if let Some(rel) = logical.strip_prefix("ui/core/") {
        let stem = rel
            .strip_suffix(".js")
            .or_else(|| rel.strip_suffix(".mjs"))
            .unwrap_or(rel);
        if stem.ends_with(".sw") || stem.ends_with(".worker") {
            return true;
        }
    }
    !(logical.starts_with("ui/theme/")
        || logical.starts_with("ui/core/")
        || logical.starts_with("ui/components/"))
}

/// Options controlling domain-free `ui/` ESM chunk partitioning.
#[derive(Debug, Clone, Copy, Default)]
pub struct UiPackOptions<'a> {
    /// Strictly standalone on-demand modules (never packed into any chunk).
    pub lazy_js: &'a [&'a str],
    /// Secondary UI modules deferred into `@imp/components-extra` unless a shell
    /// module transitively depends on them.
    pub extra_js: &'a [&'a str],
    /// Whether `ui/components-extra.css` exists for lazy stylesheet injection.
    pub has_extra_css: bool,
}

/// Result of packing domain-free `ui/` ES modules into coarse hashed chunks.
#[derive(Debug, Clone, Default)]
pub struct PackedUiPlan {
    /// `chunk_logical_path -> PackedChunk`.
    pub chunks: BTreeMap<String, PackedChunk>,
    /// `original_logical_path -> target_logical_path` (chunk or standalone facade target).
    pub module_map: BTreeMap<String, String>,
    /// Canonical bare entry aliases (`@imp/theme`, `@imp/core`, `@imp/components-shell`,
    /// `@imp/components-extra`) mapped to their primary chunk logical path.
    pub entry_aliases: BTreeMap<String, String>,
    /// Original logical paths inlined into a chunk or aliased away (omitted from precache).
    pub replaced_modules: BTreeSet<String>,
    /// Deterministic SHA-256 signature of the entire plan (for `GET /` ETag).
    pub signature: String,
    /// Non-fatal fallback reasons for diagnostics and tests.
    pub fallbacks: Vec<BundleError>,
}

fn exports_collide(
    existing: &BTreeMap<String, ExportOrigin>,
    add: &BTreeMap<String, ExportOrigin>,
) -> bool {
    add.iter()
        .any(|(k, v)| existing.get(k).is_some_and(|prev| prev != v))
}

fn set_exports_union(
    members: &BTreeSet<String>,
    exports: &BTreeMap<String, BTreeMap<String, ExportOrigin>>,
) -> Option<BTreeMap<String, ExportOrigin>> {
    let mut out = BTreeMap::new();
    for m in members {
        if let Some(emap) = exports.get(m) {
            if exports_collide(&out, emap) {
                return None;
            }
            for (k, v) in emap {
                out.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
    }
    Some(out)
}

fn closure_within(
    start: &str,
    scope: &BTreeSet<String>,
    adj: &BTreeMap<String, Vec<String>>,
) -> BTreeSet<String> {
    let mut seen = BTreeSet::new();
    let mut stack = vec![start.to_string()];
    while let Some(u) = stack.pop() {
        if !scope.contains(&u) || !seen.insert(u.clone()) {
            continue;
        }
        if let Some(ns) = adj.get(&u) {
            for v in ns {
                if scope.contains(v) && !seen.contains(v) {
                    stack.push(v.clone());
                }
            }
        }
    }
    seen
}

/// Computes SCCs in deterministic dependency-first topological order (Tarjan).
fn topo_sccs(nodes: &BTreeSet<String>, adj: &BTreeMap<String, Vec<String>>) -> Vec<BTreeSet<String>> {
    struct State<'a> {
        nodes: &'a BTreeSet<String>,
        adj: &'a BTreeMap<String, Vec<String>>,
        next_idx: usize,
        index: HashMap<String, usize>,
        low: HashMap<String, usize>,
        on_stack: HashSet<String>,
        stack: Vec<String>,
        out: Vec<BTreeSet<String>>,
    }
    fn visit(st: &mut State<'_>, u: &str) {
        let idx = st.next_idx;
        st.next_idx += 1;
        st.index.insert(u.to_string(), idx);
        st.low.insert(u.to_string(), idx);
        st.stack.push(u.to_string());
        st.on_stack.insert(u.to_string());
        if let Some(ns) = st.adj.get(u) {
            for v in ns {
                if !st.nodes.contains(v) {
                    continue;
                }
                if !st.index.contains_key(v) {
                    visit(st, v);
                    let lv = st.low[v];
                    if lv < st.low[u] {
                        st.low.insert(u.to_string(), lv);
                    }
                } else if st.on_stack.contains(v) {
                    let iv = st.index[v];
                    if iv < st.low[u] {
                        st.low.insert(u.to_string(), iv);
                    }
                }
            }
        }
        if st.low[u] == idx {
            let mut comp = BTreeSet::new();
            while let Some(w) = st.stack.pop() {
                st.on_stack.remove(&w);
                let done = w == u;
                comp.insert(w);
                if done {
                    break;
                }
            }
            st.out.push(comp);
        }
    }
    let mut st = State {
        nodes,
        adj,
        next_idx: 0,
        index: HashMap::new(),
        low: HashMap::new(),
        on_stack: HashSet::new(),
        stack: Vec::new(),
        out: Vec::new(),
    };
    for n in nodes {
        if !st.index.contains_key(n) {
            visit(&mut st, n);
        }
    }
    st.out
}

/// Packs non-lazy, non-worker `ui/` ES modules into deterministic, acyclic,
/// export-collision-free, content-hashed coarse chunks (`<= MAX_ESM_CHUNK_BYTES`).
/// Unparseable or incompatible modules fall back cleanly to standalone serving.
pub fn pack_ui_chunks(
    sources: &BTreeMap<String, String>,
    opts: &UiPackOptions<'_>,
    existing_keys: &BTreeSet<String>,
) -> PackedUiPlan {
    let lazy_js = opts.lazy_js;
    let mut plan = PackedUiPlan::default();
    let mut parsed: BTreeMap<String, ParsedModule> = BTreeMap::new();
    let mut standalone: BTreeSet<String> = BTreeSet::new();
    let mut candidates: BTreeSet<String> = BTreeSet::new();

    for (path, src) in sources {
        if path.starts_with("ui/gallery/") {
            continue;
        }
        let is_sa = is_ui_standalone_js(path, lazy_js);
        match parse_module(path, src) {
            Ok(pm) => {
                parsed.insert(path.clone(), pm);
                if is_sa {
                    standalone.insert(path.clone());
                } else {
                    candidates.insert(path.clone());
                }
            }
            Err(err) => {
                standalone.insert(path.clone());
                if !is_sa {
                    plan.fallbacks.push(err);
                }
            }
        }
    }

    // Resolve exports and mutability of standalone leaf modules (e.g. sw.js, sse_worker.js).
    let mut sa_exports: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut sa_mutable: BTreeSet<(String, String)> = BTreeSet::new();
    let mut safe_sa_leaves: BTreeSet<String> = BTreeSet::new();
    for path in &standalone {
        let Some(pm) = parsed.get(path) else { continue };
        if !pm.deps.is_empty() {
            continue;
        }
        let mut one = BTreeMap::new();
        one.insert(path.clone(), pm);
        if let Ok(g) = resolve_module_exports(
            &one,
            &|_, s| Err(BundleError::new(path, format!("unexpected dep '{s}'"))),
            &ExternalHints::default(),
        ) {
            if let Some(emap) = g.exports.get(path) {
                let locals: BTreeSet<String> = emap
                    .values()
                    .filter_map(|o| match o {
                        ExportOrigin::Local { local, .. } => Some(local.clone()),
                        _ => None,
                    })
                    .collect();
                if let Ok((_, muts)) = collect_module_mutations(pm, &locals) {
                    for (ename, orig) in emap {
                        if let ExportOrigin::Local { local, .. } = orig {
                            if muts.contains(local) {
                                sa_mutable.insert((path.clone(), ename.clone()));
                            }
                        }
                    }
                    sa_exports.insert(path.clone(), emap.keys().cloned().collect());
                    safe_sa_leaves.insert(path.clone());
                }
            }
        }
    }

    // Alias pure `export * from '<standalone_leaf>'` facades when the target has no
    // `default` export, saving a round trip without packing workers.
    let mut aliases: BTreeMap<String, String> = BTreeMap::new();
    for path in candidates.clone() {
        let Some(spec) = parsed[&path].pure_star_facade.as_deref() else {
            continue;
        };
        let Some(target) = resolve_ui_specifier(&path, spec) else {
            continue;
        };
        if safe_sa_leaves.contains(&target)
            && sa_exports
                .get(&target)
                .is_some_and(|names| !names.iter().any(|n| n == "default"))
        {
            aliases.insert(path.clone(), target);
            candidates.remove(&path);
            safe_sa_leaves.insert(path);
        }
    }

    // Build dependency map and exclude any candidate depending on an unsafe/unparsed
    // standalone module (or missing target) so no packed chunk can cycle through it.
    let mut adj: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for path in &candidates {
        let mut ds = Vec::new();
        for spec in &parsed[path].deps {
            if let Some(t) = resolve_ui_specifier(path, spec) {
                ds.push(t);
            }
        }
        adj.insert(path.clone(), ds);
    }
    loop {
        let bad: Vec<String> = candidates
            .iter()
            .filter(|p| {
                parsed[*p].deps.iter().any(|spec| {
                    let Some(t) = resolve_ui_specifier(p, spec) else {
                        return true;
                    };
                    !candidates.contains(&t) && !safe_sa_leaves.contains(&t)
                })
            })
            .cloned()
            .collect();
        if bad.is_empty() {
            break;
        }
        for p in bad {
            candidates.remove(&p);
        }
    }

    if candidates.len() >= 2 {
        let cand_refs: BTreeMap<String, &ParsedModule> =
            candidates.iter().map(|p| (p.clone(), &parsed[p])).collect();
        let mut all_hints = ExternalHints {
            exports: sa_exports.clone(),
            mutable: sa_mutable.clone(),
            ..ExternalHints::default()
        };
        for (alias, target) in &aliases {
            if let Some(names) = sa_exports.get(target) {
                all_hints.exports.insert(alias.clone(), names.clone());
            }
        }
        let global_graph = resolve_module_exports(
            &cand_refs,
            &|from, spec| {
                let t = resolve_ui_specifier(from, spec)
                    .ok_or_else(|| BundleError::new(from, format!("unresolved '{spec}'")))?;
                if candidates.contains(&t) {
                    Ok(ResolvedTarget::Internal(t))
                } else {
                    let canon = aliases.get(&t).cloned().unwrap_or(t);
                    Ok(ResolvedTarget::External {
                        spec: canon.clone(),
                        source_key: canon,
                    })
                }
            },
            &all_hints,
        );
        match global_graph {
            Ok(graph) => {
                // Compute `effective_extra`: only modules in `opts.extra_js` that NO
                // non-extra candidate transitively imports, so shell chunks never depend
                // on `@imp/components-extra`.
                let mut shell_needed: BTreeSet<String> = BTreeSet::new();
                let mut shell_q: VecDeque<String> = candidates
                    .iter()
                    .filter(|p| !opts.extra_js.contains(&p.as_str()))
                    .cloned()
                    .collect();
                while let Some(cur) = shell_q.pop_front() {
                    if !shell_needed.insert(cur.clone()) {
                        continue;
                    }
                    if let Some(ds) = adj.get(&cur) {
                        for d in ds {
                            if candidates.contains(d) && !shell_needed.contains(d) {
                                shell_q.push_back(d.clone());
                            }
                        }
                    }
                }
                let effective_extra: BTreeSet<String> = candidates
                    .iter()
                    .filter(|p| !shell_needed.contains(*p))
                    .cloned()
                    .collect();

                // Partition into 4 coarse acyclic, collision-free layers:
                //   0 = @imp/theme (ui/theme/*)
                //   1 = @imp/core (ui/core/* + minimal colliding shell component closures)
                //   2 = @imp/components-shell (shell ui/components/* + overflow if needed)
                //   extra_start+ = @imp/components-extra (deferred secondary UI modules)
                let sccs = topo_sccs(&candidates, &adj);
                let (extra_sccs, shell_sccs): (Vec<_>, Vec<_>) = sccs
                    .into_iter()
                    .partition(|scc| scc.iter().all(|u| effective_extra.contains(u)));
                let mut layers: Vec<UiChunkLayer> = vec![
                    (UiLayerKind::Theme, BTreeSet::new(), BTreeMap::new(), 0),
                    (UiLayerKind::Core, BTreeSet::new(), BTreeMap::new(), 0),
                    (UiLayerKind::ComponentsShell, BTreeSet::new(), BTreeMap::new(), 0),
                ];
                let mut node_layer: HashMap<String, usize> = HashMap::new();
                let mut dropped: BTreeSet<String> = BTreeSet::new();
                for (is_extra_phase, phase_sccs) in [(false, shell_sccs), (true, extra_sccs)] {
                    let extra_start = if is_extra_phase {
                        if phase_sccs.is_empty() {
                            continue;
                        }
                        let idx = layers.len();
                        layers.push((
                            UiLayerKind::ComponentsExtra,
                            BTreeSet::new(),
                            BTreeMap::new(),
                            0,
                        ));
                        idx
                    } else {
                        0
                    };
                    for scc in phase_sccs {
                        let Some(scc_exp) = set_exports_union(&scc, &graph.exports) else {
                            dropped.extend(scc);
                            continue;
                        };
                        if scc.iter().any(|u| {
                            adj.get(u)
                                .is_some_and(|ds| ds.iter().any(|d| dropped.contains(d)))
                        }) {
                            dropped.extend(scc);
                            continue;
                        }
                        let mut min_layer = 0usize;
                        for u in &scc {
                            if let Some(ds) = adj.get(u) {
                                for d in ds {
                                    if let Some(&dl) = node_layer.get(d) {
                                        min_layer = min_layer.max(dl);
                                    }
                                }
                            }
                        }
                        let is_theme = scc.iter().all(|u| u.starts_with("ui/theme/"));
                        let is_comp = scc.iter().all(|u| u.starts_with("ui/components/"));
                        let pref = if is_extra_phase {
                            min_layer.max(extra_start)
                        } else if is_theme {
                            min_layer
                        } else if is_comp {
                            min_layer.max(2)
                        } else {
                            min_layer.max(1)
                        };
                        let raw_sz: usize = scc.iter().map(|u| parsed[u].src.len()).sum();
                        let mut chosen = None;
                        for (li, (_, _, lexp, lsz)) in layers.iter().enumerate().skip(pref) {
                            if *lsz + raw_sz <= MAX_ESM_CHUNK_BYTES
                                && !exports_collide(lexp, &scc_exp)
                            {
                                chosen = Some(li);
                                break;
                            }
                        }
                        // Before opening an overflow shell layer for a colliding component,
                        // try promoting its smallest closed dependency slice from layer 2
                        // (`ComponentsShell`) into layer 1 (`Core`) if acyclic & safe.
                        if chosen.is_none() && !is_extra_phase && is_comp {
                            let l2_set = &layers[2].1;
                            let mut move_set = scc.clone();
                            let mut ok_deps = true;
                            for u in &scc {
                                if let Some(ds) = adj.get(u) {
                                    for d in ds {
                                        match node_layer.get(d).copied() {
                                            None | Some(0) | Some(1) => {}
                                            Some(2) => {
                                                move_set.extend(closure_within(d, l2_set, &adj));
                                            }
                                            Some(_) => ok_deps = false,
                                        }
                                    }
                                }
                            }
                            if ok_deps {
                                let move_sz: usize =
                                    move_set.iter().map(|u| parsed[u].src.len()).sum();
                                if layers[1].3 + move_sz <= MAX_ESM_CHUNK_BYTES {
                                    if let Some(mexp) = set_exports_union(&move_set, &graph.exports)
                                    {
                                        if !exports_collide(&layers[1].2, &mexp) {
                                            for m in &move_set {
                                                if layers[2].1.remove(m) {
                                                    layers[2].3 = layers[2]
                                                        .3
                                                        .saturating_sub(parsed[m].src.len());
                                                }
                                                layers[1].1.insert(m.clone());
                                                node_layer.insert(m.clone(), 1);
                                            }
                                            layers[1].3 += move_sz;
                                            for (k, v) in mexp {
                                                layers[1].2.entry(k).or_insert(v);
                                            }
                                            if let Some(rebuilt) =
                                                set_exports_union(&layers[2].1, &graph.exports)
                                            {
                                                layers[2].2 = rebuilt;
                                            }
                                            continue;
                                        }
                                    }
                                }
                            }
                        }
                        let overflow_kind = if is_extra_phase {
                            UiLayerKind::ComponentsExtra
                        } else {
                            UiLayerKind::ComponentsShell
                        };
                        let li = chosen.unwrap_or_else(|| {
                            let idx = layers.len();
                            layers.push((overflow_kind, BTreeSet::new(), BTreeMap::new(), 0));
                            idx
                        });
                        for u in &scc {
                            layers[li].1.insert(u.clone());
                            node_layer.insert(u.clone(), li);
                        }
                        for (k, v) in scc_exp {
                            layers[li].2.entry(k).or_insert(v);
                        }
                        layers[li].3 += raw_sz;
                    }
                }

                // Pack layers in dependency order so later layers import earlier chunk paths.
                let mut hints = all_hints;
                for (m, emap) in &graph.exports {
                    hints.exports.insert(m.clone(), emap.keys().cloned().collect());
                }
                let mut shell_seq = 0usize;
                let mut extra_seq = 0usize;
                for (kind, members, _, _) in layers {
                    if members.len() < 2 {
                        continue;
                    }
                    let next_comp = |seq: &mut usize, base: &str, alias: &'static str| {
                        let n = *seq;
                        *seq += 1;
                        if n == 0 {
                            ("ui/components", base.to_string(), Some(alias))
                        } else {
                            ("ui/components", format!("{base}-{n}"), None)
                        }
                    };
                    let (dir, stem, entry_alias) = match kind {
                        UiLayerKind::Theme => ("ui/theme", "chunk-theme".into(), Some("@imp/theme")),
                        UiLayerKind::Core => ("ui/core/host", "chunk-core".into(), Some("@imp/core")),
                        UiLayerKind::ComponentsShell => {
                            next_comp(&mut shell_seq, "chunk-components-shell", "@imp/components-shell")
                        }
                        UiLayerKind::ComponentsExtra => {
                            next_comp(&mut extra_seq, "chunk-components-extra", "@imp/components-extra")
                        }
                    };
                    let preamble = (kind == UiLayerKind::ComponentsExtra && opts.has_extra_css)
                        .then_some(EXTRA_CSS_PREAMBLE);
                    let probe_path = format!("{dir}/{stem}.js");
                    let mod_refs: BTreeMap<String, &ParsedModule> =
                        members.iter().map(|m| (m.clone(), &parsed[m])).collect();
                    let roots: Vec<String> = members.iter().cloned().collect();
                    let req = PackChunkReq {
                        chunk_path: &probe_path,
                        modules: &mod_refs,
                        roots: &roots,
                        export_mode: ChunkExportMode::AllMembers,
                        hints: &hints,
                        max_bytes: MAX_ESM_CHUNK_BYTES,
                        preamble,
                    };
                    let packed = pack_chunk(&req, |from, spec| {
                        let t = resolve_ui_specifier(from, spec).ok_or_else(|| {
                            BundleError::new(from, format!("unresolved '{spec}'"))
                        })?;
                        if members.contains(&t) {
                            return Ok(ResolvedTarget::Internal(t));
                        }
                        let canon = aliases.get(&t).cloned().unwrap_or_else(|| t.clone());
                        let target_path = plan
                            .module_map
                            .get(&canon)
                            .cloned()
                            .unwrap_or_else(|| canon.clone());
                        Ok(ResolvedTarget::External {
                            spec: relative_posix(&probe_path, &target_path),
                            source_key: canon,
                        })
                    });
                    match packed {
                        Ok(chunk) => {
                            let logical = format!("{dir}/{stem}-{}.js", chunk.sha16);
                            if existing_keys.contains(&logical) {
                                plan.fallbacks
                                    .push(BundleError::new(logical, "chunk path collides"));
                                continue;
                            }
                            for m in &members {
                                if let Some(emap) = graph.exports.get(m) {
                                    for ename in emap.keys() {
                                        if chunk.mutable_exports.contains(ename) {
                                            hints.mutable.insert((m.clone(), ename.clone()));
                                        }
                                    }
                                }
                                plan.module_map.insert(m.clone(), logical.clone());
                                plan.replaced_modules.insert(m.clone());
                            }
                            if let Some(alias) = entry_alias {
                                plan.entry_aliases.insert(alias.to_string(), logical.clone());
                            }
                            plan.chunks.insert(logical, chunk);
                        }
                        Err(err) => plan.fallbacks.push(err),
                    }
                }
            }
            Err(err) => plan.fallbacks.push(err),
        }
    }

    for (alias, target) in aliases {
        plan.module_map.insert(alias.clone(), target);
        plan.replaced_modules.insert(alias);
    }

    let mut sig = Sha256::new();
    sig.update(ESM_PACK_VERSION.as_bytes());
    sig.update(b"\0");
    for (lp, ch) in &plan.chunks {
        sig.update(lp.as_bytes());
        sig.update(b"\0");
        sig.update(ch.sha256);
    }
    for (k, v) in &plan.module_map {
        sig.update(k.as_bytes());
        sig.update(b"=");
        sig.update(v.as_bytes());
        sig.update(b"\n");
    }
    plan.signature = hex::encode(&sig.finalize()[..8]);
    plan
}

/// Result of packing a single first-party plugin's eager `ui/dist/` ESM closure.
#[derive(Debug, Clone)]
pub struct PackedPluginPlan {
    /// Deterministic 16-hex SHA-256 distinct from `raw_tree_sha16`.
    pub packed_sha16: String,
    /// Overridden `ui/dist/...` entries served under `packed_sha16`.
    pub chunks: BTreeMap<String, PackedChunk>,
    /// Eager `ui/dist/...` modules absorbed into `chunks` (omitted from `assetUrls`
    /// unless also present as a key in `chunks`).
    pub inlined: BTreeSet<String>,
}

fn resolve_plugin_rel(from: &str, spec: &str) -> Option<String> {
    if !spec.starts_with("./") && !spec.starts_with("../") {
        return None;
    }
    let mut r = resolve_relative_posix(from, spec)?;
    if !r.ends_with(".js") && !r.ends_with(".mjs") {
        r.push_str(".js");
    }
    Some(r)
}

/// Packs a first-party plugin's eager `ui/dist/{boot,index}.js` closure into a
/// single immutable chunk (`<= MAX_ESM_CHUNK_BYTES`), keeping dynamically-only
/// imported modules out of the eager chunk and rewriting any lazy module that
/// statically shares an eager module so every module evaluates strictly once.
/// Returns `Ok(None)` when the eager closure has fewer than 2 modules.
pub fn pack_plugin_chunks(
    raw_tree_sha16: &str,
    dist_js: &BTreeMap<String, &str>,
) -> Result<Option<PackedPluginPlan>, BundleError> {
    let has_boot = dist_js.contains_key("ui/dist/boot.js");
    let has_index = dist_js.contains_key("ui/dist/index.js");
    let primary = if has_boot {
        "ui/dist/boot.js"
    } else if has_index {
        "ui/dist/index.js"
    } else {
        return Ok(None);
    };
    if dist_js.len() < 2 {
        return Ok(None);
    }

    let mut parsed: BTreeMap<String, ParsedModule> = BTreeMap::new();
    for (rel, src) in dist_js {
        parsed.insert(rel.clone(), parse_module(rel, src)?);
    }

    let mut eager = BTreeSet::new();
    let mut queue = VecDeque::new();
    queue.push_back(primary.to_string());
    while let Some(u) = queue.pop_front() {
        if !eager.insert(u.clone()) {
            continue;
        }
        for spec in &parsed[&u].deps {
            if let Some(t) = resolve_plugin_rel(&u, spec) {
                if !parsed.contains_key(&t) {
                    return Err(BundleError::new(&u, format!("missing relative import '{spec}'")));
                }
                if !eager.contains(&t) {
                    queue.push_back(t);
                }
            }
        }
    }
    if eager.len() < 2 {
        return Ok(None);
    }

    let eager_refs: BTreeMap<String, &ParsedModule> =
        eager.iter().map(|k| (k.clone(), &parsed[k])).collect();
    let eager_hints = ExternalHints {
        allow_unknown_star: true,
        ..ExternalHints::default()
    };
    let resolve_eager = |from: &str, spec: &str| -> Result<ResolvedTarget, BundleError> {
        if spec.starts_with("./") || spec.starts_with("../") {
            let t = resolve_plugin_rel(from, spec)
                .ok_or_else(|| BundleError::new(from, format!("invalid relative '{spec}'")))?;
            if eager.contains(&t) {
                Ok(ResolvedTarget::Internal(t))
            } else {
                Ok(ResolvedTarget::External {
                    spec: relative_posix(primary, &t),
                    source_key: t,
                })
            }
        } else {
            Ok(ResolvedTarget::External {
                spec: spec.to_string(),
                source_key: spec.to_string(),
            })
        }
    };
    let eager_graph = resolve_module_exports(&eager_refs, &resolve_eager, &eager_hints)?;

    let index_in_boot = has_boot && has_index && eager.contains("ui/dist/index.js");
    let mut entries = vec![primary.to_string()];
    if index_in_boot {
        entries.push("ui/dist/index.js".to_string());
    }
    let mut entry_exports: BTreeMap<String, ExportOrigin> = BTreeMap::new();
    for e in &entries {
        if let Some(emap) = eager_graph.exports.get(e) {
            for (k, v) in emap {
                entry_exports.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
    }

    // Collect shared eager bindings imported by non-eager (lazy) plugin modules.
    let mut lazy_to_rewrite: BTreeSet<String> = BTreeSet::new();
    let mut needed_shared: BTreeSet<(String, String)> = BTreeSet::new();
    let mut lazy_hints = ExternalHints {
        allow_unknown_star: true,
        ..ExternalHints::default()
    };
    for (rel, pm) in &parsed {
        if eager.contains(rel) {
            continue;
        }
        for di in &pm.dyn_imports {
            if let DynImportArg::Literal(spec) = &di.arg {
                if let Some(t) = resolve_plugin_rel(rel, spec) {
                    if eager.contains(&t)
                        && t != primary
                        && !(index_in_boot && t == "ui/dist/index.js")
                    {
                        return Err(BundleError::new(
                            rel,
                            format!("lazy dynamic import of eager module '{t}'"),
                        ));
                    }
                }
            }
        }
        let mut touches_eager = false;
        for dep in &pm.deps {
            if let Some(t) = resolve_plugin_rel(rel, dep) {
                if eager.contains(&t) {
                    touches_eager = true;
                }
            }
        }
        if !touches_eager {
            continue;
        }
        lazy_to_rewrite.insert(rel.clone());
        let mut star_targets = Vec::new();
        for imp in &pm.imports {
            if let Some(t) = resolve_plugin_rel(rel, &imp.spec).filter(|t| eager.contains(t)) {
                match &imp.kind {
                    ImportKind::Named(r) => {
                        needed_shared.insert((t, r.clone()));
                    }
                    ImportKind::Namespace => star_targets.push(t),
                }
            }
        }
        for exp in &pm.exports {
            match exp {
                ExportItem::Reexport {
                    spec, remote_name, ..
                } => {
                    if let Some(t) = resolve_plugin_rel(rel, spec).filter(|t| eager.contains(t)) {
                        needed_shared.insert((t, remote_name.clone()));
                    }
                }
                ExportItem::ReexportNs { spec, .. } | ExportItem::Star { spec } => {
                    if let Some(t) = resolve_plugin_rel(rel, spec).filter(|t| eager.contains(t)) {
                        star_targets.push(t);
                    }
                }
                ExportItem::Local { .. } => {}
            }
        }
        for target in star_targets {
            if eager_graph.unknown_stars.contains_key(&target) {
                return Err(BundleError::new(rel, "lazy star import of open eager module"));
            }
            if let Some(emap) = eager_graph.exports.get(&target) {
                lazy_hints
                    .exports
                    .insert(target.clone(), emap.keys().cloned().collect());
                for k in emap.keys() {
                    needed_shared.insert((target.clone(), k.clone()));
                }
            }
        }
    }

    let mut extras = Vec::new();
    let mut shared_seq = 0usize;
    for (emod, remote) in &needed_shared {
        let Some(orig) = eager_graph.exports.get(emod).and_then(|m| m.get(remote)) else {
            return Err(BundleError::new(
                emod,
                format!("missing shared export '{remote}'"),
            ));
        };
        if entry_exports.get(remote) == Some(orig) {
            continue;
        }
        let mut alias = format!("__imp_s_{shared_seq}");
        while entry_exports.contains_key(&alias) {
            shared_seq += 1;
            alias = format!("__imp_s_{shared_seq}");
        }
        shared_seq += 1;
        entry_exports.insert(alias.clone(), orig.clone());
        extras.push((alias.clone(), emod.clone(), remote.clone()));
        lazy_hints
            .aliases
            .insert((emod.clone(), remote.clone()), alias);
    }

    let mut primary_chunk = pack_chunk(
        &PackChunkReq {
            chunk_path: primary,
            modules: &eager_refs,
            roots: &[primary.to_string()],
            export_mode: ChunkExportMode::Entries { entries, extras },
            hints: &eager_hints,
            max_bytes: MAX_ESM_CHUNK_BYTES,
            preamble: None,
        },
        resolve_eager,
    )?;
    // Point plugin chunk source maps at the immutable unpacked `raw_tree_sha16` files so
    // even `boot.js` / `index.js` resolve to their original member instead of the bundle.
    primary_chunk.source_map_sources = primary_chunk
        .members
        .iter()
        .map(|m| format!("../../../{raw_tree_sha16}/{m}"))
        .collect();
    for (emod, remote) in &needed_shared {
        let emitted = lazy_hints
            .aliases
            .get(&(emod.clone(), remote.clone()))
            .unwrap_or(remote);
        if primary_chunk.mutable_exports.contains(emitted) {
            lazy_hints.mutable.insert((emod.clone(), remote.clone()));
        }
    }

    let mut chunks = BTreeMap::new();
    chunks.insert(primary.to_string(), primary_chunk);

    // When `boot.js` absorbed `index.js`, emit a tiny exact-export shim at
    // `ui/dist/index.js` so later `import(entryUrl)` shares the single live instance.
    if index_in_boot {
        let mut shim = String::new();
        let idx_exports: Vec<String> = eager_graph
            .exports
            .get("ui/dist/index.js")
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        if idx_exports.is_empty() {
            shim.push_str("import'./boot.js';\n");
        } else {
            shim.push_str("export{");
            shim.push_str(&idx_exports.join(","));
            shim.push_str("}from'./boot.js';\n");
        }
        if let Some(us) = eager_graph.unknown_stars.get("ui/dist/index.js") {
            for s in us {
                shim.push_str(&format!("export*from{};\n", js_quote(s)));
            }
        }
        let bytes = shim.into_bytes();
        let sha256: [u8; 32] = Sha256::digest(&bytes).into();
        chunks.insert(
            "ui/dist/index.js".to_string(),
            PackedChunk {
                sha16: hex::encode(&sha256[..8]),
                sha256,
                bytes,
                members: vec!["ui/dist/index.js".to_string()],
                external_imports: vec!["./boot.js".to_string()],
                source_map_sources: vec![format!("../../../{raw_tree_sha16}/ui/dist/index.js")],
                source_map_mappings: "AAAA".to_string(),
                #[cfg(test)]
                exports: idx_exports,
                mutable_exports: BTreeSet::new(),
            },
        );
    }

    for rel in &lazy_to_rewrite {
        let mut one = BTreeMap::new();
        one.insert(rel.clone(), &parsed[rel]);
        let mut rewritten = pack_chunk(
            &PackChunkReq {
                chunk_path: rel,
                modules: &one,
                roots: std::slice::from_ref(rel),
                export_mode: ChunkExportMode::Entries {
                    entries: vec![rel.clone()],
                    extras: Vec::new(),
                },
                hints: &lazy_hints,
                max_bytes: MAX_ESM_CHUNK_BYTES,
                preamble: None,
            },
            |from, spec| {
                if spec.starts_with("./") || spec.starts_with("../") {
                    let t = resolve_plugin_rel(from, spec).ok_or_else(|| {
                        BundleError::new(from, format!("invalid relative '{spec}'"))
                    })?;
                    if eager.contains(&t) {
                        Ok(ResolvedTarget::External {
                            spec: relative_posix(rel, primary),
                            source_key: t,
                        })
                    } else {
                        Ok(ResolvedTarget::External {
                            spec: spec.to_string(),
                            source_key: t,
                        })
                    }
                } else {
                    Ok(ResolvedTarget::External {
                        spec: spec.to_string(),
                        source_key: spec.to_string(),
                    })
                }
            },
        )?;
        let up = "../".repeat(rel.matches('/').count() + 1);
        rewritten.source_map_sources = rewritten
            .members
            .iter()
            .map(|m| format!("{up}{raw_tree_sha16}/{m}"))
            .collect();
        chunks.insert(rel.clone(), rewritten);
    }

    let mut h = Sha256::new();
    h.update(ESM_PACK_VERSION.as_bytes());
    h.update(b"\0");
    h.update(raw_tree_sha16.as_bytes());
    h.update(b"\0");
    for (rel, ch) in &chunks {
        h.update(rel.as_bytes());
        h.update(b"\0");
        h.update(ch.sha256);
    }
    let packed_sha16 = hex::encode(&h.finalize()[..8]);
    if packed_sha16 == raw_tree_sha16 {
        return Err(BundleError::new(primary, "packed hash collision"));
    }
    Ok(Some(PackedPluginPlan {
        packed_sha16,
        chunks,
        inlined: eager,
    }))
}

#[cfg(test)]
#[path = "esm_bundle_test.rs"]
mod tests;
