//! Labels that read one step through a link (`label: "{bin.code} / {product.sku}"`):
//! a list names the records it points at by their linked values, a person who
//! may not read a linked value gets no label (never one with parts missing),
//! and the contract check names what is wrong.
use crate::test_support::{self, root, who};
use keelson_core::auth::Actor;
use keelson_core::db::Db;
use keelson_core::{changes, handle};
use serde_json::{json, Value};

const CONTRACT: &str = r#"
app: { name: stock }
roles:
  picker: { title: Picker }
  boss: { title: Boss }
entities:
  Product:
    label: sku
    fields:
      sku: { type: text, required: true }
    access:
      - { roles: [picker, boss], allow: [read] }
  Bin:
    label: code
    fields:
      code: { type: text, required: true }
      aisle_secret: { type: text, read: [boss] }
    access:
      - { roles: [picker, boss], allow: [read] }
  BinStock:
    label: "{bin.code} / {product.sku}"
    fields:
      bin: { type: ref, entity: Bin, required: true }
      product: { type: ref, entity: Product, required: true }
    access:
      - { roles: [picker, boss], allow: [read] }
  Movement:
    fields:
      bin_stock: { type: ref, entity: BinStock, required: true }
      qty: { type: number, required: true }
    access:
      - { roles: [picker, boss], allow: [read] }
"#;

struct Stock {
    db: Db,
    c: Value,
}

impl Stock {
    fn new(src: &str) -> Self {
        let (db, c) = test_support::open(src);
        Stock { db, c }
    }
    fn get(&self, a: &Actor, path: &str) -> Value {
        handle(&self.db, &self.c, a, "GET", &format!("/api/v1/{}", path), "").unwrap_or_else(|e| panic!("{} {:?}", path, e)).1
    }
    fn make(&self, ent: &str, body: Value) -> String {
        let (_, r) = handle(&self.db, &self.c, &root(), "POST", &format!("/api/v1/records/{}", ent), &body.to_string()).unwrap_or_else(|e| panic!("{} {:?}", ent, e));
        r["id"].as_str().unwrap().to_string()
    }
    /// A stock location A-01 / WID-100 and one movement on it.
    fn location(&self) -> (String, String) {
        let bin = self.make("Bin", json!({"code": "A-01", "aisle_secret": "north"}));
        let product = self.make("Product", json!({"sku": "WID-100"}));
        let stock = self.make("BinStock", json!({"bin": bin, "product": product}));
        self.make("Movement", json!({"bin_stock": stock, "qty": 5}));
        (stock, bin)
    }
}

#[test]
fn a_list_names_a_record_by_values_read_through_its_links() {
    let s = Stock::new(CONTRACT);
    let (stock, _) = s.location();
    let picker = who("pak", &["picker"]);
    // where a movement points at its stock location
    let r = s.get(&picker, "records/Movement?labels=1");
    assert_eq!(r["_labels"]["BinStock"][&stock], "A-01 / WID-100", "{}", r);
    // the location's own list, and one record
    assert_eq!(s.get(&picker, "records/BinStock?labels=1")["_labels"]["BinStock"][&stock], "A-01 / WID-100");
    assert_eq!(s.get(&picker, &format!("records/BinStock/{}?labels=1", stock))["_labels"]["BinStock"][&stock], "A-01 / WID-100");
}

#[test]
fn a_linked_value_the_person_may_not_read_leaves_no_label() {
    let s = Stock::new(&CONTRACT.replace("label: \"{bin.code} / {product.sku}\"", "label: \"{bin.aisle_secret} {product.sku}\""));
    let (stock, _) = s.location();
    let r = s.get(&who("pak", &["picker"]), "records/Movement?labels=1");
    assert!(r["_labels"].get("BinStock").is_none(), "no label with parts missing: {}", r);
    assert_eq!(s.get(&who("maya", &["boss"]), "records/Movement?labels=1")["_labels"]["BinStock"][&stock], "north WID-100");
}

#[test]
fn a_label_follows_a_change_to_the_linked_record() {
    let s = Stock::new(CONTRACT);
    let (stock, bin) = s.location();
    handle(&s.db, &s.c, &root(), "PATCH", &format!("/api/v1/records/Bin/{}", bin), &json!({"code": "A-02"}).to_string()).unwrap();
    assert_eq!(s.get(&root(), "records/Movement?labels=1")["_labels"]["BinStock"][&stock], "A-02 / WID-100");
}

#[test]
fn the_contract_check_names_what_is_wrong_with_a_linked_label() {
    let bad = |label: &str| -> String {
        let src = CONTRACT.replace("label: \"{bin.code} / {product.sku}\"", &format!("label: \"{}\"", label));
        changes::parse_and_check(&src).map(|_| ()).unwrap_err().join("\n")
    };
    for (label, says) in [
        ("{qty.code}", "`qty` is not a link of BinStock"),
        ("{bin.colour}", "`colour` is not a field of Bin"),
        ("{bin.code.x}", "reads through two links"),
        ("{bin.code|fancy}", "unknown format"),
    ] {
        let e = bad(label);
        assert!(e.contains(says), "{label}: {e}");
    }
    let computed = CONTRACT.replace("      aisle_secret: { type: text, read: [boss] }\n", "      aisle_secret: { type: text, read: [boss] }\n    computed:\n      shout: { type: text, expr: \"upper(code)\" }\n");
    let e = changes::parse_and_check(&computed.replace("{bin.code} /", "{bin.shout} /")).map(|_| ()).unwrap_err().join("\n");
    assert!(e.contains("`bin.shout` is worked out (computed) on Bin"), "{e}");
}
