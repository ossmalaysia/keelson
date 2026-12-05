//! Differential checks use the permanent, unnarrowed in-memory oracle.
use crate::test_support::*;
use keelson_core::{db::Db, listing};
use serde_json::{json, Value};

fn enc(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// `normal` records made through the API, then 40 stored raw with odd values and dates; `queries` random lists per actor.
fn compare(db: Db, c: Value, seed: u64, normal: usize, queries: usize) {
    let mut r = rng(seed);
    let pool = ["", "Kelvin K", "İstanbul", "ÉCOLE", "straße", "ΣΑΣ", "50% off_", "a\"b", "back\\slash", "😀", "ABC", "abc", "5", "true", "null"];
    for i in 0..8 {
        insert_raw(&db,"Manager",&format!("p{i}"),Some("x"),Some("x"),&json!({"login":if i%2==0 {"a"} else {"b"}}).to_string());
        insert_raw(&db,"Person",&format!("p{i}"),Some("2026-01-01"),Some("2026-01-01"),&json!({"name":format!("Person {i}"),"login":if i%2==0 {"a"} else {"b"}}).to_string());
        insert_raw(&db,"Account",&format!("a{i}"),Some("2026-01-01"),Some("2026-01-01"),&json!({"name":format!("Account {i}"),"owner":format!("p{i}"),"region":if i%3==0 {"North"} else {"South"}}).to_string());
    }
    for i in 0..normal + 40 {
        let mut data = json!({"title": r.pick(&pool), "code":format!("C{i}"),"stage":r.pick(&["Open","Won","Lost"]),"amount": r.below(1000), "secret": r.below(1000),"owner":r.pick(&["a","b"]),"account":format!("a{}",r.below(8)),"flag":r.chance(50),"due":"2026-01-01","at":"2026-11-29T01:30:00Z","notes":r.pick(&pool)});
        let id = if i < normal {
            keelson_core::handle(&db,&c,&root(),"POST","/api/v1/records/Deal",&data.to_string()).unwrap().1["id"].as_str().unwrap().to_string()
        } else {
            data["title"] = r.pick(&[json!(5),json!(true),json!([1]),Value::Null]).clone();
            data["amount"] = r.pick(&[json!(""), json!(true), json!([1]), Value::Null]).clone();
            data["stage"] = json!([1]);
            let id = format!("d{i}");
            insert_raw(&db, "Deal", &id, if i == normal + 38 { None } else { Some(if i%2==0 {"2026-01-01"} else {"2025-01-01"}) }, if i == normal + 39 { None } else { Some("2026-01-02") }, &data.to_string());
            id
        };
        let line=format!("l{i}");
        insert_raw(&db,"Line",&line,Some("2026-01-01"),Some("2026-01-01"),&json!({"deal":id,"qty":r.below(10),"price":r.below(100)}).to_string());
        insert_raw(&db,"Part",&format!("part{i}"),Some("2026-01-01"),Some("2026-01-01"),&json!({"line":line,"name":"Part"}).to_string());
    }
    let e = &c["entities"]["Deal"];
    let names = ["title", "code", "stage", "amount", "due", "at", "flag", "owner", "account", "secret", "notes", "file", "weighted", "rate", "lines", "line_total", "part_count", "weighted_secret", "account_region", "id", "version", "created_at", "updated_at", "nope"];
    let mut values = pool.to_vec();
    values.extend(["false", "-1.5", "1e3", " 5", "[1]", "{}", "Won", "2026-01-01", "2026-11-29T09:30:00+08:00"]);
    let mut needles = pool.to_vec();
    needles.extend(["k", "i", "%", "_", "   ", "2026", "123"]);
    for _ in 0..queries {
        let mut q = vec![];
        for _ in 0..r.below(4) {
            q.push(format!("{}={}", r.pick(&names), enc(r.pick(&values))));
        }
        if r.chance(60) { q.push(format!("sort={}{}", if r.chance(50) { "-" } else { "" }, r.pick(&names))); }
        for _ in 0..r.below(3) { q.push(format!("q={}", enc(r.pick(&needles)))); }
        if r.chance(80) { q.push(format!("limit={}", r.pick(&[0, 1, 3, 7, 1000]))); }
        if r.chance(80) { q.push(format!("offset={}", r.pick(&[0, 1, 5, 39, 399, 10000]))); }
        if r.chance(50) { q.push("labels=1".into()); }
        if r.chance(60) { let fields: Vec<&str> = (0..r.below(6)).map(|_| *r.pick(&names)).collect(); q.push(format!("fields={}", fields.join(","))); }
        q.push(r.pick(&["amount.from=100", "weighted.to=500", "stage.in=Won,Lost", "account.in=a1,a2", "at.from=2026-11-29", "due.to=2026-02-01", "secret.from=10", "secret_text.in=x,y"]).to_string());
        let q = q.join("&");
        for a in [root(), who("a", &["boss"]), who("a", &["own"]), who("a", &["linked"]), who("a", &["either"]), who("a", &["wide"]), who("a", &["folded"]), who("a", &["dated"])] {
            assert_eq!(listing::list(&db, &c, &a, "Deal", e, &q), listing::reference(&db, &c, &a, "Deal", e, &q), "seed={seed}, query={q}, actor={}", a.name);
        }
    }
}

// The everyday suite covers the cases once (every filter, sort, page and access shape, the odd
// stored values) on a small set; the volume runs below are a separate, opt-in suite:
//   cargo test -p keelson volume -- --ignored
#[test]
fn lists_equal_the_reference_on_sqlite() {
    let (db, c) = open(include_str!("list_diff_contract.yaml")); compare(db, c, 1, 40, 60);
}

#[test]
fn lists_equal_the_reference_on_postgres() {
    let Some((db, c)) = pg(include_str!("list_diff_contract.yaml")) else { return }; compare(db, c, 1, 40, 60);
}

#[test]
#[ignore = "volume: cargo test -p keelson volume -- --ignored"]
fn volume_lists_equal_the_reference_on_sqlite() {
    for seed in [1, 2, 3] { let (db, c) = open(include_str!("list_diff_contract.yaml")); compare(db, c, seed, 400, 300); }
}

#[test]
#[ignore = "volume: cargo test -p keelson volume -- --ignored"]
fn volume_lists_equal_the_reference_on_postgres() {
    for seed in [1, 2, 3] { let Some((db, c)) = pg(include_str!("list_diff_contract.yaml")) else { return }; compare(db, c, seed, 400, 300); }
}


// T39: dependency closure has exactly the values of the full GET.
#[test]
fn one_record_with_fields_equals_the_full_record_projected() {
    let (db,c)=open(include_str!("list_diff_contract.yaml"));
    let mut rng=rng(42);
    insert_raw(&db,"Account","account",Some("x"),Some("x"),r#"{"name":"Account","region":"North"}"#);
    for i in 0..200 {
        let id=format!("d{i}");
        insert_raw(&db,"Deal",&id,Some("x"),Some("x"),&json!({"title":"A","amount":rng.below(100),"secret":rng.below(200),"account":"account"}).to_string());
        insert_raw(&db,"Line",&format!("l{i}"),Some("x"),Some("x"),&json!({"deal":id,"qty":2,"price":rng.below(100)}).to_string());
        insert_raw(&db,"Part",&format!("part{i}"),Some("x"),Some("x"),&json!({"line":format!("l{i}"),"name":"Part"}).to_string());
        let fields=*rng.pick(&["title","weighted","lines,part_count","title,rate","weighted_secret","id","line_total","account,account_region"]);
        let rec=keelson_core::get_one(&db,"Deal",&id).unwrap();
        let labels=if rng.chance(50) {"labels=1"} else {""};
        let e=&c["entities"]["Deal"];
        let mut full=keelson_core::fresh(&db,&c,"Deal",e,rec.clone());
        if !labels.is_empty() { full["_labels"]=keelson_core::labels::for_items(&db,&c,&root(),"Deal",e,std::slice::from_ref(&full),Some(&fields.split(',').map(String::from).collect())); }
        let names=full.as_object_mut().unwrap().remove("_labels");
        listing::project(&mut full,Some(&fields.split(',').map(String::from).collect()));
        if let Some(n)=names {full["_labels"]=n;}
        assert_eq!(listing::get_one_shown(&db,&c,&root(),"Deal",e,rec,&format!("fields={fields}&{labels}")).unwrap(),full);
    }
}

// Clean typed rows ensure that the mixed-kind guard cannot mask SQL bugs.
fn compare_clean(db: Db, mut c: Value, seed: u64) {
    let mut r=rng(seed);
    c["entities"]["Plain"]=c["entities"]["Deal"].clone();
    c["entities"]["Plain"].as_object_mut().unwrap().remove("computed");
    keelson_core::ensure_tables(&db,&c).unwrap();
    for i in 0..8 {
        insert_raw(&db,"Manager",&format!("p{i}"),Some("x"),Some("x"),&json!({"login":if i%2==0 {"a"} else {"b"}}).to_string());
        insert_raw(&db,"Person",&format!("p{i}"),Some("x"),Some("x"),&json!({"login":if i%2==0 {"a"} else {"b"},"manager":format!("p{}",(i+1)%8)}).to_string());
        insert_raw(&db,"Account",&format!("a{i}"),Some("x"),Some("x"),&json!({"owner":format!("p{i}"),"region":"North"}).to_string());
    }
    for i in 0..120 {
        insert_raw(&db,"Plain",&format!("d{i:03}"),Some("2026-01-01"),Some("2026-02-01"),&json!({"title":r.pick(&["A","B","K","İ","50%_"]),"amount":if i%7==0 {Value::Null} else {json!(r.below(20))},"stage":r.pick(&["Open","Won","Lost"]),"due":format!("2026-01-{:02}",1+r.below(28)),"at":format!("2026-11-29T{:02}:30:00Z",r.below(24)),"owner":r.pick(&["a","b"]),"account":format!("a{}",r.below(8))}).to_string());
    }
    listing::path_counts();
    listing::disagreement_fallbacks();
    for i in 0..100 {
        let sort=r.pick(&["title","amount","stage","due","at"]);
        let mut q=format!("sort={}{}&limit={}&offset={}",if r.chance(50) {"-"} else {""},sort,r.below(10),r.below(130));
        if i%5==0 {q.push_str("&q=A");}
        if r.chance(30) {q.push_str("&stage=Won");}
        q.push_str(r.pick(&["&amount.from=3&amount.to=15", "&stage.in=Won,Lost", "&account.in=a1,a3", "&due.from=2026-01-10&due.to=2026-01-20", "&at.from=2026-11-29&at.to=2026-11-29"]));
        for a in [root(),who("chief",&["boss"]),who("a",&["own"]),who("b",&["deep"]),who("b",&["wide"])] {
            assert_eq!(listing::list(&db,&c,&a,"Plain",&c["entities"]["Plain"],&q),listing::reference(&db,&c,&a,"Plain",&c["entities"]["Plain"],&q),"seed={seed}, query={q}, actor={:?}",a.roles);
        }
    }
    assert_eq!(listing::disagreement_fallbacks(), 0, "translation disagreement, seed={seed}");
    let [exact, narrowed, unexpected] = listing::path_counts();
    assert_eq!(unexpected, 0, "unexpected fallback, seed={seed}");
    listing::set_strategy(listing::Strategy::SqlError);
    let fallback=listing::list(&db,&c,&root(),"Plain",&c["entities"]["Plain"],"limit=1");
    listing::set_strategy(listing::Strategy::Auto);
    assert_eq!(fallback,listing::reference(&db,&c,&root(),"Plain",&c["entities"]["Plain"],"limit=1"));
    let [_,_,fallback]=listing::path_counts();
    assert_eq!(fallback, 1);
    assert_eq!(listing::disagreement_fallbacks(), 0);
    eprintln!("clean list paths seed={seed}: exact={exact}, narrowed={narrowed}, fallback={fallback}, SQL share={:.2}%",100.0*exact as f64/(exact+narrowed+fallback) as f64);
    assert!(exact*2>=exact+narrowed+fallback);
    assert!(exact>0 && narrowed>0 && fallback>0);
}
#[test]
fn lists_clean_randomized_sql_paths_sqlite() {
    for seed in [1,2,3] {let (db,c)=open(include_str!("list_diff_contract.yaml"));compare_clean(db,c,seed);}
}
#[test]
fn lists_clean_randomized_sql_paths_postgres() {
    for seed in [1,2,3] {if let Some((db,c))=pg(include_str!("list_diff_contract.yaml")) {compare_clean(db,c,seed);} }
}

fn page_reload_is_batched(db: Db, mut c: Value) {
    // Numeric filtering forces in-memory paging; scalar computation needs raw
    // page inputs without introducing any link/rollup queries.
    c["entities"]["Deal"]["computed"] = json!({"weighted": {"type":"money", "expr":"amount * 2"}});
    for i in 0..220 {
        insert_raw(&db, "Deal", &format!("d'{i:03}"), Some("x"), Some("x"),
            &json!({"title":"match", "amount":2}).to_string());
    }
    let e = &c["entities"]["Deal"];
    for limit in [1, 20, 200] {
        for prefix in ["amount=2", "q=match"] {
            let q = format!("{prefix}&limit={limit}");
            let before = db.reads();
            let out = listing::list(&db, &c, &root(), "Deal", e, &q).unwrap();
            let queries = db.reads().queries - before.queries;
            assert_eq!(queries, if prefix == "amount=2" { 2 } else { 1 }, "{q}");
            assert_eq!(out["items"].as_array().unwrap().len(), limit);
            assert_eq!(out["total"], 220);
            assert_eq!(out, listing::reference(&db, &c, &root(), "Deal", e, &q).unwrap());
        }
    }
}

#[test]
fn list_page_reload_is_batched_sqlite() {
    let (db, c) = open(include_str!("list_diff_contract.yaml"));
    page_reload_is_batched(db, c);
}

#[test]
fn list_page_reload_is_batched_postgres() {
    if let Some((db, c)) = pg(include_str!("list_diff_contract.yaml")) {
        page_reload_is_batched(db, c);
    }
}


fn new_filters(db: Db, c: Value) {
    let e = &c["entities"]["Deal"];
    for (id, at, n, stage, account) in [
        ("a", "2026-10-31T15:59:59Z", -1, "Open", "a1"),
        ("b", "2026-10-31T16:00:00Z", 2, "Won", "a2"),
        ("c", "2026-11-30T15:59:59Z", 10, "Lost", "a3"),
        ("d", "2026-11-30T16:00:00Z", 100, "Open", "a4"),
    ] {
        insert_raw(&db, "Deal", id, Some("x"), Some("x"), &json!({
            "at":at, "due":"2026-11-01", "amount":n, "qty":n, "stage":stage,
            "account":account, "secret":n, "secret_text":stage, "owner":"a"
        }).to_string());
    }
    for (q, ids, computed) in [
        ("at.from=2026-11-01&at.to=2026-11-30", "bc", false),
        ("at.from=2026-11-01", "bcd", false),
        ("at.to=2026-11-30", "abc", false),
        ("at.from=2026-11-01T00:00:00%2B08:00&at.to=2026-11-30T23:59:59%2B08:00", "bc", false),
        ("due.from=2026-11-01&due.to=2026-11-01", "abcd", false),
        ("amount.from=2&amount.to=10", "bc", false),
        ("qty.from=2&qty.to=10", "bc", false),
        ("stage.in=Won,Lost", "bc", false),
        ("account.in=a2,a3", "bc", false),
        ("weighted.from=4&weighted.to=20", "bc", true),
        ("copied_at.from=2026-11-01&copied_at.to=2026-11-30", "bc", true),
        ("copied_due.from=2026-11-01&copied_due.to=2026-11-01", "abcd", true),
        ("copied_stage.in=Won,Lost", "bc", true),
        ("secret.from=2&secret.to=10", "bc", false),
        ("secret_text.in=Won,Lost", "bc", false),
    ] {
        let q = format!("{q}&sort=id&fields=id");
        listing::path_counts();
        let out = listing::list(&db, &c, &who("a", &["boss"]), "Deal", e, &q).unwrap();
        let [exact, narrowed, fallback] = listing::path_counts();
        assert_eq!(fallback, 0, "{q}");
        assert_eq!((exact, narrowed), if computed { (0, 1) } else { (1, 0) }, "{q}");
        assert_eq!(out, listing::reference(&db, &c, &who("a", &["boss"]), "Deal", e, &q).unwrap(), "{q}");
        assert_eq!(out["items"].as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap()).collect::<String>(), ids, "{q}");
        assert_eq!(out["total"], ids.len(), "{q}");
    }
    let page = listing::list(&db, &c, &root(), "Deal", e, "stage.in=Won,Lost&limit=1").unwrap();
    assert_eq!(page["total"], 2);
    assert_eq!(page["next_offset"], 1);
    for q in ["secret.from=2", "secret.in=2", "secret_text.in=Won", "secret_text.from=Won", "secret%2Efrom=2"] {
        let err = listing::list(&db, &c, &who("a", &["own"]), "Deal", e, q).unwrap_err();
        assert_eq!((err.0, err.1), (400, "unknown_filter"), "{q}");
        assert_eq!(err, listing::reference(&db, &c, &who("a", &["own"]), "Deal", e, q).unwrap_err());
    }
    for q in ["stage.in=", "stage.in=Won,", "amount.from=abc", "at.to=2026-02-30", "due.from=2026-13-01", "title.from=x", "qty.in=2", "flag.to=true"] {
        let err = listing::parse(&c, e, &root(), q).err().unwrap();
        assert_eq!((err.0, err.1), (400, "bad_filter"), "{q}");
    }
    for q in ["unknown.from=2", "amount.wrong=2", "amount.from.extra=2", "amount.eq=2"] {
        assert_eq!(listing::parse(&c, e, &root(), q).err().unwrap().1, "unknown_filter");
    }
    let fifty = vec!["Won"; 50].join(",");
    assert!(listing::parse(&c, e, &root(), &format!("stage.in={fifty}")).is_ok());
    assert_eq!(listing::parse(&c, e, &root(), &format!("stage.in={fifty},Lost")).err().unwrap().1, "bad_filter");
}

#[test]
fn list_range_and_in_filters_sqlite() {
    let (db, c) = open(include_str!("list_diff_contract.yaml"));
    new_filters(db, c);
}

#[test]
fn list_range_and_in_filters_postgres() {
    if let Some((db, c)) = pg(include_str!("list_diff_contract.yaml")) { new_filters(db, c); }
}
