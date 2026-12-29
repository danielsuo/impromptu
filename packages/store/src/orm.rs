//! Minimal domain-free typed data primitives: table ORM ([`TableSchema`], [`StoreRecord`]),
//! typed graph contracts ([`NodeKind`], [`EdgeKind`], [`TypedNode`], [`TypedEdge`],
//! [`NodeSchema`], [`EdgeSchema`]), and the zero-I/O [`GraphSchemaRegistry`] canonically
//! re-exported from [`impromptu_core::state`].

#[doc(hidden)]
pub use impromptu_core::state::orm::__macro_support;
pub(crate) use impromptu_core::state::orm::{prepare_typed_node, validated_typed_edge_kind};
pub use impromptu_core::state::{
    canonical_status_tag, is_builtin_store_table, is_known_node_kind_tag,
    namespace_sibling_kind_tag, register_known_node_kinds, register_typed_edge_into,
    register_typed_node_into, validate_node_kind, validate_non_empty_edge_kind,
    validate_sql_ident, ActorHandleKind, ColDef, ColSpec, ColType, DeletedRowRef,
    EdgeBackfillReport, EdgeBackfillRule, EdgeKind, EdgeSchema, FieldType, Filter, FilterOp,
    FromSqlVal, GraphSchemaRegistry, GraphSchemaSink, GraphValidationIssue, GraphValidationReport,
    IndexDef, IndexSpec, NodeKind, NodeSchema, OrderBy, RowData, SqlVal, StoreRecord, TableQuery,
    TableRowResult, TableSchema, TableSpec, TypedEdge, TypedEdgeRecord, TypedNode, VersionedNode,
    VersionedRow, GRAPH_KIND_PATTERN, MAX_GRAPH_KIND_LEN, TOPIC_TAG_PREFIX,
};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::sync::{Arc, RwLock};

/// Optional registration contract for plugins declaring [`NodeSchema`]s and [`EdgeSchema`]s on a
/// [`GraphSchemaRegistry`] without installing extra `store.commit.before` hooks.
pub trait GraphSchemaProvider {
    fn register_graph_schemas(&self, registry: &mut GraphSchemaRegistry) -> Result<(), String>;
}

/// Adapts a pure [`impromptu_core::state::GraphSchemaProvider`] to [`GraphSchemaProvider`].
#[derive(Debug, Clone, Copy, Default)]
pub struct CoreSchemaProvider<T>(pub T);

impl<T: impromptu_core::state::GraphSchemaProvider> GraphSchemaProvider for CoreSchemaProvider<T> {
    fn register_graph_schemas(&self, registry: &mut GraphSchemaRegistry) -> Result<(), String> {
        self.0.register_graph_schemas(registry)
    }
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
