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

type Res = Result<Value, (u16, String, String)>;
fn call_as(db: &Db, c: &Value, a: &Actor, method: &str, path: &str, body: Value) -> Res {
    handle(db, c, a, method, &format!("/api/v1/{}", path), &body.to_string()).map(|(_, r)| r).map_err(|e| (e.0, e.1.to_string(), e.2))
}
fn call(db: &Db, c: &Value, method: &str, path: &str, body: Value) -> Res {
    call_as(db, c, &root(), method, path, body)
}
fn id(v: &Value) -> String {
    v["id"].as_str().unwrap().to_string()
}
fn movements(db: &Db, c: &Value) -> Vec<Value> {
    call(db, c, "GET", "records/Movement?sort=number", json!({})).unwrap()["items"].as_array().unwrap().clone()
}
fn on_hand(db: &Db, c: &Value, bin: &str) -> f64 {
    call(db, c, "GET", &format!("records/Bin/{}", bin), json!({})).unwrap()["on_hand"].as_f64().unwrap()
}

/// A bin holding `qty`.
fn bin(db: &Db, c: &Value, code: &str, qty: i64) -> String {
    let b = id(&call(db, c, "POST", "records/Bin", json!({"code": code, "cost": 5})).unwrap());
    call(db, c, "POST", "records/Movement", json!({"bin": b, "qty": qty, "kind": "IN"})).unwrap();
    b
}

#[test]
fn a_pick_confirmed_by_one_save_posts_its_movement() {
    let (db, c) = test_support::open(CONTRACT);
    let pak = who("pak", &["picker"]);
    let b = bin(&db, &c, "A-01", 10);
    // the pick reserves all ten; the movement only passes once the pick no longer does
    let p = id(&call_as(&db, &c, &pak, "POST", "records/Pick", json!({"bin": b, "qty": 10})).unwrap());
    let got = call_as(&db, &c, &pak, "PATCH", &format!("records/Pick/{}", p), json!({"status": "PICKED", "picked_qty": 10})).unwrap();
    assert_eq!(got["status"], "PICKED");
    let mv = movements(&db, &c);
    assert_eq!(mv.len(), 2);
    assert_eq!((mv[1]["qty"].as_f64(), mv[1]["kind"].as_str(), mv[1]["pick"].as_str()), (Some(-10.0), Some("PICK"), Some(p.as_str())));
    assert_eq!(mv[1]["number"], "MV-002", "an ordinary create: numbered");
    assert_eq!(on_hand(&db, &c, &b), 0.0);
    // the pick is now locked, and so are its movements: no second posting
    let e = call_as(&db, &c, &pak, "POST", "records/Movement", json!({"bin": b, "qty": -1, "kind": "PICK", "pick": p})).unwrap_err();
    assert_eq!(e.0, 409, "{}", e.2);
}

#[test]
fn a_refused_movement_refuses_the_move() {
    let (db, c) = test_support::open(CONTRACT);
    let b = bin(&db, &c, "A-01", 5);
    // a pick for more than the bin holds (a pick is not a part of its bin, so making it passes)
    let p2 = id(&call(&db, &c, "POST", "records/Pick", json!({"bin": b, "qty": 8})).unwrap());
    let before = movements(&db, &c).len();
    let e = call(&db, &c, "PATCH", &format!("records/Pick/{}", p2), json!({"status": "PICKED", "picked_qty": 8})).unwrap_err();
    assert_eq!((e.0, e.1.as_str()), (422, "invariant_failed"), "{}", e.2);
    assert!(e.2.contains("the move confirm could not make its Movement") && e.2.contains("Not enough stock in this bin"), "{}", e.2);
    assert_eq!(movements(&db, &c).len(), before, "nothing kept");
    let p2 = call(&db, &c, "GET", &format!("records/Pick/{}", p2), json!({})).unwrap();
    assert_eq!(p2["status"], "OPEN", "the move is not kept either");
}

#[test]
fn an_approved_count_posts_one_movement_per_line_with_a_variance() {
    let (db, c) = test_support::open(CONTRACT);
    let (a, b2, b3) = (bin(&db, &c, "A-01", 10), bin(&db, &c, "A-02", 4), bin(&db, &c, "A-03", 7));
    let cnt = id(&call(&db, &c, "POST", "records/Count", json!({})).unwrap());
    for (bn, n) in [(&a, 8), (&b2, 4), (&b3, 9)] {
        call(&db, &c, "POST", "records/CountLine", json!({"count": cnt, "bin": bn, "counted": n})).unwrap();
    }
    call(&db, &c, "PATCH", &format!("records/Count/{}", cnt), json!({"status": "SUBMITTED"})).unwrap();
    // SUBMITTED is locked: a movement on its line is refused, except from its own post move
    let line = call(&db, &c, "GET", "records/CountLine", json!({})).unwrap()["items"][0]["id"].as_str().unwrap().to_string();
    let e = call(&db, &c, "POST", "records/Movement", json!({"bin": a, "qty": -2, "kind": "COUNT", "count_line": line})).unwrap_err();
    assert_eq!(e.0, 409, "{}", e.2);
    call(&db, &c, "PATCH", &format!("records/Count/{}", cnt), json!({"status": "POSTED"})).unwrap();
    let made: Vec<(f64, String)> = movements(&db, &c)
        .iter()
        .filter(|m| m["kind"] == "COUNT")
        .map(|m| (m["qty"].as_f64().unwrap(), m["note"].as_str().unwrap().to_string()))
        .collect();
    assert_eq!(made, vec![(-2.0, "A-01".to_string()), (2.0, "A-03".to_string())], "no movement for the line that matched");
    assert_eq!((on_hand(&db, &c, &a), on_hand(&db, &c, &b2), on_hand(&db, &c, &b3)), (8.0, 4.0, 9.0));
    // POSTED: no more movements on its lines
    let e = call(&db, &c, "POST", "records/Movement", json!({"bin": a, "qty": 1, "kind": "COUNT", "count_line": line})).unwrap_err();
    assert_eq!(e.0, 409, "{}", e.2);
}

