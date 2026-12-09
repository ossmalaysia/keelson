// `list_people` (MCP) and GET /api/v1/users: an account's app roles are readable only by an admin
// (owner scope), whoever asks and however (a key, a person through MCP); never a password hash.
use keelson_core::{auth::{Actor, Scope, Via}, users, App};
use serde_json::json;

fn app() -> App {
    let db = crate::open_db(":memory:").unwrap();
    let contract = json!({"app":{"name":"test"},"roles":{"engineer":{"title":"Engineer"},"admin":{"title":"Administrator"}},"entities":{
        "Staff":{"fields":{"name":{"type":"text"},"login":{"type":"user"}},"access":[{"roles":["engineer"],"allow":["read"]},{"roles":["admin"],"allow":["all"]}]}}});
    keelson_core::ensure_tables(&db, &contract).unwrap();
    users::create(&db, "ali", "Long-enough-pass-1", Scope::Use).unwrap();
    users::set_roles(&db, "ali", &["engineer".to_string()]).unwrap();
    App { db, contract, contract_path: String::new(), throttle: users::Throttle::default(), files: None }
}

fn actor(scope: Scope, key: bool, roles: &[&str]) -> Actor {
    Actor { via: Via::Mcp, client: Some("test".into()), owner: None, name: "caller".into(), scope, all_data: false, key, roles: roles.iter().map(|r| r.to_string()).collect() }
}

#[test]
fn list_people_is_for_admins_only_and_gives_roles() {
    let mut app = app();
    for scope in [Scope::Use, Scope::Build, Scope::Owner] {
        for key in [false, true] {
            // an app role (even the contract's admin) does not unlock account roles: only owner scope does
            let a = actor(scope, key, &["admin", "engineer"]);
            let tools = keelson_core::mcp::handle(&mut app, &a, &json!({"id":1,"method":"tools/list"})).unwrap();
            let names: Vec<_> = tools["result"]["tools"].as_array().unwrap().iter().filter_map(|v| v["name"].as_str()).collect();
            assert_eq!(names.contains(&"list_people"), scope == Scope::Owner, "{scope:?} key={key}");
            let reply = keelson_core::mcp::handle(&mut app, &a, &json!({"id":2,"method":"tools/call","params":{"name":"list_people","arguments":{}}})).unwrap();
            let text = reply.to_string();
            let refused = reply.get("error").is_some() || reply["result"]["isError"] == json!(true);
            assert_eq!(refused, scope != Scope::Owner, "{scope:?} key={key}: {text}");
            if scope == Scope::Owner {
                assert!(text.contains("ali") && text.contains("engineer"), "{text}");
            } else {
                assert!(!text.contains("engineer"), "roles leaked to {scope:?}: {text}");
            }
            assert!(!text.contains("Long-enough-pass-1") && !text.contains("$argon") && !text.contains("hash"), "{text}");
        }
    }
}
