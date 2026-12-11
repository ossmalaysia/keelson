//! Records a move makes (`creates:` on a transition), end to end on a real
//! SQLite database: a pick confirmed by one save posts its stock movement, a
//! refused movement refuses the move, an approved count posts one movement per
//! line with a variance (its own lock does not stop them; every other lock
//! does), and the contract check catches mistakes.
use crate::test_support::{self, root, who};
use keelson_core::auth::Actor;
use keelson_core::db::Db;
use keelson_core::{changes, handle};
use serde_json::{json, Value};

pub const CONTRACT: &str = r#"
app: { name: stock, timezone: "+08:00" }
roles:
  picker: { title: Picker }
  boss: { title: Boss }
entities:
  Bin:
    fields:
      code: { type: text, required: true }
      cost: { type: money, read: [boss] }
    computed:
      on_hand: { type: number, rollup: { entity: Movement, via: bin, op: sum, field: qty } }
      reserved: { type: number, rollup: { entity: Pick, via: bin, op: sum, field: qty, where: "status == 'OPEN'" } }
    invariants:
      - { id: no_negative, expr: "on_hand >= 0", message: "Not enough stock in this bin" }
      - { id: no_over_allocation, expr: "reserved <= on_hand", message: "More is reserved than the bin holds" }
    access:
      - { roles: [picker, boss], allow: [read, create, update] }
  Movement:
    fields:
      number: { type: text, numbering: { pattern: "MV-{seq:3}" } }
      bin: { type: ref, entity: Bin, required: true, part_of: true }
      qty: { type: number, required: true }
      kind: { type: enum, values: [IN, PICK, COUNT], required: true }
      pick: { type: ref, entity: Pick, part_of: true }
      count_line: { type: ref, entity: CountLine, part_of: true }
      note: { type: text }
      value: { type: money }
    access:
      - { roles: [picker, boss], allow: [read, create] }
  Pick:
    fields:
      bin: { type: ref, entity: Bin, required: true }
      qty: { type: number, required: true }
      picked_qty: { type: number }
      status: { type: enum, values: [OPEN, PICKED], default: OPEN }
    access:
      - { roles: [picker, boss], allow: [read, create, update] }
    lifecycle:
      field: status
      initial: OPEN
      states: [OPEN, PICKED]
      terminal: [PICKED]
      lock_terminal: true
      transitions:
        - name: confirm
          from: [OPEN]
          to: PICKED
          inputs: [picked_qty]
          guard: "picked_qty > 0 && picked_qty <= qty"
          creates:
            - entity: Movement
              data: { bin: "bin", qty: "-picked_qty", kind: "'PICK'", pick: "id" }
  Count:
    fields:
      status: { type: enum, values: [COUNTING, SUBMITTED, POSTED], default: COUNTING }
    access:
      - { roles: [picker, boss], allow: [read, create, update] }
    lifecycle:
      field: status
      initial: COUNTING
      states: [COUNTING, SUBMITTED, POSTED]
      terminal: [POSTED]
      lock_terminal: true
      lock_states: [SUBMITTED]
      transitions:
        - { name: submit, from: [COUNTING], to: SUBMITTED }
        - name: post
          from: [SUBMITTED]
          to: POSTED
          creates:
            - entity: Movement
              for_each: { entity: CountLine, via: count, where: "variance != 0" }
              data: { bin: "bin", qty: "variance", kind: "'COUNT'", count_line: "id", note: "bin.code" }
  CountLine:
    fields:
      count: { type: ref, entity: Count, required: true, part_of: true }
      bin: { type: ref, entity: Bin, required: true }
      counted: { type: number, required: true }
    computed:
      variance: { type: number, expr: "counted - bin.on_hand" }
    access:
      - { roles: [picker, boss], allow: [read, create, update] }
"#;

/// A database with `CONTRACT` (or a variant), and the calls these tests make.
struct Stock {
    db: Db,
    c: Value,
}

type Refusal = (u16, String, String);

