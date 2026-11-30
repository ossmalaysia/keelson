//! Shared helpers for the end-to-end tests on a real SQLite database.
use crate::backends;
use keelson_core::auth::{Actor, Scope};
use keelson_core::changes;
use keelson_core::db::Db;
use serde_json::Value;

/// An in-memory database with the contract's tables, and a fixed clock:
/// 2026-11-30 04:00 at +08:00.
pub fn open(contract: &str) -> (Db, Value) {
    let db = backends::open(":memory:").unwrap();
    let c = changes::parse_and_check(contract).unwrap_or_else(|e| panic!("{:?}", e));
    keelson_core::ensure_tables(&db, &c).unwrap();
    keelson_engine::set_clock(Some(keelson_engine::Clock { now_ms: 1_795_982_400_000, offset_min: 480 }));
    (db, c)
}

/// An admin: sees and may do everything.
pub fn root() -> Actor {
    Actor { name: "root".into(), scope: Scope::Owner, roles: vec![], all_data: true, key: false }
}

/// A signed-in person with these contract roles.
pub fn who(name: &str, roles: &[&str]) -> Actor {
    Actor { name: name.into(), scope: Scope::Use, roles: roles.iter().map(ToString::to_string).collect(), all_data: false, key: false }
}