#[test]
fn a_move_never_copies_a_value_its_maker_cannot_read() {
    let src = CONTRACT.replace("data: { bin: \"bin\", qty: \"-picked_qty\", kind: \"'PICK'\", pick: \"id\" }", "data: { bin: \"bin\", qty: \"-picked_qty\", kind: \"'PICK'\", pick: \"id\", value: \"bin.cost * picked_qty\" }");
    let (db, c) = test_support::open(&src);
    let b = bin(&db, &c, "A-01", 10);
    let p = id(&call(&db, &c, "POST", "records/Pick", json!({"bin": b, "qty": 1})).unwrap());
    let e = call_as(&db, &c, &who("pak", &["picker"]), "PATCH", &format!("records/Pick/{}", p), json!({"status": "PICKED", "picked_qty": 1})).unwrap_err();
    assert_eq!(e.0, 403, "{}", e.2);
    assert_eq!(movements(&db, &c).len(), 1, "nothing kept");
    // the boss may read the cost, so the boss may make the move
    call_as(&db, &c, &who("maya", &["boss"]), "PATCH", &format!("records/Pick/{}", p), json!({"status": "PICKED", "picked_qty": 1})).unwrap();
    assert_eq!(movements(&db, &c)[1]["value"].as_f64(), Some(5.0));
}

#[test]
fn the_contract_check_catches_mistakes_in_creates() {
    let bad = |from: &str, to: &str| -> String {
        let src = CONTRACT.replace(from, to);
        assert_ne!(src, CONTRACT, "the replacement must apply");
        changes::parse_and_check(&src).map(|_| ()).unwrap_err().join("\n")
    };
    let e = bad("- entity: Movement\n              data: { bin: \"bin\", qty: \"-picked_qty\"", "- entity: Moves\n              data: { bin: \"bin\", qty: \"-picked_qty\"");
    assert!(e.contains("Pick.lifecycle.confirm.creates.0.entity: `Moves` is not an entity"), "{}", e);
    let e = bad("pick: \"id\" }", "pick: \"id\", colour: \"'red'\" }");
    assert!(e.contains("creates.0.data.colour: not a field of Movement"), "{}", e);
    let e = bad("qty: \"-picked_qty\"", "qty: \"-picked_qtty\"");
    assert!(e.contains("creates.0.data.qty"), "{}", e);
    let e = bad("qty: \"-picked_qty\"", "qty: 5");
    assert!(e.contains("creates.0.data.qty: must be an expression in quotes"), "{}", e);
    let e = bad("via: count, where", "via: bin, where");
    assert!(e.contains("Count.lifecycle.post.creates.0.for_each.via: must be a ref field of CountLine that points to Count"), "{}", e);
}

#[test]
fn a_move_that_makes_records_works_inside_a_batch() {
    let (db, c) = test_support::open(CONTRACT);
    let b = bin(&db, &c, "A-01", 6);
    let ops = json!({"operations": [
        {"method": "POST", "path": "/api/v1/records/Pick", "body": {"bin": b, "qty": 4}, "ref": "p"},
        {"method": "PATCH", "path": "/api/v1/records/Pick/$p.id", "body": {"status": "PICKED", "picked_qty": 4}}]});
    let (status, r) = keelson_core::parts::batch(&db, &c, &root(), &ops.to_string()).unwrap();
    assert_eq!(status, 200, "{}", r);
    assert_eq!(on_hand(&db, &c, &b), 2.0);
    // a batch whose move would empty the bin twice over is refused as a whole
    let ops = json!({"operations": [
        {"method": "POST", "path": "/api/v1/records/Pick", "body": {"bin": b, "qty": 9}, "ref": "p"},
        {"method": "PATCH", "path": "/api/v1/records/Pick/$p.id", "body": {"status": "PICKED", "picked_qty": 9}}]});
    let before = movements(&db, &c).len();
    let refused = keelson_core::parts::batch(&db, &c, &root(), &ops.to_string());
    assert!(refused.is_err() || refused.as_ref().unwrap().0 >= 400, "{:?}", refused);
    assert_eq!(movements(&db, &c).len(), before, "nothing kept");
    assert_eq!(on_hand(&db, &c, &b), 2.0);
}