impl Stock {
    fn new(src: &str) -> Self {
        let (db, c) = test_support::open(src);
        Stock { db, c }
    }
    fn send(&self, a: &Actor, method: &str, path: &str, body: Value) -> Result<Value, Refusal> {
        handle(&self.db, &self.c, a, method, &format!("/api/v1/{}", path), &body.to_string()).map(|(_, r)| r).map_err(|e| (e.0, e.1.to_string(), e.2))
    }
    fn make(&self, ent: &str, body: Value) -> String {
        self.send(&root(), "POST", &format!("records/{}", ent), body).unwrap_or_else(|e| panic!("{} {:?}", ent, e))["id"].as_str().unwrap().to_string()
    }
    /// A bin holding `qty`.
    fn bin(&self, code: &str, qty: i64) -> String {
        let b = self.make("Bin", json!({"code": code, "cost": 5}));
        self.make("Movement", json!({"bin": b, "qty": qty, "kind": "IN"}));
        b
    }
    /// A movement made directly, as `a`.
    fn movement(&self, a: &Actor, body: Value) -> Result<Value, Refusal> {
        self.send(a, "POST", "records/Movement", body)
    }
    /// Confirms pick `p`, as `a`, with one save.
    fn confirm(&self, a: &Actor, p: &str, picked: f64) -> Result<Value, Refusal> {
        self.send(a, "PATCH", &format!("records/Pick/{}", p), json!({"status": "PICKED", "picked_qty": picked}))
    }
    fn movements(&self) -> Vec<Value> {
        self.send(&root(), "GET", "records/Movement?sort=number", json!({})).unwrap()["items"].as_array().unwrap().clone()
    }
    fn on_hand(&self, bin: &str) -> f64 {
        self.send(&root(), "GET", &format!("records/Bin/{}", bin), json!({})).unwrap()["on_hand"].as_f64().unwrap()
    }
    fn status(&self, ent: &str, id: &str) -> Value {
        self.send(&root(), "GET", &format!("records/{}/{}", ent, id), json!({})).unwrap()["status"].clone()
    }
    /// A new pick of `qty` from `bin` confirmed in one batch, as root.
    fn pick_in_a_batch(&self, bin: &str, qty: f64) -> Result<(u16, Value), keelson_core::ApiErr> {
        let ops = json!({"operations": [
            {"method": "POST", "path": "/api/v1/records/Pick", "body": {"bin": bin, "qty": qty}, "ref": "p"},
            {"method": "PATCH", "path": "/api/v1/records/Pick/$p.id", "body": {"status": "PICKED", "picked_qty": qty}}]});
        keelson_core::parts::batch(&self.db, &self.c, &root(), &ops.to_string())
    }
}

#[test]
fn a_pick_confirmed_by_one_save_posts_its_movement() {
    let s = Stock::new(CONTRACT);
    let pak = who("pak", &["picker"]);
    let b = s.bin("A-01", 10);
    // the pick reserves all ten; the movement only passes once the pick no longer does
    let p = s.make("Pick", json!({"bin": b, "qty": 10}));
    assert_eq!(s.confirm(&pak, &p, 10.0).unwrap()["status"], "PICKED");
    let mv = s.movements();
    assert_eq!(mv.len(), 2);
    assert_eq!((mv[1]["qty"].as_f64(), mv[1]["kind"].as_str(), mv[1]["pick"].as_str()), (Some(-10.0), Some("PICK"), Some(p.as_str())));
    assert_eq!(mv[1]["number"], "MV-002", "an ordinary create: numbered");
    assert_eq!(s.on_hand(&b), 0.0);
    // the pick is now locked, and so are its movements: no second posting
    let e = s.movement(&pak, json!({"bin": b, "qty": -1, "kind": "PICK", "pick": p})).unwrap_err();
    assert_eq!(e.0, 409, "{}", e.2);
}

#[test]
fn a_refused_movement_refuses_the_move() {
    let s = Stock::new(CONTRACT);
    let b = s.bin("A-01", 5);
    // a pick for more than the bin holds (a pick is not a part of its bin, so making it passes)
    let p = s.make("Pick", json!({"bin": b, "qty": 8}));
    let e = s.confirm(&root(), &p, 8.0).unwrap_err();
    assert_eq!((e.0, e.1.as_str()), (422, "invariant_failed"), "{}", e.2);
    assert!(e.2.contains("the move confirm could not make its Movement") && e.2.contains("Not enough stock in this bin"), "{}", e.2);
    assert_eq!(s.movements().len(), 1, "nothing kept");
    assert_eq!(s.status("Pick", &p), "OPEN", "the move is not kept either");
}

