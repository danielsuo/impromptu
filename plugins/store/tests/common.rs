#![allow(dead_code)]

use impromptu_store::{
    Caller, CommitOp, CommitResult, Handle, Node, NodePutReq, StoreBackend, StoreEvent, StoreRead,
    StoreReadResult,
};
#[cfg(feature = "sqlite")]
use impromptu_store::{SqliteBackend, Store};
use serde_json::Value;
#[cfg(feature = "sqlite")]
use std::path::Path;
#[cfg(feature = "sqlite")]
use std::sync::{atomic::AtomicI64, atomic::Ordering, Arc};

macro_rules! rb {
    ($b:expr, $r:expr, $p:ident) => {{
        let StoreReadResult::$p(v) = $b.read($r).unwrap() else { panic!() };
        v
    }};
}
#[cfg(feature = "sqlite")]
pub fn mem() -> Store {
    impromptu_store::open_sqlite_in_memory().unwrap()
}
pub fn cal(s: &str) -> Caller {
    Caller::new(s)
}
pub fn cas<T: std::fmt::Debug>(r: Result<T, String>) {
    assert!(r.unwrap_err().contains("CAS conflict"));
}
pub fn node_req(id: Option<&str>, body: Value, expected_version: Option<u64>) -> NodePutReq {
    NodePutReq { id: id.map(str::to_string), tags: Vec::new(), body, expected_version }
}
#[cfg(feature = "sqlite")]
pub fn clocked(p: Option<&Path>, init: i64) -> (Arc<SqliteBackend>, Arc<AtomicI64>) {
    let clk = Arc::new(AtomicI64::new(init));
    let c = Arc::clone(&clk);
    let f = Arc::new(move || c.load(Ordering::SeqCst));
    let b =
        p.map_or_else(SqliteBackend::open_in_memory, SqliteBackend::open).unwrap().with_clock(f);
    (Arc::new(b), clk)
}
pub fn read_node(b: &dyn StoreBackend, id: &str) -> Option<Node> {
    rb!(b, StoreRead::Node { id: id.into() }, Node)
}
pub fn read_events(b: &dyn StoreBackend, since: u64, limit: Option<usize>) -> Vec<StoreEvent> {
    rb!(b, StoreRead::EventsSince { since_seq: since, limit }, Events)
}
pub fn hs(items: &[&str]) -> Vec<Handle> {
    items.iter().map(|s| Handle::parse(s).unwrap()).collect()
}
pub fn commit1(b: &dyn StoreBackend, op: CommitOp) -> CommitResult {
    b.commit(&[], &[op]).unwrap()
}
pub fn c_node(id: &str, owner: &str, body: Value) -> CommitOp {
    CommitOp::PutNode { id: Some(id.into()), tags: Vec::new(), owner: owner.into(), body }
}
pub fn c_event(kind: &str, actor: &str, target: &str, payload: Value) -> CommitOp {
    CommitOp::EmitEvent { kind: kind.into(), actor: actor.into(), target: target.into(), payload }
}
#[cfg(feature = "sqlite")]
pub fn run_clocked(f: impl Fn(&dyn StoreBackend, &AtomicI64)) {
    let dir = tempfile::tempdir().unwrap();
    for p in [Some(dir.path().join("clocked.db").as_path()), None] {
        let (b, clk) = clocked(p, 1_000_000);
        f(&*b, &clk);
    }
}
