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
    Actor { via: keelson_core::auth::Via::Screen, client: None, owner: Some("root".into()), name: "root".into(), scope: Scope::Owner, roles: vec![], all_data: true, key: false }
}

/// A signed-in person with these contract roles.
pub fn who(name: &str, roles: &[&str]) -> Actor {
    Actor { via: keelson_core::auth::Via::Screen, client: None, owner: Some(name.into()), name: name.into(), scope: Scope::Use, roles: roles.iter().map(ToString::to_string).collect(), all_data: false, key: false }
}

/// Deterministic test generator; no dependency or global random state.
pub struct SplitMix64(u64);
pub fn rng(seed: u64) -> SplitMix64 { SplitMix64(seed) }
impl SplitMix64 {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E3779B97F4A7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
        z ^ (z >> 31)
    }
    pub fn below(&mut self, n: usize) -> usize { (self.next() % n as u64) as usize }
    pub fn pick<'a, T>(&mut self, values: &'a [T]) -> &'a T { &values[self.below(values.len())] }
    pub fn chance(&mut self, percent: usize) -> bool { self.below(100) < percent }
}

pub fn pg(contract: &str) -> Option<(Db, Value)> {
    let Some(guard) = crate::migrate_tests::PgDb::new("lists") else {
        eprintln!("skipped: set KEELSON_TEST_POSTGRES (or KEELSON_TEST_PG_URL)");
        return None;
    };
    let db = backends::open(&guard.url).unwrap();
    // Test worker teardown drops these databases after their connections.
    PG_DATABASES.with(|v| v.borrow_mut().push(guard));
    let c = changes::parse_and_check(contract).unwrap_or_else(|e| panic!("{e:?}"));
    keelson_core::ensure_tables(&db, &c).unwrap();
    keelson_engine::set_clock(Some(keelson_engine::Clock { now_ms: 1_795_982_400_000, offset_min: 480 }));
    Some((db, c))
}

pub fn insert_raw(db: &Db, ent: &str, id: &str, created: Option<&str>, updated: Option<&str>, data: &str) {
    db.execute(&format!("INSERT INTO \"{ent}\" (id, version, created_at, updated_at, data) VALUES (?1, 1, ?2, ?3, ?4)"), keelson_core::params![id, created, updated, data]).unwrap();
}

thread_local! {
    static PG_DATABASES: std::cell::RefCell<Vec<crate::migrate_tests::PgDb>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Preserve connection options while accepting a server or database URL.
pub fn pg_urls(base: &str, name: &str) -> (String, String) {
    let (address, options) = base.split_once('?').unwrap_or((base, "sslmode=disable"));
    let authority_start = address.find("://").map_or(0, |i| i + 3);
    let end = address[authority_start..].find('/').map_or(address.len(), |i| authority_start + i);
    let server = &address[..end];
    let admin = if address[end..].trim_matches('/').is_empty() { format!("{server}/postgres") } else { address.trim_end_matches('/').into() };
    (format!("{admin}?{options}"), format!("{server}/{name}?{options}"))
}

#[test]
fn postgres_base_and_full_urls_preserve_options() {
    for base in ["postgres://u:p@localhost:5432", "postgres://u:p@localhost:5432/", "postgres://u:p@localhost:5432/postgres"] {
        assert_eq!(pg_urls(base, "test"), ("postgres://u:p@localhost:5432/postgres?sslmode=disable".into(), "postgres://u:p@localhost:5432/test?sslmode=disable".into()));
    }
    assert_eq!(pg_urls("postgres://u@host/db?sslmode=require", "test"), ("postgres://u@host/db?sslmode=require".into(), "postgres://u@host/test?sslmode=require".into()));
}

/// Runs every automation run that is due, until none is.
pub fn run_all(app: &keelson_core::App) {
    for _ in 0..100 {
        let s = keelson_core::automations::run_due(app, 100, 60_000);
        if s.ran == 0 || !s.more {
            break;
        }
    }
}
