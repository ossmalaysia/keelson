//! The guides an AI assistant needs to work with Keelson, for any AI client:
//! served over MCP as resources and prompts, and written into a project by
//! `keelson skills install` (AGENTS.md, GEMINI.md, Claude Code skills, Cursor
//! rules). The two hand-written guides live in `skills/`; the guide to one
//! app is worked out from `/api/v1/meta`, so it shows only what the caller
//! may know.
use crate::auth::{Actor, Scope};
use crate::App;
use serde_json::{json, Value};

/// How to build or change an app on Keelson (contract, dev server, proposals).
pub const BUILD: &str = include_str!("../../../skills/keelson/SKILL.md");
/// How to move an existing app and its data onto Keelson.
pub const PORT: &str = include_str!("../../../skills/keelson-port/SKILL.md");

pub const BUILD_URI: &str = "keelson://skills/keelson";
pub const PORT_URI: &str = "keelson://skills/port";
pub const APP_URI: &str = "keelson://app/guide";

/// A guide's `description:` from its front matter.
pub fn description(raw: &str) -> String {
    front_matter(raw).lines().find_map(|l| l.strip_prefix("description:")).map(|d| d.trim().to_string()).unwrap_or_default()
}

/// The guide without its front matter: plain markdown for any reader.
pub fn body(raw: &str) -> &str {
    match raw.strip_prefix("---\n").and_then(|r| r.find("\n---\n").map(|i| &r[i + 5..])) {
        Some(b) => b.trim_start_matches('\n'),
        None => raw,
    }
}

fn front_matter(raw: &str) -> &str {
    raw.strip_prefix("---\n").and_then(|r| r.find("\n---\n").map(|i| &r[..i])).unwrap_or("")
}

/// A guide by its short name, as `keelson skills print` takes it.
pub fn by_name(name: &str) -> Option<&'static str> {
    match name {
        "keelson" | "build" => Some(BUILD),
        "port" | "keelson-port" => Some(PORT),
        _ => None,
    }
}

// ---- MCP resources

fn resource(uri: &str, name: &str, title: &str, description: &str) -> Value {
    json!({"uri": uri, "name": name, "title": title, "description": description, "mimeType": "text/markdown"})
}

/// `resources/list`: the app guide for everyone; the build and port guides
/// (contract editing) only for a build-scope client.
pub fn resources(actor: &Actor) -> Value {
    let mut r = vec![resource(
        APP_URI,
        "app-guide",
        "Working with this app",
        "This app's records, lifecycles and moves, what needs approval and how errors work, as your account may see them. Generated from the live contract.",
    )];
    if actor.scope >= Scope::Build {
        r.push(resource(BUILD_URI, "keelson", "Build or change a Keelson app", &description(BUILD)));
        r.push(resource(PORT_URI, "keelson-port", "Port an existing app onto Keelson", &description(PORT)));
    }
    json!({ "resources": r })
}

/// `resources/read`. A guide the caller may not list is not found, as an
/// unknown tool is.
pub fn read(app: &mut App, actor: &Actor, params: &Value) -> Result<Value, (i64, String)> {
    let uri = params.get("uri").and_then(|u| u.as_str()).unwrap_or("");
    let text = match uri {
        APP_URI => app_guide(app, actor),
        BUILD_URI if actor.scope >= Scope::Build => body(BUILD).to_string(),
        PORT_URI if actor.scope >= Scope::Build => body(PORT).to_string(),
        _ => return Err((-32002, format!("resource `{}` not found", uri))),
    };
    Ok(json!({ "contents": [{ "uri": uri, "mimeType": "text/markdown", "text": text }] }))
}

// ---- MCP prompts

fn prompt(name: &str, title: &str, description: &str, args: Value) -> Value {
    json!({"name": name, "title": title, "description": description, "arguments": args})
}