#[test]
fn an_approved_count_posts_one_movement_per_line_with_a_variance() {
    let s = Stock::new(CONTRACT);
    let bins = [s.bin("A-01", 10), s.bin("A-02", 4), s.bin("A-03", 7)];
    let cnt = s.make("Count", json!({}));
    let lines: Vec<String> = bins.iter().zip([8, 4, 9]).map(|(bn, n)| s.make("CountLine", json!({"count": cnt, "bin": bn, "counted": n}))).collect();
    let path = format!("records/Count/{}", cnt);
    s.send(&root(), "PATCH", &path, json!({"status": "SUBMITTED"})).unwrap();
    // SUBMITTED is locked: a movement on its line is refused, except from its own post move
    let extra = json!({"bin": bins[0], "qty": -2, "kind": "COUNT", "count_line": lines[0]});
    assert_eq!(s.movement(&root(), extra.clone()).unwrap_err().0, 409);
    s.send(&root(), "PATCH", &path, json!({"status": "POSTED"})).unwrap();
    let made: Vec<(f64, String)> = s.movements().iter().filter(|m| m["kind"] == "COUNT").map(|m| (m["qty"].as_f64().unwrap(), m["note"].as_str().unwrap().to_string())).collect();
    assert_eq!(made, vec![(-2.0, "A-01".to_string()), (2.0, "A-03".to_string())], "no movement for the line that matched");
    assert_eq!(bins.iter().map(|b| s.on_hand(b)).collect::<Vec<_>>(), vec![8.0, 4.0, 9.0]);
    // POSTED: no more movements on its lines
    assert_eq!(s.movement(&root(), extra).unwrap_err().0, 409);
}

#[test]
fn a_move_never_copies_a_value_its_maker_cannot_read() {
    let s = Stock::new(&CONTRACT.replace("pick: \"id\" }", "pick: \"id\", value: \"bin.cost * picked_qty\" }")
        .replace("value: { type: money }", "value: { type: money, read: [boss] }"));
    let b = s.bin("A-01", 10);
    let p = s.make("Pick", json!({"bin": b, "qty": 1}));
    let e = s.confirm(&who("pak", &["picker"]), &p, 1.0).unwrap_err();
    assert_eq!(e.0, 403, "{}", e.2);
    assert_eq!(s.movements().len(), 1, "nothing kept");
    // the boss may read the cost, so the boss may make the move
    s.confirm(&who("maya", &["boss"]), &p, 1.0).unwrap();
    assert_eq!(s.movements()[1]["value"].as_f64(), Some(5.0));
}

#[test]
fn a_move_that_makes_records_works_inside_a_batch() {
    let s = Stock::new(CONTRACT);
    let b = s.bin("A-01", 6);
    let (status, r) = s.pick_in_a_batch(&b, 4.0).unwrap();
    assert_eq!(status, 200, "{}", r);
    assert_eq!(s.on_hand(&b), 2.0);
    // a batch whose move would take the bin below zero is refused as a whole
    let before = s.movements().len();
    let refused = s.pick_in_a_batch(&b, 9.0);
    assert!(refused.as_ref().map(|(st, _)| *st >= 400).unwrap_or(true), "{:?}", refused);
    assert_eq!((s.movements().len(), s.on_hand(&b)), (before, 2.0), "nothing kept");
}

