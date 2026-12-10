use crate::test_support::{open, root, who};
use keelson_core::{listing, params};
use serde_json::{json, Value};

pub const CONTRACT: &str = r#"
keelson: 1
app: {name: lists, title: Lists}
roles:
  boss: {title: Boss}
  own: {title: Own}
entities:
  Deal:
    label: title
    fields:
      title: {type: text, index: true}
      amount: {type: money, index: true}
      secret: {type: money, read: [boss]}
      file: {type: file}
"#;

// T1: validation order remains the reference's query order, after hidden keys.
#[test]
fn parse_reports_the_same_first_error_as_before() {
    let (db, c) = open(CONTRACT);
    let e = &c["entities"]["Deal"];
    let a = who("a", &["own"]);
    for (q, code) in [("secret=1&limit=x", "unknown_filter"), ("limit=x&sort=nope", "bad_request"), ("sort=nope&nope=x", "unknown_sort"), ("sort=file", "unknown_sort"), ("file=x", "unknown_filter"), ("offset=x&limit=x", "bad_request"), ("nope=x&sort=file", "unknown_filter"), ("sort=-file", "unknown_sort"), ("limit=-1", "bad_request"), ("limit=1&offset=no", "bad_request")] {
        let err = listing::parse(&c, e, &a, q).err().unwrap();
        assert_eq!(err.1, code, "{q}");
        assert_eq!(err, listing::reference(&db, &c, &a, "Deal", e, q).unwrap_err());
    }
}

// T24: JSON numbers imported into text fields obey the documented equality.
#[test]
fn a_text_filter_finds_a_number_stored_in_it() {
    let (db, c) = open(CONTRACT);
    db.execute("INSERT INTO \"Deal\" (id, version, created_at, updated_at, data) VALUES (?1, 1, 'x', 'x', ?2)", params!["d", json!({"title":5}).to_string()]).unwrap();
    let out = listing::list(&db, &c, &root(), "Deal", &c["entities"]["Deal"], "title=5").unwrap();
    assert_eq!(out["total"], 1);
}

// An entity's `sort` is the order a list starts in; a sort the person asks for wins.
#[test]
fn an_entitys_sort_is_the_lists_starting_order() {
    let yaml = "app: { name: T }\nentities:\n  Note:\n    sort: -at\n    fields:\n      title: { type: text }\n      at: { type: datetime }\n";
    let (db, c) = open(yaml);
    for (id, made, at) in [("a", "2026-01-03T00:00:00.000Z", "2026-12-01T09:00:00Z"), ("b", "2026-01-02T00:00:00.000Z", "2026-12-03T09:00:00Z"), ("c", "2026-01-01T00:00:00.000Z", "2026-12-02T09:00:00Z")] {
        db.execute("INSERT INTO \"Note\" (id, version, created_at, updated_at, data) VALUES (?1, 1, ?2, ?2, ?3)", params![id, made, json!({"title": id, "at": at}).to_string()]).unwrap();
    }
    let ids = |q: &str| listing::list(&db, &c, &root(), "Note", &c["entities"]["Note"], q).unwrap()["items"].as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap().to_string()).collect::<Vec<_>>().join("");
    assert_eq!(ids("sort=-at"), "bca", "asked for");
    assert_eq!(ids(""), "bca", "newest `at` first, not newest made first");
    assert_eq!(ids("sort=title"), "abc", "an order asked for wins");
    let bad = |v: &str| keelson_core::display::check(&serde_json::from_str::<serde_json::Value>(&serde_json::to_string(&json!({"entities": {"Note": {"sort": v, "fields": {"title": {"type": "text"}, "doc": {"type": "file"}}}}})).unwrap()).unwrap()).join("\n");
    assert!(bad("-nope").contains("Note.sort: `nope` is not a field"));
    assert!(bad("doc").contains("file field"));
    assert_eq!(bad("-title"), "");
}