pub fn prompts(actor: &Actor) -> Value {
    let mut p = vec![prompt(
        "work-with-this-app",
        "Work with this app",
        "Start a task in this app with its guide: records, moves, what needs approval and how errors work.",
        json!([{"name": "task", "description": "What you want to do, e.g. 'issue the quotation for Acme'", "required": false}]),
    )];
    if actor.scope >= Scope::Build {
        p.push(prompt(
            "build-an-app",
            "Build an app",
            "Build or change an app on Keelson from a description, following the Keelson build guide.",
            json!([{"name": "description", "description": "The app or change you want: who uses it, what it tracks, the steps and rules", "required": true}]),
        ));
        p.push(prompt(
            "port-an-app",
            "Port an existing app",
            "Move an existing app and its data onto Keelson, following the Keelson port guide.",
            json!([{"name": "source", "description": "The existing app: what it does and where its data lives (PostgreSQL, SQLite, CSV export)", "required": true}]),
        ));
    }
    json!({ "prompts": p })
}

fn embedded(uri: &str, text: String) -> Value {
    json!({"role": "user", "content": {"type": "resource", "resource": {"uri": uri, "mimeType": "text/markdown", "text": text}}})
}

fn said(text: String) -> Value {
    json!({"role": "user", "content": {"type": "text", "text": text}})
}

/// `prompts/get`: the request in words, with the guide it follows attached,
/// so a client that does not read resources still has it.
pub fn get_prompt(app: &mut App, actor: &Actor, params: &Value) -> Result<Value, (i64, String)> {
    let name = params.get("name").and_then(|n| n.as_str()).unwrap_or("");
    let arg = |k: &str| params.pointer(&format!("/arguments/{}", k)).and_then(|v| v.as_str()).map(str::trim).unwrap_or("").to_string();
    let need = |k: &str| -> Result<String, (i64, String)> {
        let v = arg(k);
        if v.is_empty() {
            Err((-32602, format!("argument `{}` is required", k)))
        } else {
            Ok(v)
        }
    };
    let build = actor.scope >= Scope::Build;
    let (description, messages) = match name {
        "work-with-this-app" => {
            let task = arg("task");
            let ask = if task.is_empty() { "Help me work with this app.".to_string() } else { format!("In this app: {}", task) };
            (
                "Work with this app",
                vec![
                    said(format!(
                        "{}\n\nThe attached guide ({}) says what this app holds, which moves need approval and how errors work. Call describe_app for the full detail before writing. When a write is refused, read the error and fix the input or ask me; do not retry the same call.",
                        ask, APP_URI
                    )),
                    embedded(APP_URI, app_guide(app, actor)),
                ],
            )
        }
        "build-an-app" if build => (
            "Build an app on Keelson",
            vec![
                said(format!(
                    "Build this on Keelson: {}\n\nFollow the attached Keelson build guide ({}). Work on the local dev server (`keelson dev`) if you have a shell; on a live server you can only propose a contract change (get_contract, validate_change, propose_change) and a person approves it in the Keelson UI. Ask me when a decision is mine.",
                    need("description")?,
                    BUILD_URI
                )),
                embedded(BUILD_URI, body(BUILD).to_string()),
            ],
        ),
        "port-an-app" if build => (
            "Port an existing app onto Keelson",
            vec![
                said(format!(
                    "Move this existing app onto Keelson: {}\n\nFollow the attached Keelson port guide ({}); the build guide ({}) explains the contract. The old app's data is only ever read. Stop and ask me at the steps the guide marks as my decision.",
                    need("source")?,
                    PORT_URI,
                    BUILD_URI
                )),
                embedded(PORT_URI, body(PORT).to_string()),
            ],
        ),
        _ => return Err((-32602, format!("unknown prompt `{}`", name))),
    };
    Ok(json!({ "description": description, "messages": messages }))
}

/// The `instructions` an MCP client gets on connecting: what to call first and
/// where the guides are, naming only what this caller may read.
pub fn instructions(actor: &Actor) -> String {
    let mut s = String::from(
        "Keelson is a governed business app backend. Call describe_app first to learn the entities and rules. All writes are validated by the engine (required fields, enums, lifecycle transitions, invariants); when a write is refused, read the error and fix the input rather than retrying. Use explain_record to answer 'why' from engine facts.",
    );
    if actor.scope >= Scope::Build {
        s.push_str(" To change the app itself (fields, rules), read the part you need with get_contract (outline, then `part`) and send propose_change with small `edits` and the `base_version` you read: a human owner must approve in the Keelson UI before anything goes live.");
        s.push_str(&format!(
            " Guides, as MCP resources: {} (this app, as your account sees it), {} (build or change a Keelson app) and {} (port an existing app and its data). Prompts: work-with-this-app, build-an-app, port-an-app.",
            APP_URI, BUILD_URI, PORT_URI
        ));
    } else {
        s.push_str(&format!(" A guide to this app as your account sees it is the MCP resource {}, and the prompt work-with-this-app. Changing the app itself is for an admin.", APP_URI));
    }
    s.push_str(" If your client does not show resources or prompts, describe_app has the same facts.");
    s
}