#[test]
fn the_contract_check_catches_mistakes_in_creates() {
    let bad = |from: &str, to: &str| -> String {
        let src = CONTRACT.replace(from, to);
        assert_ne!(src, CONTRACT, "the replacement must apply");
        changes::parse_and_check(&src).map(|_| ()).unwrap_err().join("\n")
    };
    for (from, to, says) in [
        ("- entity: Movement\n              data: { bin: \"bin\", qty: \"-picked_qty\"", "- entity: Moves\n              data: { bin: \"bin\", qty: \"-picked_qty\"", "Pick.lifecycle.confirm.creates.0.entity: `Moves` is not an entity"),
        ("pick: \"id\" }", "pick: \"id\", colour: \"'red'\" }", "creates.0.data.colour: not a field of Movement"),
        ("qty: \"-picked_qty\"", "qty: \"-picked_qtty\"", "creates.0.data.qty"),
        ("qty: \"-picked_qty\"", "qty: 5", "creates.0.data.qty: must be an expression in quotes"),
        ("via: count, where", "via: bin, where", "Count.lifecycle.post.creates.0.for_each.via: must be a ref field of CountLine that points to Count"),
    ] {
        let e = bad(from, to);
        assert!(e.contains(says), "{}", e);
    }
}

#[test]
fn creates_review_checks_every_lines_read_access_before_filtering() {
    let src = CONTRACT.replace("via: count, where: \"variance != 0\"", "via: count, where: \"false\"");
    let mut s = Stock::new(&src);
    s.c["entities"]["CountLine"]["access"][0]["where"] = json!("bin.code == 'B-01'");
    let bin = s.bin("A-01", 10);
    let count = s.make("Count", json!({}));
    s.make("CountLine", json!({"count": count, "bin": bin, "counted": 10}));
    let path = format!("records/Count/{count}");
    s.send(&root(), "PATCH", &path, json!({"status": "SUBMITTED"})).unwrap();
    let refused = s.send(&who("nemi", &["picker"]), "PATCH", &path, json!({"status": "POSTED"})).map_err(|e| (e.0, e.2));
    assert_eq!(refused.err(), Some((403, "the move post would use records you may not read".into())));
    assert_eq!(s.status("Count", &count), "SUBMITTED");
    assert_eq!(s.movements().len(), 1);
}

#[test]
fn creates_review_refuses_a_hidden_filter_at_runtime() {
    let mut s = Stock::new(CONTRACT);
    // The runtime check also applies to a contract loaded before the copy check.
    s.c["entities"]["Count"]["lifecycle"]["transitions"][1]["creates"][0]["for_each"]["where"] = json!("false && bin.cost > 0");
    let bin = s.bin("A-01", 10);
    let count = s.make("Count", json!({}));
    s.make("CountLine", json!({"count": count, "bin": bin, "counted": 10}));
    let path = format!("records/Count/{count}");
    s.send(&root(), "PATCH", &path, json!({"status": "SUBMITTED"})).unwrap();
    let refused = s.send(&who("nemi", &["picker"]), "PATCH", &path, json!({"status": "POSTED"}));
    assert_eq!(refused.err().map(|e| e.0), Some(403));
    assert_eq!(s.status("Count", &count), "SUBMITTED");
}

#[test]
fn creates_review_checks_data_visibility_in_the_contract() {
    let src = CONTRACT.replace("pick: \"id\" }", "pick: \"id\", value: \"bin.cost * picked_qty\" }");
    let errors = changes::parse_and_check(&src).err().unwrap_or_default().join("\n");
    assert!(errors.contains("`bin.cost` of Pick is not visible to everyone who can read Movement.value"), "{errors:?}");
}

#[test]
fn creates_review_checks_filter_visibility_in_the_contract() {
    let src = CONTRACT.replace("where: \"variance != 0\"", "where: \"variance != 0 && bin.cost > 0\"");
    let errors = changes::parse_and_check(&src).err().unwrap_or_default().join("\n");
    assert!(errors.contains("for_each.where: `bin.cost` of CountLine is not visible to everyone who can read Movement."), "{errors:?}");
}

#[test]
fn creates_review_already_refuses_links_from_the_moving_record() {
    let mut s = Stock::new(CONTRACT);
    s.c["entities"]["Pick"]["lifecycle"]["transitions"][0]["creates"][0]["data"]["note"] = json!("bin.code");
    s.c["entities"]["Bin"]["access"][0]["where"] = json!("code == 'B-01'");
    let bin = s.bin("A-01", 10);
    let pick = s.make("Pick", json!({"bin": bin, "qty": 1}));
    let refused = s.confirm(&who("nemi", &["picker"]), &pick, 1.0).unwrap_err();
    assert_eq!(refused.0, 403);
    assert_eq!(s.status("Pick", &pick), "OPEN");
    assert_eq!(s.movements().len(), 1);
}