// An entity's `sort` may name a computed value, such as a code read through a link:
// a pick list starts in bin order (the walking path), with no order asked for.
#[test]
fn an_entitys_sort_may_be_a_value_read_through_a_link() {
    let yaml = "app: { name: T }\nentities:\n  Bin:\n    fields:\n      code: { type: text }\n  Pick:\n    sort: bin_code\n    fields:\n      bin: { type: ref, entity: Bin }\n    computed:\n      bin_code: { type: text, expr: \"bin.code\" }\n";
    let (db, c) = open(yaml);
    for (id, code) in [("x", "C-03"), ("y", "A-01"), ("z", "B-02")] {
        db.execute("INSERT INTO \"Bin\" (id, version, created_at, updated_at, data) VALUES (?1, 1, 'x', 'x', ?2)", params![id, json!({"code": code}).to_string()]).unwrap();
        db.execute("INSERT INTO \"Pick\" (id, version, created_at, updated_at, data) VALUES (?1, 1, 'x', 'x', ?2)", params![format!("p{id}"), json!({"bin": id}).to_string()]).unwrap();
    }
    let codes = |q: &str| listing::list(&db, &c, &root(), "Pick", &c["entities"]["Pick"], q).unwrap()["items"].as_array().unwrap().iter().map(|r| r["bin_code"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(codes(""), ["A-01", "B-02", "C-03"]);
    assert_eq!(codes("limit=2"), ["A-01", "B-02"], "paged in that order");
    assert_eq!(codes("sort=-bin_code"), ["C-03", "B-02", "A-01"], "an order asked for wins");
}

// T35: malformed metadata stays absent from both items and count.
#[test]
fn rows_without_timestamps_stay_skipped() {
    let (db, c) = open(CONTRACT);
    for (id, created, updated) in [("a", Some("x"), None), ("b", None, Some("x")), ("c", Some("x"), Some("x"))] {
        db.execute("INSERT INTO \"Deal\" (id, version, created_at, updated_at, data) VALUES (?1, 1, ?2, ?3, '{}')", params![id, created, updated]).unwrap();
    }
    let out = listing::list(&db, &c, &root(), "Deal", &c["entities"]["Deal"], "").unwrap();
    assert_eq!(out["total"], 1);
    assert_eq!(out["items"][0]["id"], "c");
}

// T4
#[test]
fn the_closure_follows_dependencies() {
    let e = json!({"fields":{"customer":{"type":"ref","entity":"C"}},"computed":{"a":{"rollup":{}},"b":{"expr":"a*2"},"c":{"expr":"b+1"},"d":{"expr":"customer.name"},"e":{"expr":"1"}}});
    let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect();
    assert_eq!(listing::computed_closure(&e, &names(&["c"])), (names(&["a","b","c"]), false));
    assert_eq!(listing::computed_closure(&e, &names(&["d"])), (names(&["d"]), true));
}

// T7–T10, T12: projection, errors, GET, and labels before projection.
#[test]
fn fields_returns_named_fields_and_meta_only() {
    let (db, c) = open(CONTRACT);
    crate::test_support::insert_raw(&db, "Deal", "d", Some("x"), Some("x"), r#"{"title":"Hello","amount":7,"secret":9}"#);
    let e = &c["entities"]["Deal"];
    let full = listing::list(&db, &c, &root(), "Deal", e, "labels=1").unwrap();
    let slim = listing::list(&db, &c, &root(), "Deal", e, "fields=id&labels=1").unwrap();
    assert_eq!(slim["total"], full["total"]);
    assert_eq!(slim["_labels"], full["_labels"]);
    assert_eq!(slim["items"][0].as_object().unwrap().len(), 4);
    let rec = keelson_core::get_one(&db, "Deal", "d").unwrap();
    let one = listing::get_one_shown(&db, &c, &root(), "Deal", e, rec, "fields=title&labels=1&ignored=true").unwrap();
    assert_eq!(one["title"], "Hello");
    assert_eq!(one["_labels"], full["_labels"]);
    assert!(one.get("amount").is_none());
}

#[test]
fn fields_hidden_or_unknown_is_the_same_400() {
    let (db, c) = open(include_str!("list_diff_contract.yaml"));
    for f in ["secret", "weighted_secret", "nope"] {
        let err = listing::list(&db, &c, &who("a", &["own"]), "Deal", &c["entities"]["Deal"], &format!("fields={f}")).unwrap_err();
        assert_eq!((err.0, err.1, err.3), (400,"unknown_field",Some("fields".into())));
    }
}

#[test]
fn fields_with_no_names_is_400() {
    let (db, c) = open(CONTRACT);
    for q in ["fields=", "fields=,", "fields=%20,%20"] {
        assert_eq!(listing::list(&db, &c, &root(), "Deal", &c["entities"]["Deal"], q).unwrap_err().1, "bad_request");
    }
    assert_eq!(listing::list(&db, &c, &root(), "Deal", &c["entities"]["Deal"], "fields=nope&limit=x").unwrap_err().1, "bad_request");
}

const BATCH: &str = r#"
entities:
  Parent:
    fields:
      title: {type: text}
      rate: {type: number}
    computed:
      count: {type: number, rollup: {entity: Child, via: parent, op: count}}
      total: {type: number, rollup: {entity: Child, via: parent, op: sum, field: net}}
  Child:
    fields:
      parent: {type: ref, entity: Parent}
      amount: {type: number}
    computed:
      net: {type: number, expr: "amount * parent.rate"}
"#;

// T11, T14, T15, T16: page reads are batched and totals equal individual GETs.
#[test]
fn a_page_of_rollups_reads_children_in_one_query() {
    let (db, c) = open(BATCH);
    for i in 0..50 {
        crate::test_support::insert_raw(&db,"Parent",&format!("p{i}"),Some("x"),Some("x"),&json!({"title":"P","rate":i}).to_string());
        for j in 0..3 { crate::test_support::insert_raw(&db,"Child",&format!("c{i}_{j}"),Some("x"),Some("x"),&json!({"parent":format!("p{i}"),"amount":j+1}).to_string()); }
    }
    let e = &c["entities"]["Parent"];
    let before = db.reads();
    listing::list(&db,&c,&root(),"Parent",e,"fields=title").unwrap();
    assert_eq!(db.reads().queries - before.queries, 2);
    let mut counts = vec![];
    for n in [5,20,50] {
        let before = db.reads();
        let out = listing::list(&db,&c,&root(),"Parent",e,&format!("limit={n}")).unwrap();
        counts.push(db.reads().queries - before.queries);
        for r in out["items"].as_array().unwrap() {
            let id = r["id"].as_str().unwrap();
            let one = keelson_core::fresh(&db,&c,"Parent",e,keelson_core::get_one(&db,"Parent",id).unwrap());
            assert_eq!(*r,one);
        }
    }
    assert_eq!(counts,vec![3,3,3]);
}

// T17
#[test]
fn sort_indexes_follow_the_contract() {
    let (db, mut c) = open(CONTRACT);
    let names = |db: &keelson_core::db::Db| db.prepare("SELECT name FROM sqlite_master WHERE type='index' AND tbl_name='Deal'").unwrap().query_map([], |r| r.get::<_,String>(0)).unwrap().flatten().collect::<Vec<_>>();
    for n in ["kx_Deal_~base","kx_Deal_title~a","kx_Deal_amount~a","kx_Deal_amount~d","kx_Deal_amount~k"] { assert!(names(&db).contains(&n.into()),"{n}"); }
    assert!(!names(&db).contains(&"kx_Deal_file~a".into()));
    c["entities"]["Deal"]["fields"]["amount"]["index"] = json!(false);
    keelson_core::ensure_tables(&db,&c).unwrap();
    assert!(!names(&db).contains(&"kx_Deal_amount~a".into()));
    assert!(names(&db).contains(&"kx_Deal_~base".into()));
}

// T2
#[test]
fn only_text_can_match_a_plain_value() {
    use listing::FilterClass::*;
    for v in ["abc","null","\"x\"","2026-01-01"] { assert_eq!(listing::classify_filter(v),Plain); }
    for v in ["true","false"] { assert_eq!(listing::classify_filter(v),Bool); }
    assert_eq!(listing::classify_filter(""),Empty);
    for v in ["5","-1.5","1e3"," 5","[1]","{}"] { assert_eq!(listing::classify_filter(v),Rust); }
}

// T19–T23, T25, T26, T33, T34, T36.
#[test]
fn exact_pages_and_null_boundaries_equal_the_reference() {
    let (db,c) = open(CONTRACT);
    let e = &c["entities"]["Deal"];
    for i in 0..1000 {
        crate::test_support::insert_raw(&db,"Deal",&format!("d{i:04}"),Some(if i%2==0 {"a"} else {"b"}),Some("x"),&json!({"title":if i%2==0 {"true"} else {""},"amount":if i<7 {Value::Null} else {json!(i%5)}}).to_string());
    }
    for q in ["limit=20","sort=-amount&limit=20&offset=500"] {
        let before = db.reads();
        let got = listing::list(&db,&c,&root(),"Deal",e,q).unwrap();
        assert!(db.reads().rows-before.rows <=22);
        assert_eq!(got,listing::reference(&db,&c,&root(),"Deal",e,q).unwrap());
    }
    for offset in (0..1001).step_by(50).chain(990..1001) { for limit in 0..4 { for sort in ["amount","-amount"] {
        let q = format!("sort={sort}&offset={offset}&limit={limit}");
        assert_eq!(listing::list(&db,&c,&root(),"Deal",e,&q),listing::reference(&db,&c,&root(),"Deal",e,&q));
    } } }
    for q in ["id=d0001", "id=", "created_at=a", "created_at=", "updated_at=x", "updated_at=", "title=true", "title=", "version=1&limit=3", "sort=id&limit=3", "sort=-updated_at&limit=3", "sort=version&limit=3", "title=%27%20OR%201=1%20--", "title=%25", "title=_"] {
        assert_eq!(listing::list(&db,&c,&root(),"Deal",e,q),listing::reference(&db,&c,&root(),"Deal",e,q),"{q}");
    }
    let actor=who("a",&["own"]);
    for q in ["sort=secret", "sort=-secret"] { assert_eq!(listing::list(&db,&c,&actor,"Deal",e,q),listing::list(&db,&c,&actor,"Deal",e,"")); }
    for q in ["secret=1","secret=abc"] { assert_eq!(listing::list(&db,&c,&actor,"Deal",e,q).unwrap_err().1,"unknown_filter"); }
    crate::test_support::insert_raw(&db,"Deal","mixed",Some("a"),Some("x"),r#"{"amount":true}"#);
    let before=db.reads();
    assert_eq!(listing::list(&db,&c,&root(),"Deal",e,"sort=amount&limit=3"),listing::reference(&db,&c,&root(),"Deal",e,"sort=amount&limit=3"));
    assert!(db.reads().rows-before.rows>=2002);
}

// T28–T30: translated counts, untranslatable fallback and corrupt predicate.
#[test]
fn a_wrong_translation_never_shows_a_record() {
    let contract = r#"
roles:
  own: {title: Own}
  wide: {title: Wide}
entities:
  Deal:
    fields:
      owner: {type: text}
      amount: {type: number}
    access:
      - {roles: [own], allow: [read], where: "owner == user.name"}
      - {roles: [wide], allow: [read], where: "amount > 100 || owner == user.name"}
"#;
    let (db,c)=open(contract);
    for i in 0..300 { crate::test_support::insert_raw(&db,"Deal",&format!("d{i:04}"),Some("x"),Some("x"),&json!({"owner":if i%3==0 {"a"} else {"b"},"amount":i}).to_string()); }
    let e=&c["entities"]["Deal"];
    let a=who("a",&["own"]);
    let before=db.reads();
    let out=listing::list(&db,&c,&a,"Deal",e,"limit=20").unwrap();
    assert_eq!(out["total"],100);
    assert!(db.reads().rows-before.rows>=300); // Reference verifies the translated count.
    listing::set_strategy(listing::Strategy::CorruptAccess);
    for q in ["limit=20", "limit=0", "limit=1"] {
        let out=listing::list(&db,&c,&a,"Deal",e,q);
        assert_eq!(out,listing::reference(&db,&c,&a,"Deal",e,q), "{q}");
    }
    listing::set_strategy(listing::Strategy::Auto);
    let a=who("a",&["wide"]);
    assert_eq!(listing::list(&db,&c,&a,"Deal",e,"limit=20"),listing::reference(&db,&c,&a,"Deal",e,"limit=20"));
}

// T3, T3b
#[test]
fn search_patterns_cover_every_match() {
    assert_eq!(listing::search_pattern("kit"),Some("%__t%".into()));
    assert_eq!(listing::search_pattern("50%_off"),Some(r"%50\%\_off%".into()));
    for s in ["café","a\"b","a\\b","tab\t",""] { assert_eq!(listing::search_pattern(s),None); }
}
#[test]
fn only_two_characters_lowercase_into_ascii() {
    let found: Vec<char> = (128..=0x10ffff).filter_map(char::from_u32).filter(|c| c.to_lowercase().any(|x| x.is_ascii())).collect();
    assert_eq!(found,vec!['İ','K']);
}

// T31, T32, T36
#[test]
fn search_matches_as_before_for_awkward_text() {
    let (db,c)=open(CONTRACT);
    crate::test_support::insert_raw(&db,"Deal","special-id",Some("2026-01-01"),Some("2026-01-02"),&json!({"title":"K İ ÉCOLE straße ΣΑΣ 50%_ \\","secret":987654321}).to_string());
    let e=&c["entities"]["Deal"];
    for q in ["k","i","K","%C4%B0","%C3%A9","%C3%89","ss","%C3%9F","%CF%83","50%25","_","%22","%5C","2026","special-id","987654321"] {
        for a in [root(),who("a",&["own"])] { let q=format!("q={q}"); assert_eq!(listing::list(&db,&c,&a,"Deal",e,&q),listing::reference(&db,&c,&a,"Deal",e,&q),"{q}"); }
    }
    assert_eq!(listing::list(&db,&c,&who("a",&["own"]),"Deal",e,"q=987654321").unwrap()["total"],0);
}

// T43–T45
#[test]
fn the_form_loads_no_pickers_up_front() {
    let ui=include_str!("../../../ui/index.html");
    let form=ui.split("async function form(").nth(1).unwrap().split("\nfunction ").next().unwrap();
    assert!(!form.contains("refList("));
    assert!(!form.contains("'/people'"));
    assert!(ui.split("function refInput(").nth(1).unwrap().split("\nfunction ").next().unwrap().contains("focus"));
    assert!(ui.split("async function load(").nth(1).unwrap().split("\nfunction ").next().unwrap().contains("fields"));
    assert!(ui.split("function refList(").nth(1).unwrap().split("\nfunction ").next().unwrap().contains("fields=id"));
    assert!(ui.split("const open1=").nth(1).unwrap().split("if(phone)").next().unwrap().contains("api('GET','/records/'"));
}

// T40–T42: typed MCP equality is independent of REST coercion.
#[test]
fn mcp_typed_filters_keep_their_meaning() {
    let (db,c)=open(CONTRACT);
    for i in 0..500 { crate::test_support::insert_raw(&db,"Deal",&format!("d{i}"),Some("x"),Some("x"),&json!({"title":if i==0 {json!(5)} else {json!("Won")},"amount":5000}).to_string()); }
    let mut app=keelson_core::App {db,contract:c,contract_path:String::new(),throttle:keelson_core::users::Throttle::default(),files:None};
    let call=|app: &mut keelson_core::App, a: &keelson_core::auth::Actor, name: &str, args: Value| {
        let out=keelson_core::mcp::handle(app,a,&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}})).unwrap();
        serde_json::from_str::<Value>(out["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    let before=app.db.reads();
    let out=call(&mut app,&root(),"list_records",json!({"entity":"Deal","limit":10,"fields":["title"]}));
    assert_eq!(out["returned"],10);assert_eq!(out["total"],500);assert!(app.db.reads().rows-before.rows<=12);
    assert!(out["items"][0].get("amount").is_none());
    for (filter,total) in [(json!({"amount":5000}),500),(json!({"title":"5"}),0),(json!({"nope":"x"}),0),(json!({"title":""}),0),(json!({"title":"Won"}),499)] {
        let out=call(&mut app,&root(),"list_records",json!({"entity":"Deal","filter":filter,"fields":["title"]}));
        assert_eq!(out["total"],total,"{out}");
    }
    let out=call(&mut app,&root(),"get_record",json!({"entity":"Deal","id":"d0","fields":["title"]}));
    assert!(out.get("amount").is_none());
    let out=call(&mut app,&who("a",&["own"]),"list_records",json!({"entity":"Deal","fields":["secret"]}));
    assert_eq!(out["code"],"unknown_field");
}

// T13
#[test]
fn labels_follow_only_requested_refs() {
    let (db,c)=open(include_str!("list_diff_contract.yaml"));
    crate::test_support::insert_raw(&db,"Account","a",Some("x"),Some("x"),r#"{"name":"Account"}"#);
    crate::test_support::insert_raw(&db,"Deal","d",Some("x"),Some("x"),r#"{"title":"Deal","account":"a"}"#);
    for (fields,expected) in [("title",false),("title,account",true)] {
        let out=listing::list(&db,&c,&root(),"Deal",&c["entities"]["Deal"],&format!("fields={fields}&labels=1")).unwrap();
        assert_eq!(out["_labels"].get("Account").is_some(),expected);
    }
}

// T47: the loader gets raw parents, including hidden stored computed inputs.
#[test]
fn children_read_their_parent_as_stored_not_as_the_caller_sees_it() {
    let (db,c)=open(include_str!("list_diff_contract.yaml"));
    crate::test_support::insert_raw(&db,"Deal","d",Some("x"),Some("x"),r#"{"title":"Deal","secret":200,"owner":"a"}"#);
    crate::test_support::insert_raw(&db,"Line","l",Some("x"),Some("x"),r#"{"deal":"d","qty":2,"price":10}"#);
    // Check the internal child computation directly as well: hiding may
    // legitimately remove a total itself under this contract's read rules.
    let loader=keelson_core::lookups::Loader::new(&db,&c);
    loader.know_stored("Deal",&keelson_core::get_one(&db,"Deal","d").unwrap());
    let mut line=keelson_core::get_one(&db,"Line","l").unwrap();
    loader.attach("Line",&c["entities"]["Line"],&mut line,0);
    keelson_engine::apply_computed(&c["entities"]["Line"],&mut line);
    assert_eq!(line["net"].as_f64(),Some(22.0));
    let full=keelson_core::fresh(&db,&c,"Deal",&c["entities"]["Deal"],keelson_core::get_one(&db,"Deal","d").unwrap());
    assert_eq!(full["line_total"].as_f64(),Some(22.0));
    for q in ["fields=line_total", ""] {
        let out=listing::list(&db,&c,&root(),"Deal",&c["entities"]["Deal"],q).unwrap();
        assert_eq!(out["items"][0]["line_total"],full["line_total"]);
    }
    for q in ["", "fields=title,lines,part_count"] {
        let own=listing::list(&db,&c,&who("a",&["own"]),"Deal",&c["entities"]["Deal"],q).unwrap();
        let root=listing::list(&db,&c,&root(),"Deal",&c["entities"]["Deal"],q).unwrap();
        for key in ["lines","part_count"] {assert_eq!(own["items"][0][key],root["items"][0][key]);}
        assert!(own["items"][0].get("secret").is_none());
        let mut expected=full.clone();
        keelson_core::access::strip(&mut expected,&keelson_core::access::hidden(&c,&c["entities"]["Deal"],&who("a",&["own"])));
        if !q.is_empty() {listing::project(&mut expected,Some(&["title","lines","part_count"].into_iter().map(String::from).collect()));}
        assert_eq!(own["items"][0],expected);
    }
}

// T6, T18, T46: use the same builders as DDL and page SQL.
fn plans(db: keelson_core::db::Db, c: Value) {
    use keelson_core::db::SortKind;
    let e=&c["entities"]["Deal"];
    for i in 0..2000 { crate::test_support::insert_raw(&db,"Deal",&format!("d{i}"),Some("x"),Some("x"),&json!({"title":format!("T{i}"),"amount":i}).to_string()); }
    db.execute_batch("ANALYZE").unwrap();
    let explain=|sql: &str| {
        let prefix=if db.is_postgres(){"EXPLAIN"}else{"EXPLAIN QUERY PLAN"};
        db.prepare(&format!("{prefix} {sql}")).unwrap().query_map([],|r|r.get::<_,String>(if db.is_postgres(){0}else{3})).unwrap().flatten().collect::<Vec<_>>().join("\n")
    };
    for (f,kind,desc) in [("amount",SortKind::Number,false),("amount",SortKind::Number,true),("title",SortKind::Text,true)] {
        let key=db.sort_key(f,kind);
        let plan=explain(&format!("SELECT id,version,created_at,updated_at,data FROM \"Deal\" WHERE created_at IS NOT NULL AND updated_at IS NOT NULL AND {key} IS NOT NULL ORDER BY {key} {}, {} LIMIT 20",if desc{"DESC"}else{"ASC"},db.order_tail()));
        assert!(plan.contains(&db.sort_index_name("Deal",f,if desc{"d"}else{"a"})),"{plan}");
        assert!(!plan.contains("USE TEMP B-TREE"),"{plan}");
        let plan=explain(&format!("SELECT 1 FROM \"Deal\" WHERE {} = 1 LIMIT 1",db.offkind(f,kind)));
        assert!(plan.contains(&db.sort_index_name("Deal",f,"k")),"{plan}");
    }
    let plan=explain(&format!("SELECT id,version,created_at,updated_at,data FROM \"Deal\" WHERE created_at IS NOT NULL AND updated_at IS NOT NULL ORDER BY {} LIMIT 20",db.order_tail()));
    assert!(!plan.contains("USE TEMP B-TREE"),"{plan}");
    if !db.is_postgres() {assert!(explain("SELECT COUNT(*) FROM \"Deal\" WHERE created_at IS NOT NULL AND updated_at IS NOT NULL").contains("kx_Deal_~base"));}
    let _=e;
    if db.is_postgres() {
        let names:Vec<_>=["a","d","k"].iter().map(|suffix|db.sort_index_name(&"E".repeat(40),&"f".repeat(40),suffix)).collect();
        assert!(names.iter().all(|n|n.len()<=63));assert_ne!(names[0],names[1]);assert_ne!(names[1],names[2]);
    }
}
#[test]
fn sqlite_plans_use_the_sort_indexes(){let (db,c)=open(CONTRACT);plans(db,c);}
#[test]
fn postgres_plans_use_the_sort_indexes(){if let Some((db,c))=crate::test_support::pg(CONTRACT){plans(db,c);}}

// T5: grammar classification and bound predicates, with both dialects in PG runs.
fn access_shapes(db: &keelson_core::db::Db, c: &Value) {
    use keelson_core::access::{read_sql,AccessSql};
    let mut e=c["entities"]["Deal"].clone();
    for rule in ["owner == user.name","account.owner.login == user.name","owner == user.name || account.region == 'North'","'boss' in user.roles || owner == user.name","today() >= '2026-01-01' && owner == user.name","today() >= '2099-01-01' || owner == user.name"] {
        e["access"]=json!([{"roles":["own"],"allow":["read"],"where":rule}]);
        let AccessSql::Pred(sql,params)=read_sql(db,c,&e,&who("a",&["own"])) else {panic!("{rule}")};
        assert!(sql.contains("?1"),"{sql}");assert!(!params.is_empty());
    }
    for rule in ["owner != user.name","owner == ''","amount > 5","weighted == 'a'","account.owner.name.foo.bar == user.name"] {
        e["access"]=json!([{"roles":["own"],"allow":["read"],"where":rule}]);
        assert!(matches!(read_sql(db,c,&e,&who("a",&["own"])),AccessSql::Untranslatable),"{rule}");
    }
    e["access"]=json!([{"roles":["own"],"allow":["read"],"where":"owner == user.name"}]);
    assert!(matches!(read_sql(db,c,&e,&who("",&["own"])),AccessSql::Untranslatable));
    let AccessSql::Pred(sql,_)=read_sql(db,c,&e,&who("a",&[])) else {panic!()};assert_eq!(sql,"1 = 0");
    let AccessSql::Pred(sql,_)=read_sql(db,c,&e,&who("a",&["own"])) else {panic!()};
    let expected=if db.is_postgres(){"((jsonb_typeof(data::jsonb -> 'owner') = 'string' AND (data::jsonb ->> 'owner') = ?1))"}else{"((json_type(data, '$.\"owner\"') = 'text' AND json_extract(data, '$.\"owner\"') = ?1))"};
    assert_eq!(sql,expected);
}
#[test]
fn access_rules_translate_only_known_shapes(){let (db,c)=open(include_str!("list_diff_contract.yaml"));access_shapes(&db,&c);}
#[test]
fn access_rules_translate_only_known_shapes_postgres(){if let Some((db,c))=crate::test_support::pg(include_str!("list_diff_contract.yaml")){access_shapes(&db,&c);}}

// T27
#[test]
fn a_datetime_filter_written_with_an_offset_matches() {
    let (db,c)=open(include_str!("list_diff_contract.yaml"));
    crate::test_support::insert_raw(&db,"Deal","d",Some("x"),Some("x"),r#"{"at":"2026-11-29T01:30:00Z"}"#);
    let q="at=2026-11-29T09:30:00%2B08:00&fields=id";
    let before=db.reads();
    let out=listing::list(&db,&c,&root(),"Deal",&c["entities"]["Deal"],q).unwrap();
    assert_eq!(out["total"],1);assert_eq!(db.reads().queries-before.queries,2);
}

// T15: six aggregations reuse exactly the same child work and link reads.
#[test]
fn each_child_is_worked_out_once() {
    let (db,mut c)=open(BATCH);
    for i in 0..20 {
        crate::test_support::insert_raw(&db,"Parent",&format!("p{i}"),Some("x"),Some("x"),r#"{"rate":2}"#);
        crate::test_support::insert_raw(&db,"Child",&format!("c{i}"),Some("x"),Some("x"),&json!({"parent":format!("p{i}"),"amount":3}).to_string());
    }
    c["entities"]["Parent"]["computed"].as_object_mut().unwrap().remove("count");
    let before=db.reads();
    let one=listing::list(&db,&c,&root(),"Parent",&c["entities"]["Parent"],"limit=20").unwrap();
    let single=db.reads().queries-before.queries;
    for i in 0..5 {c["entities"]["Parent"]["computed"][format!("sum{i}")]=c["entities"]["Parent"]["computed"]["total"].clone();}
    let before=db.reads();
    let six=listing::list(&db,&c,&root(),"Parent",&c["entities"]["Parent"],"limit=20").unwrap();
    assert!(db.reads().queries-before.queries<=single+1);
    for (a,b) in one["items"].as_array().unwrap().iter().zip(six["items"].as_array().unwrap()) {for i in 0..5 {assert_eq!(a["total"],b[format!("sum{i}")]);}}
}

// T20: indexed datetime pages skip in SQL.
#[test]
fn a_sorted_page_reads_only_the_page() {
    let contract=CONTRACT.replace("      file: {type: file}","      file: {type: file}\n      at: {type: datetime, index: true}");
    let (db,c)=open(&contract);
    for i in 0..1000 {crate::test_support::insert_raw(&db,"Deal",&format!("d{i}"),Some("x"),Some("x"),&json!({"at":format!("2026-01-{:02}T00:00:00Z",i%28+1)}).to_string());}
    let before=db.reads();
    let out=listing::list(&db,&c,&root(),"Deal",&c["entities"]["Deal"],"sort=-at&offset=500&limit=20").unwrap();
    assert_eq!(out["items"].as_array().unwrap().len(),20);assert!(db.reads().rows-before.rows<=22);
}

// T25
#[test]
fn boolean_and_empty_filters_are_exact() {
    let contract=CONTRACT.replace("      file: {type: file}","      file: {type: file}\n      flag: {type: bool}\n      notes: {type: text}");
    let (db,c)=open(&contract);
    for (i,v) in [json!({"flag":true}),json!({"flag":"true","notes":""}),json!({"flag":false,"notes":null}),json!({"flag":"false","notes":"x"})].iter().enumerate(){crate::test_support::insert_raw(&db,"Deal",&format!("d{i}"),Some("x"),Some("x"),&v.to_string());}
    for q in ["flag=true","flag=false","notes="] {
        let before=db.reads();let out=listing::list(&db,&c,&root(),"Deal",&c["entities"]["Deal"],q).unwrap();
        assert_eq!(db.reads().queries-before.queries,2);
        assert_eq!(out,listing::reference(&db,&c,&root(),"Deal",&c["entities"]["Deal"],q).unwrap());
    }
}

// T28: linked rules count only owned accounts, fetching page-size records.
#[test]
fn a_rep_sees_and_counts_only_their_records() {
    let (db,c)=open(include_str!("list_diff_contract.yaml"));
    for (id,login) in [("p1","a"),("p2","b")] {crate::test_support::insert_raw(&db,"Person",id,Some("x"),Some("x"),&json!({"login":login}).to_string());}
    for i in 0..30 {crate::test_support::insert_raw(&db,"Account",&format!("a{i}"),Some("x"),Some("x"),&json!({"owner":if i<10 {"p1"}else{"p2"}}).to_string());}
    for i in 0..300 {crate::test_support::insert_raw(&db,"Deal",&format!("d{i:03}"),Some("x"),Some("x"),&json!({"account":format!("a{}",i%30)}).to_string());}
    let before=db.reads();let out=listing::list(&db,&c,&who("a",&["linked"]),"Deal",&c["entities"]["Deal"],"fields=id&limit=20").unwrap();
    assert_eq!(out["total"],100);assert!(db.reads().rows-before.rows>=300); // Rust verifies the count.
    assert_eq!(out,listing::reference(&db,&c,&who("a",&["linked"]),"Deal",&c["entities"]["Deal"],"fields=id&limit=20").unwrap());
}


#[test]
fn meta_version_sort_preserves_f64_ties() {
    let (db,c)=open(CONTRACT);
    for (id,version) in [("a",9007199254740993i64),("b",9007199254740992i64)] {
        db.execute("INSERT INTO \"Deal\" (id, version, created_at, updated_at, data) VALUES (?1, ?2, 'x', 'x', '{}')",params![id,version]).unwrap();
    }
    for q in ["sort=version", "sort=-version"] {assert_eq!(listing::list(&db,&c,&root(),"Deal",&c["entities"]["Deal"],q),listing::reference(&db,&c,&root(),"Deal",&c["entities"]["Deal"],q));}
}

#[test]
fn list_boss_can_project_secret() {
    let (db,c)=open(include_str!("list_diff_contract.yaml"));
    crate::test_support::insert_raw(&db,"Deal","d",Some("x"),Some("x"),r#"{"secret":42}"#);
    let (status, out)=keelson_core::handle(&db,&c,&who("boss", &["boss"]),"GET","/api/v1/records/Deal?fields=secret","").unwrap();
    assert_eq!(status,200);
    assert_eq!(out["items"][0]["secret"],42);
}

#[test]
fn list_reference_loader_keeps_only_page_rows() {
    let (db,c)=open(BATCH);
    for i in 0..2000 { crate::test_support::insert_raw(&db,"Parent",&format!("p{i}"),Some("x"),Some("x"), &json!({"title":"large".repeat(100),"rate":2}).to_string()); }
    let out=listing::reference(&db,&c,&root(),"Parent",&c["entities"]["Parent"],"limit=5").unwrap();
    assert_eq!(out["total"],2000);
    assert_eq!(listing::last_loader_cache_size(),5);
    let out=listing::list(&db,&c,&root(),"Parent",&c["entities"]["Parent"],"rate=2&limit=5").unwrap();
    assert_eq!(out["total"],2000);
    assert_eq!(listing::last_loader_cache_size(),5);
}

fn sql_error_fallback(db: keelson_core::db::Db, c: Value) {
    // No expression index: PostgreSQL must accept the raw text on write,
    // then fail its jsonb cast during the exact filter query.
    crate::test_support::insert_raw(&db,"Deal","bad",Some("x"),Some("x"), &json!({"title":"bad\u{0000}value"}).to_string());
    let e=&c["entities"]["Deal"];
    let q="title=other&limit=1";
    assert_eq!(listing::list(&db,&c,&root(),"Deal",e,q), listing::reference(&db,&c,&root(),"Deal",e,q));
    listing::set_strategy(listing::Strategy::SqlError);
    let out=listing::list(&db,&c,&root(),"Deal",e,"limit=1");
    listing::set_strategy(listing::Strategy::Auto);
    assert_eq!(out,listing::reference(&db,&c,&root(),"Deal",e,"limit=1"));
    assert!(out.is_ok());
    assert!(listing::path_counts()[2]>0);
}
#[test]
fn list_sql_errors_fall_back_sqlite() {
    let (db,c)=open(&CONTRACT.replace(", index: true", ""));
    sql_error_fallback(db,c);
}
#[test]
fn list_sql_errors_fall_back_postgres() {
    if let Some((db,c))=crate::test_support::pg(&CONTRACT.replace(", index: true", "")) { sql_error_fallback(db,c); }
}

#[test]
fn list_version_only_search_and_injection_inputs() {
    let (db,c)=open(CONTRACT);
    crate::test_support::insert_raw(&db,"Deal","d",Some("x"),Some("x"),r#"{"title":"safe"}"#);
    db.execute("UPDATE \"Deal\" SET version=987654", []).unwrap();
    let e=&c["entities"]["Deal"];
    assert_eq!(listing::list(&db,&c,&root(),"Deal",e,"q=987654").unwrap()["total"],0);
    for value in ["%27%20OR%201%3D1%20--", "%25", "_", "%5C", "%22", "%27%3B%20DROP%20TABLE%20Deal%3B--"] {
        for key in ["q","title","sort"] {
            let q=format!("{key}={value}");
            assert_eq!(listing::list(&db,&c,&root(),"Deal",e,&q),listing::reference(&db,&c,&root(),"Deal",e,&q),"{q}");
        }
    }
    assert_eq!(listing::list(&db,&c,&root(),"Deal",e,"").unwrap()["total"],1);
}

#[test]
fn list_user_input_preserves_literal_current_user() {
    let ui=include_str!("../../../ui/index.html");
    let user=ui.split("case'user':{const chosen=").nth(1).unwrap().split(";const i=").next().unwrap();
    assert!(user.contains("(!rec&&v==='current_user')"));
}

#[test]
fn list_begin_transaction_documentation_stays_on_begin() {
    let source=include_str!("../../keelson-core/src/db.rs");
    let docs=source.split("/// Start a transaction.").nth(1).unwrap().split("fn begin(").next().unwrap();
    assert!(!docs.contains("fn begin_read"));
}

#[test]
fn list_mcp_matches_old_typed_filter_and_page_implementation() {
    let contract=CONTRACT.replace("      file: {type: file}","      file: {type: file}\n      stage: {type: enum, values: [Open, Won]}\n      at: {type: datetime}");
    let (db,c)=open(&contract);
    for i in 0..500 { crate::test_support::insert_raw(&db,"Deal",&format!("d{i}"),Some("x"),Some("x"),&json!({"title":if i==0 {json!(5)} else {json!("Won")},"stage":if i%2==0 {"Won"} else {"Open"},"amount":5000,"at":"2026-11-29T01:30:00Z"}).to_string()); }
    let mut app=keelson_core::App {db,contract:c,contract_path:String::new(),throttle:keelson_core::users::Throttle::default(),files:None};
    let call=|app: &mut keelson_core::App, actor: &keelson_core::auth::Actor, args: Value| {
        let out=keelson_core::mcp::handle(app,actor,&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"list_records","arguments":args}})).unwrap();
        serde_json::from_str::<Value>(out["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    for filter in [json!({}),json!({"amount":5000}),json!({"title":"5"}),json!({"title":""}),json!({"nope":"x"}),json!({"stage":"Won"}),json!({"at":"2026-11-29T09:30:00+08:00"}),json!({"at":"2026-11-29T01:30:00Z"})] {
        // The old MCP implementation fetched full visible records, then
        // used JSON equality, then paged and projected them in Rust.
        let e=&app.contract["entities"]["Deal"];
        let mut rows=listing::reference(&app.db,&app.contract,&root(),"Deal",e,"").unwrap()["items"].as_array().unwrap().clone();
        rows.retain(|row| filter.as_object().unwrap().iter().all(|(k,v)| row.get(k)==Some(v)));
        let total=rows.len();
        let mut rows:Vec<_>=rows.into_iter().skip(3).take(10).collect();
        for row in &mut rows {listing::project(row,Some(&["title".to_owned()].into_iter().collect()));}
        let next=3+rows.len();
        let mut expected=json!({"total":total,"returned":rows.len(),"items":rows});
        if next<total {expected["next_offset"]=json!(next);}
        let before=app.db.reads();
        let got=call(&mut app,&root(),json!({"entity":"Deal","filter":filter,"limit":10,"offset":3,"fields":["title"]}));
        assert_eq!(got,expected,"{filter}");
        if filter.get("stage").is_some() {assert!(app.db.reads().rows-before.rows<=12);}
    }
    let denied=call(&mut app,&who("a",&["own"]),json!({"entity":"Deal","filter":{"secret":"x"}}));
    assert_eq!(denied["code"],"unknown_filter");
}

#[test]
fn list_null_boundary_at_every_offset() {
    let (db,c)=open(CONTRACT);
    for i in 0..12 {crate::test_support::insert_raw(&db,"Deal",&format!("d{i}"),Some("x"),Some("x"),&json!({"amount":if i<5 {Value::Null} else {json!(i%3)}}).to_string());}
    for offset in 0..=12 {for limit in 0..=4 {for sort in ["amount","-amount"] {
        let q=format!("sort={sort}&offset={offset}&limit={limit}");
        assert_eq!(listing::list(&db,&c,&root(),"Deal",&c["entities"]["Deal"],&q),listing::reference(&db,&c,&root(),"Deal",&c["entities"]["Deal"],&q),"{q}");
    }}}
}

#[test]
fn list_mcp_range_and_in_share_rest_validation_and_timezone() {
    let (db, c) = open(include_str!("list_diff_contract.yaml"));
    for (id, at, stage) in [("a", "2026-10-31T15:59:59Z", "Open"), ("b", "2026-10-31T16:00:00Z", "Won"), ("c", "2026-11-30T15:59:59Z", "Lost"), ("d", "2026-11-30T16:00:00Z", "Won")] {
        crate::test_support::insert_raw(&db, "Deal", id, Some("x"), Some("x"), &json!({"at":at,"stage":stage,"amount":10,"secret":10,"secret_text":stage}).to_string());
    }
    let mut app = keelson_core::App {db,contract:c,contract_path:String::new(),throttle:keelson_core::users::Throttle::default(),files:None};
    let call = |app: &mut keelson_core::App, actor: &keelson_core::auth::Actor, filter: Value| {
        let out = keelson_core::mcp::handle(app, actor, &json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"list_records","arguments":{"entity":"Deal","filter":filter,"limit":1,"fields":["at"]}}})).unwrap();
        serde_json::from_str::<Value>(out["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    let out = call(&mut app, &root(), json!({"at.from":"2026-11-01","at.to":"2026-11-30","stage.in":"Won,Lost","amount.from":10}));
    assert_eq!(out["total"], 2);
    assert_eq!(out["returned"], 1);
    assert_eq!(out["next_offset"], 1);
    for (filter, code) in [
        (json!({"stage.in":""}), "bad_filter"),
        (json!({"at.wrong":"2026-11-01"}), "unknown_filter"),
        (json!({"nope.from":1}), "unknown_filter"),
    ] { assert_eq!(call(&mut app, &root(), filter)["code"], code); }
    for filter in [json!({"secret.from":1}), json!({"secret_text.in":"Won,Lost"})] {
        assert_eq!(call(&mut app, &who("a", &["own"]), filter.clone())["code"], "unknown_filter");
        assert!(call(&mut app, &who("a", &["boss"]), filter)["total"].as_u64().unwrap() > 0);
    }
}

#[test]
fn list_created_at_range_keeps_milliseconds_at_both_ends() {
    let (db, c) = open(include_str!("list_diff_contract.yaml"));
    for (id, at) in [("a", "2026-10-31T15:59:59.999Z"), ("b", "2026-10-31T16:00:00.000Z"), ("c", "2026-11-30T15:59:59.999Z"), ("d", "2026-11-30T16:00:00.000Z")] {
        crate::test_support::insert_raw(&db, "Deal", id, Some(at), Some(at), &json!({"stage":"Open","amount":1}).to_string());
    }
    let e = &c["entities"]["Deal"];
    let q = "created_at.from=2026-11-01&created_at.to=2026-11-30";
    let out = listing::list(&db, &c, &root(), "Deal", e, q).unwrap();
    let ids: Vec<&str> = out["items"].as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["c", "b"], "{out}");
    assert_eq!(out, listing::reference(&db, &c, &root(), "Deal", e, q).unwrap());
}

#[test]
fn list_id_in_returns_exactly_those_records_with_labels() {
    let (db, c) = open(include_str!("list_diff_contract.yaml"));
    for id in ["a", "b", "c"] {
        crate::test_support::insert_raw(&db, "Deal", id, Some("x"), Some("x"), &json!({"stage":"Open","amount":1}).to_string());
    }
    let e = &c["entities"]["Deal"];
    let q = "id.in=a,c&labels=1";
    let out = listing::list(&db, &c, &root(), "Deal", e, q).unwrap();
    let ids: Vec<&str> = out["items"].as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["a", "c"], "{out}");
    assert_eq!(out, listing::reference(&db, &c, &root(), "Deal", e, q).unwrap());
}

#[test]
fn a_list_without_a_starting_order_puts_the_newest_record_made_first() {
    let (db, c) = open(include_str!("list_diff_contract.yaml"));
    assert!(c["entities"]["Deal"].get("sort").is_none(), "the contract names no starting order");
    for (id, at) in [("old", "2026-11-01T00:00:00.000Z"), ("new", "2026-11-03T00:00:00.000Z"), ("mid", "2026-11-02T00:00:00.000Z")] {
        crate::test_support::insert_raw(&db, "Deal", id, Some(at), Some(at), &json!({"stage":"Open","amount":1}).to_string());
    }
    let e = &c["entities"]["Deal"];
    let ids = |q: &str| -> Vec<String> { listing::list(&db, &c, &root(), "Deal", e, q).unwrap()["items"].as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap().to_string()).collect() };
    assert_eq!(ids(""), ["new", "mid", "old"]);
    assert_eq!(ids("limit=2"), ["new", "mid"]);
    assert_eq!(ids("limit=2&offset=2"), ["old"]);
    assert_eq!(ids("sort=created_at"), ["old", "mid", "new"], "the order a person asks for still wins");
    assert_eq!(listing::list(&db, &c, &root(), "Deal", e, "limit=2"), listing::reference(&db, &c, &root(), "Deal", e, "limit=2"));
}

// A `card` makes list_records a compact summary unless the caller asks for more.
#[test]
fn mcp_lists_a_card_entity_as_a_compact_summary() {
    let contract = CONTRACT.replace("    label: title\n", "    label: title\n    card: { badge: stage, amount: amount, meta: [secret, days] }\n")
        .replace("      file: {type: file}\n", "      file: {type: file}\n      stage: {type: enum, values: [Open, Won]}\n      days: {type: number}\n      note: {type: text}\n      currency: {type: text}\n");
    let (db, c) = open(&contract);
    for i in 0..3 { crate::test_support::insert_raw(&db, "Deal", &format!("d{i}"), Some("x"), Some("x"), &json!({"title": format!("T{i}"), "amount": 10, "secret": 7, "stage": "Open", "days": i, "note": if i == 0 {"keep"} else {"drop"}, "currency": "MYR"}).to_string()); }
    let mut app = keelson_core::App {db, contract: c, contract_path: String::new(), throttle: keelson_core::users::Throttle::default(), files: None};
    let call = |app: &mut keelson_core::App, a: &keelson_core::auth::Actor, args: Value| {
        let out = keelson_core::mcp::handle(app, a, &json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"list_records","arguments":args}})).unwrap();
        serde_json::from_str::<Value>(out["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    let boss = who("b", &["boss"]);
    let out = call(&mut app, &boss, json!({"entity": "Deal"}));
    assert_eq!(out["summary"]["fields"], json!(["title", "amount", "stage", "secret", "days", "currency"]), "{out}");
    let r = &out["items"][0];
    assert!(r.get("note").is_none() && r.get("title").is_some() && r.get("secret").is_some() && r.get("id").is_some(), "{r}");
    // a card field this caller may not read is left out, and the call still works
    let out = call(&mut app, &who("a", &["own"]), json!({"entity": "Deal"}));
    assert_eq!(out["summary"]["fields"], json!(["title", "amount", "stage", "days", "currency"]), "{out}");
    assert!(out["items"][0].get("secret").is_none());
    // a filter on a field outside the card still filters, on both paths
    for filter in [json!({"note": "keep"}), json!({"note.in": "keep"})] {
        let out = call(&mut app, &boss, json!({"entity": "Deal", "filter": filter}));
        assert_eq!(out["total"], 1, "{filter} {out}");
        assert!(out["items"][0].get("note").is_none());
    }
    // all_fields or fields: as before, no summary
    let out = call(&mut app, &boss, json!({"entity": "Deal", "all_fields": true}));
    assert!(out.get("summary").is_none() && out["items"][0]["note"].is_string(), "{out}");
    let out = call(&mut app, &boss, json!({"entity": "Deal", "fields": ["note"]}));
    assert!(out.get("summary").is_none() && out["items"][0]["note"].is_string() && out["items"][0].get("title").is_none(), "{out}");
}

// `input: barcode` marks a text field filled in by a scanner: /meta carries it for forms and agents.
#[test]
fn a_barcode_input_is_only_for_text_fields() {
    let check = |f: Value| keelson_core::display::check(&json!({"entities": {"Pick": {"fields": {"scanned": f}}}})).join("\n");
    assert_eq!(check(json!({"type": "text", "input": "barcode"})), "");
    assert!(check(json!({"type": "number", "input": "barcode"})).contains("Pick.fields.scanned.input: `barcode` is for a text field"));
    assert!(check(json!({"type": "text", "input": "camera"})).contains("Pick.fields.scanned.input: must be `barcode`"));
}