// ---- the guide to one app, from what this caller may know

fn strs(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::Array(a)) => a.iter().filter_map(|x| x.as_str().map(String::from)).collect(),
        Some(Value::String(s)) => vec![s.clone()],
        _ => vec![],
    }
}

fn field_line(name: &str, d: &Value) -> String {
    let ty = d.get("type").and_then(|t| t.as_str()).unwrap_or("text");
    let mut what = match ty {
        "enum" => format!("one of {}", strs(d.get("values")).join(", ")),
        "ref" => format!("link to {}", d.get("entity").and_then(|e| e.as_str()).unwrap_or("?")),
        t => t.to_string(),
    };
    if d.get("required").and_then(|r| r.as_bool()) == Some(true) {
        what.push_str(", required");
    }
    if d.get("readonly").and_then(|r| r.as_bool()) == Some(true) {
        what.push_str(", read only for you");
    }
    format!("`{}` ({})", name, what)
}

fn role_title(meta: &Value, role: &str) -> String {
    meta.pointer(&format!("/roles/{}/title", role)).and_then(|t| t.as_str()).filter(|t| !t.is_empty()).unwrap_or(role).to_string()
}

/// Markdown: the app's records, lifecycles and moves, what needs approval and
/// how errors work, made from `/api/v1/meta` as this caller gets it (hidden
/// entities, fields and rules are already left out there).
pub fn app_guide(app: &mut App, actor: &Actor) -> String {
    let meta = match crate::route(app, actor, "GET", "/api/v1/meta", "") {
        Ok((_, m)) => m,
        Err((_, _, msg, _)) => return format!("# Working with this app\n\nThe app could not be described: {}\n", msg),
    };
    let title = meta.pointer("/app/title").and_then(|t| t.as_str()).unwrap_or("this app").to_string();
    let mut o = format!("# Working with {}\n\n", title);
    if meta.get("setup").and_then(|s| s.as_bool()) == Some(true) {
        o.push_str("This Keelson workspace is not set up yet: an admin creates it in the Keelson UI first. There are no records to work with.\n");
        return o;
    }
    let build = actor.scope >= Scope::Build;
    o.push_str(&format!(
        "{} runs on Keelson, a backend whose rules live in one contract and are enforced on every write. This guide is generated from the live contract{} and shows only what your account may see. `describe_app` has the full detail and is always current.\n\n",
        title,
        meta.get("contract_version").and_then(|v| v.as_i64()).map(|v| format!(" (version {})", v)).unwrap_or_default()
    ));
    o.push_str(&format!(
        "Your access: **{}**{}.\n\n",
        actor.scope.as_str(),
        match actor.scope {
            Scope::Use => " - read and change records as your roles allow",
            Scope::Build => " - work with records as your roles allow, and propose changes to the app for an admin to approve",
            Scope::Owner => " - everything, including approving changes",
        }
    ));
    let mut restricted: Vec<String> = vec![];
    o.push_str("## Records\n");
    let ents = meta.get("entities").and_then(|e| e.as_object()).cloned().unwrap_or_default();
    if ents.is_empty() {
        o.push_str("\nYour account cannot read any records in this app.\n");
    }
    for (name, e) in &ents {
        let etitle = e.get("title").and_then(|t| t.as_str()).unwrap_or(name);
        o.push_str(&format!("\n### {} (`{}`)\n\n", etitle, name));
        let can = |k: &str| e.pointer(&format!("/can/{}", k)).and_then(|v| v.as_bool()).unwrap_or(true);
        let mut may = vec!["read"];
        for k in ["create", "update", "delete"] {
            if can(k) {
                may.push(k);
            }
        }
        o.push_str(&format!("You can: {}.\n", may.join(", ")));
        let fields: Vec<String> = e.get("fields").and_then(|f| f.as_object()).into_iter().flatten().map(|(k, d)| field_line(k, d)).collect();
        if !fields.is_empty() {
            o.push_str(&format!("Fields: {}.\n", fields.join(", ")));
        }
        if e.get("card").is_some_and(|c| c.is_object()) {
            o.push_str("list_records gives a compact summary (the fields of its phone card, named under `summary` in the result); pass all_fields=true or fields for more.\n");
        }
        let computed: Vec<String> = e.get("computed").and_then(|f| f.as_object()).into_iter().flatten().map(|(k, _)| format!("`{}`", k)).collect();
        if !computed.is_empty() {
            o.push_str(&format!("Worked out by the engine (never send these): {}.\n", computed.join(", ")));
        }
        let parts: Vec<String> = e.get("parts").and_then(|p| p.as_array()).into_iter().flatten().filter_map(|p| Some(format!("`{}` (its `{}` field)", p.get("entity")?.as_str()?, p.get("via")?.as_str()?))).collect();
        if !parts.is_empty() {
            o.push_str(&format!("Lines: {}. Save a header with its lines in one step with batch_records.\n", parts.join(", ")));
        }
        let rules: Vec<String> = e
            .get("invariants")
            .and_then(|i| i.as_array())
            .into_iter()
            .flatten()
            .filter_map(|r| r.get("message").or_else(|| r.get("expr")).and_then(|m| m.as_str()).map(|m| format!("\"{}\"", m)))
            .collect();
        if !rules.is_empty() {
            o.push_str(&format!("Rules checked on every save: {}.\n", rules.join("; ")));
        }
        let docs: Vec<String> = e
            .get("documents")
            .and_then(|d| d.as_object())
            .into_iter()
            .flatten()
            .map(|(k, d)| format!("`{}` ({})", k, d.get("title").and_then(|t| t.as_str()).unwrap_or(k)))
            .collect();
        if !docs.is_empty() {
            o.push_str(&format!("Documents: {} (list_documents, get_document_data, get_document for the PDF).\n", docs.join(", ")));
        }
        if let Some(lc) = e.get("lifecycle") {
            let field = lc.get("field").and_then(|f| f.as_str()).unwrap_or("status");
            let mut line = format!("Lifecycle on `{}`: {}", field, strs(lc.get("states")).join(", "));
            if let Some(i) = lc.get("initial").and_then(|i| i.as_str()) {
                line.push_str(&format!("; starts at {}", i));
            }
            let term = strs(lc.get("terminal"));
            if !term.is_empty() {
                line.push_str(&format!("; final: {}", term.join(", ")));
            }
            o.push_str(&format!("{}. A move is an update_record that sets `{}` to the new state; only these moves exist:\n", line, field));
            for t in lc.get("transitions").and_then(|t| t.as_array()).into_iter().flatten() {
                let to = t.get("to").and_then(|x| x.as_str()).unwrap_or("?");
                let mname = t.get("name").and_then(|n| n.as_str()).filter(|n| !n.is_empty()).map(String::from).unwrap_or_else(|| format!("move to {}", to));
                let mut l = format!("- {}: {} -> {}", mname, strs(t.get("from")).join(" or "), to);
                let roles = strs(t.get("roles"));
                if t.get("roles").is_some() {
                    let who: Vec<String> = roles.iter().map(|r| role_title(&meta, r)).collect();
                    let who = if who.is_empty() { "an admin".to_string() } else { who.join(" or ") };
                    let allowed = t.get("allowed").and_then(|a| a.as_bool()).unwrap_or(true);
                    l.push_str(&format!(" - needs {}; {}", who, if allowed { "you may make it" } else { "you may not: ask someone who may" }));
                    restricted.push(format!("{} `{}` ({} -> {}): {}{}", etitle, mname, strs(t.get("from")).join(" or "), to, who, if allowed { "" } else { " - not you" }));
                }
                if let Some(g) = t.get("guard").and_then(|g| g.as_str()) {
                    l.push_str(&format!("; only when `{}`", g));
                }
                let inputs = strs(t.get("inputs"));
                if !inputs.is_empty() {
                    l.push_str(&format!("; send with it: {}", inputs.iter().map(|i| format!("`{}`", i)).collect::<Vec<_>>().join(", ")));
                }
                let set: Vec<String> = t.get("set").and_then(|s| s.as_object()).into_iter().flatten().map(|(k, _)| format!("`{}`", k)).collect();
                if !set.is_empty() {
                    l.push_str(&format!("; the engine fills {}", set.join(", ")));
                }
                o.push_str(&l);
                o.push('\n');
            }
        }
    }
    o.push_str("\n## What needs approval\n\n");
    if restricted.is_empty() {
        o.push_str("- No move you can see is limited to a role.\n");
    } else {
        o.push_str("- Moves only some roles may make (the engine refuses anyone else; if it is not you, ask a person who may):\n");
        for r in &restricted {
            o.push_str(&format!("  - {}\n", r));
        }
    }
    o.push_str("- Deleting a record is permanent: ask the user first, then call delete_record (or batch_records) with confirm=true.\n");
    if build {
        o.push_str("- Changing the app itself (entities, fields, rules, roles, moves): get_contract for the outline, then `part` for the entity or section you change; propose_change with `edits` (exact `old` text, its `new` text) and the `base_version` you read. Do not re-send the whole contract: for a large one that takes minutes. propose_change validates, runs the contract tests and returns the diff and impact, so validate_change is only for trying something you may not propose. A test that already fails on the live contract (run_tests) is not caused by your change. Likewise the report's `impact` is only what your change brings in; `already_true` is already so on the live contract. Nothing changes until a human admin approves it in the Keelson UI. Use list_changes with a `limit` for a light page of statuses. Use get_change with the change `id` for its report, and set `contract` to true if you need the proposed text and test cases.\n");
    } else {
        o.push_str("- Changing the app itself (fields, rules, roles) is not open to your account: tell the user what an admin would need to change.\n");
    }
    o.push_str(
        "\n## When a write is refused\n\n\
The engine checks every write and a refusal says why: a `code`, a plain `message` and usually the `field`. Common codes: `required`, `invalid_reference` (a link to a record that does not exist), `not_unique`, `invariant_failed` (a rule above), `transition_not_allowed` (not one of the moves above, or not yours to make), `guard_failed`, `record_locked` (a finished record), `forbidden`. Read the message, fix the input or ask the user; do not retry the same call unchanged. A batch saves nothing if any operation fails, and the error names the operation. To explain a value or a rule, call explain_record.\n",
    );
    // the client's own tool list is already the caller's; naming tools here would go stale
    o.push_str("\n## Tools\n\nYour client's tool list is exactly what your account may use. Start with describe_app; update_record also makes moves; batch_records saves a record with its lines in one step; explain_record answers \"why\"; to put a file (a photo, a PDF) in a file field, upload_file first (or, for anything but a small file, create_upload_link and send the bytes there with your code tool), then set the field to the id it returns; read_file shows a file you may read.\n");
    o.push_str("\n## Notifications on a new device\n\nOnce notifications are on, choose \"Send a test notification\" in the app or call `send_test_notification` from a person's signed-in session. If you use an API key, ask the person to send the test in the app. If the test does not pop up, follow these steps.\n\n");
    for step in crate::push::IF_NOT_SHOWN {
        o.push_str(&format!("- {}\n", step));
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guides_have_a_description_and_a_body_without_front_matter() {
        for g in [BUILD, PORT] {
            assert!(!description(g).is_empty());
            assert!(body(g).starts_with("# "), "{}", &body(g)[..40]);
            assert!(!body(g).contains("\ndescription:"));
        }
        assert_eq!(body("no front matter"), "no front matter");
        assert_eq!(by_name("port"), Some(PORT));
        assert_eq!(by_name("nope"), None);
    }

    #[test]
    fn guides_name_no_repository_path_and_no_install_marker() {
        for g in [BUILD, PORT] {
            assert!(!g.contains("SKILL.md"), "a repository path is dead once the guide is installed elsewhere");
            assert!(!g.contains("keelson:begin") && !g.contains("keelson:end"));
        }
    }
}