#[test]
fn creates_review_finds_each_leak_when_moves_share_the_access_walks() {
    // the access walks are shared by every move's check: a leak in one move
    // and another in a later one are both still found
    let src = CONTRACT
        .replace("pick: \"id\" }", "pick: \"id\", value: \"bin.cost * picked_qty\" }")
        .replace("where: \"variance != 0\"", "where: \"variance != 0 && bin.cost > 0\"");
    let errors = changes::parse_and_check(&src).err().unwrap_or_default().join("\n");
    assert!(errors.contains("`bin.cost` of Pick is not visible to everyone who can read Movement.value"), "{errors:?}");
    assert!(errors.contains("for_each.where: `bin.cost` of CountLine is not visible to everyone who can read Movement."), "{errors:?}");
}

/// A contract where each copied value walks links across many entities with
/// read rules: six entities in a ring, rollups through filtered links, four
/// roles, and `moves` moves that each make four records.
fn ring_contract(moves: usize) -> String {
    let n = 6;
    let mut out = vec![
        "keelson: 1".to_string(),
        "app: { name: ring, title: Ring }".into(),
        "roles:".into(),
        "  r1: { title: R1 }".into(),
        "  r2: { title: R2, inherits: [r1] }".into(),
        "  r3: { title: R3, inherits: [r2] }".into(),
        "  r4: { title: R4 }".into(),
        "entities:".into(),
    ];
    for i in 0..n {
        let (e, next, prev) = (format!("E{i}"), format!("E{}", (i + 1) % n), format!("E{}", (i + n - 1) % n));
        out.extend([
            format!("  {e}:"),
            "    fields:".into(),
            "      name: { type: text }".into(),
            format!("      up: {{ type: ref, entity: {next} }}"),
            format!("      down: {{ type: ref, entity: {prev}, part_of: true }}"),
            "      amount: { type: money, currency: MYR }".into(),
            "      secret: { type: number, read: [r3] }".into(),
            "      status: { type: enum, values: [A, B], default: A }".into(),
            "    computed:".into(),
            format!("      total: {{ type: money, currency: MYR, rollup: {{ entity: {next}, via: down, op: sum, field: amount, where: \"up.status == 'A'\" }} }}"),
            "      up_total: { type: money, currency: MYR, expr: \"up.total + up.up.amount\" }".into(),
            format!("      kids: {{ type: number, rollup: {{ entity: {prev}, via: up, op: count, where: \"down.status == 'A'\" }} }}"),
            "    access:".into(),
            "      - { roles: [r1, r4], allow: [read] }".into(),
            "      - { roles: [r2], allow: [all] }".into(),
        ]);
        if i == 0 {
            out.extend(["    lifecycle:", "      field: status", "      initial: A", "      states: [A, B]", "      transitions:"].map(String::from));
            for m in 0..moves {
                out.extend([format!("        - name: go{m}"), "          from: [A]".into(), "          to: B".into(), "          creates:".into()]);
                for _ in 0..4 {
                    out.push(format!("            - {{ entity: {next}, data: {{ name: \"name\", up: \"up\", amount: \"up.amount + up_total\", down: \"id\" }} }}"));
                }
            }
        }
    }
    out.join("\n") + "\n"
}

#[test]
fn many_moves_that_make_records_are_checked_quickly() {
    // every copied value is checked against every role. Before the moves
    // shared the access walks this contract took about 6 s to check in a
    // debug build (and an accounting contract with 42 `creates` took 10 s in
    // release); shared, it takes well under a second
    let src = ring_contract(12);
    let started = std::time::Instant::now();
    changes::parse_and_check(&src).unwrap_or_else(|e| panic!("{:?}", e));
    assert!(started.elapsed() < std::time::Duration::from_secs(2), "took {:?}", started.elapsed());
}
