//! MCP server (spec §9.2, minimal): JSON-RPC over Streamable HTTP (`POST /mcp`,
//! plain JSON responses, stateless) and stdio (`keelson mcp`).
//! Tools are only a thin skin over the same routes the REST API uses, so
//! validation, rules, scopes and audit are identical on every surface.
use crate::auth::{Actor, Scope};
use crate::{automations, guides, App};
use serde_json::{json, Value};

const PROTOCOLS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];

fn tool(name: &str, desc: &str, props: Value, required: &[&str], read_only: bool, destructive: bool) -> Value {
    json!({
        "name": name,
        "description": desc,
        "inputSchema": { "type": "object", "properties": props, "required": required },
        "annotations": { "readOnlyHint": read_only, "destructiveHint": destructive, "openWorldHint": false },
    })
}

fn tools(actor: &Actor) -> Vec<Value> {
    let scope = actor.scope;
    let ent = json!({"type": "string", "description": "Entity name, e.g. Deal. See describe_app."});
    let id = json!({"type": "string", "description": "Record id"});
    let fields = json!({"type":"array","items":{"type":"string"},"description":"Only these fields (and id, version, created_at, updated_at); unknown or hidden names are an error"});
    let data = json!({"type": "object", "description": "Field values keyed by field name. ref fields take the id of the referenced record. date fields take YYYY-MM-DD; datetime fields take ISO 8601 with a time zone (2026-11-29T09:30:00+08:00) and come back in UTC."});
    let mut t = vec![
        tool("describe_app", "Describe this app: entities, fields with types, computed fields, invariants and lifecycle states/transitions. Call this first.", json!({}), &[], true, false),
        tool("list_records", "List records of an entity. Optional exact-match filter on field values, a limit (default 50, max 500) and an offset. When more records follow, the result has next_offset: call again with offset=next_offset to read the rest. With labels=true the result also has _labels: {Entity: {id: name}} for the records returned and the records their ref fields point at, so you can say \"Happy Client\" instead of an id.",
            json!({"entity": ent, "fields": fields, "filter": {"type": "object", "description": "Exact-match field filter, e.g. {\"stage\": \"Proposal\"}"}, "limit": {"type": "integer"}, "offset": {"type": "integer", "description": "Records to skip; use next_offset from the previous call"}, "labels": {"type": "boolean", "description": "Also return the names (labels) of these records and of the records they link to"}}), &["entity"], true, false),
        tool("search_records", "Find records anywhere in the app by name or by a searchable field (a customer name, a quotation number, an email) when you do not know the entity or the id. Returns {items: [{entity, id, label, match: {field, value}}], truncated}: only records you may read, in menu order, names starting with the text first. Then use get_record with the entity and id.",
            json!({"q": {"type": "string", "description": "Text to look for, ignoring case"}, "limit": {"type": "integer", "description": "At most this many in all (default 20, max 50)"}, "per_entity": {"type": "integer", "description": "At most this many from one entity (default 5, max 20)"}, "entities": {"type": "array", "items": {"type": "string"}, "description": "Only these entities (any readable entity with a name or searchable field, even one left out of the search)"}}), &["q"], true, false),
        tool("my_pending_approvals", "Records waiting for an approval decision you may make right now (every entity; your roles, access and the moves' guards are checked), newest waiting first. Each item has entity, id, label, state, waiting_since, a summary of its list columns and decisions: [{move, title, field, to, inputs, needs_input}]. Make a decision with update_record, setting `field` to `to` and filling the move's inputs, e.g. {\"status\": \"APPROVED\"} or {\"status\": \"DRAFT\", \"reject_reason\": \"...\"}. needs_input=true: the move's guard reads its inputs, so it is only known once they are filled. Ask the person before deciding for them.",
            json!({"entity": {"type": "string", "description": "Only this entity"}, "limit": {"type": "integer", "description": "Default 50, max 200"}}), &[], true, false),
        tool("list_notifications", "Your own notifications (what the app's automations told you about), newest first, with how many are unread. Each has title, body, url (a link inside the app such as #/Quotation/<id>), entity and record_id.",
            json!({"unread": {"type": "boolean", "description": "Only unread ones"}, "limit": {"type": "integer", "description": "Default 50, max 200"}}), &[], true, false),
        tool("mark_notifications_read", "Mark one of your notifications read (id), or all of them (all=true).",
            json!({"id": {"type": "string"}, "all": {"type": "boolean"}}), &[], false, false),
        tool("get_record","Get one record by id. With labels=true the result also has _labels: {Entity: {id: name}} for it and the records its ref fields point at.", json!({"entity": ent, "id": id, "fields": fields, "labels": {"type": "boolean", "description": "Also return the names (labels) of this record and of the records it links to"}}), &["entity", "id"], true, false),
        tool("create_record", "Create a record. The engine applies defaults, validation, lifecycle and invariants; errors explain what to fix.",
            json!({"entity": ent, "data": data}), &["entity", "data"], false, false),
        tool("update_record", "Update fields of a record (partial). Lifecycle transitions, guards and who may make each move are enforced, e.g. a Deal cannot skip stages; describe_app marks each move `allowed` for you.",
            json!({"entity": ent, "id": id, "data": data}), &["entity", "id", "data"], false, false),
        tool("delete_record", "Permanently delete a record. Ask the user to confirm first, then pass confirm=true.",
            json!({"entity": ent, "id": id, "confirm": {"type": "boolean"}}), &["entity", "id", "confirm"], false, true),
        tool("batch_records", "Save several records in one all-or-nothing step, e.g. a quotation with its lines, or an invoice from a quotation with its lines copied. Each operation is {method: POST|PATCH|DELETE, path: /api/v1/records/{Entity} (POST) or /api/v1/records/{Entity}/{id}, body: field values, ref: optional name}. A value (or path segment) that is exactly \"$<ref>.<field>\" takes that field from an earlier operation's result, e.g. {\"quotation\": \"$q.id\"}. Every check of a single write applies. A record's own invariants are checked at its operation (so lines that check their header is a draft can be added before the header is issued in the same batch); one that fails there is checked again at the end, and a header's rules affected by its lines are checked at the end. If anything fails, nothing is saved and the error names the operation's index. At most 200 operations. If any operation deletes, ask the user to confirm first, then pass confirm=true.",
            json!({"operations": {"type": "array", "items": {"type": "object", "properties": {
                "method": {"type": "string", "enum": ["POST", "PATCH", "DELETE"]}, "path": {"type": "string"}, "body": {"type": "object"}, "ref": {"type": "string"}}, "required": ["method", "path"]}},
                "confirm": {"type": "boolean", "description": "true once the user has agreed to the deletes in this batch"}}), &["operations"], false, true),
        tool("list_documents", "List the documents a record has (such as a quotation or an invoice) and the versions kept when it was issued.",
            json!({"entity": ent, "id": id}), &["entity", "id"], true, false),
        tool("get_document_data", "The data a document shows: the record, its lines and the document's state, with what its audience may not see left out. Without version, the latest issued version, or a draft worked out now if none is issued; preview=true always gives the draft.",
            json!({"entity": ent, "id": id, "document": {"type": "string", "description": "Document name from list_documents, e.g. quotation"}, "version": {"type": "integer"}, "preview": {"type": "boolean"}}), &["entity", "id", "document"], true, false),
        tool("list_assets", "List the asset library: named images such as the logo or stamp that documents use, with their versions, which are missing and which documents use them. Read only: only an admin uploads or restores assets, in the Keelson UI.", json!({}), &[], true, false),
        tool("explain_record", "Explain a record from engine facts: each computed value and invariant with its expression, result and evaluation trace. Use this to answer 'why'.",
            json!({"entity": ent, "id": id}), &["entity", "id"], true, false),
    ];
    if scope >= Scope::Build {
        let contract = json!({"type": "string", "description": "The complete new contract as YAML (start from get_contract and edit it)."});
        t.push(tool("get_contract", "Get the live contract (YAML) and its version. Start here before proposing a change.", json!({}), &[], true, false));
        t.push(tool("validate_change", "Dry run a proposed contract: validates it and reports the plain-language diff and the impact on existing data. Stores nothing.",
            json!({"contract": contract}), &["contract"], true, false));
        t.push(tool("propose_change", "Submit a proposed contract as a change request for a human owner to approve in the Keelson UI. This does NOT apply it; nothing goes live without approval.",
            json!({"contract": contract, "summary": {"type": "string", "description": "One plain-language sentence on what changes and why."}}), &["contract", "summary"], false, false));
        t.push(tool("check_access", "Who can do what: for each role in the contract, which entities it can read, create, update and delete (and under what condition), and which fields are hidden or read-only. A condition may read through links (`account.owner.login == user.name`); `reads_through_links` names the linked records it reads, which are checked as stored and never shown. Use it to answer questions like 'can sales see cost?' and to check a contract before proposing it.", json!({}), &[], true, false));
        t.push(tool("list_changes", "List change requests and their status (proposed, applied, rejected, stale).", json!({}), &[], true, false));
        t.push(tool("list_automations", "List the contract's automations (what fires each, the role it acts as), whether each is paused, and how many runs it has in each status.", json!({}), &[], true, false));
        t.push(tool("list_automation_runs", "List automation runs, newest first: what fired them, the step reached, for failures the error and how many times it happened, and for a for_each the linked records it changed or that were refused (children). Filter by status (queued, done, failed, cancelled, skipped) and automation.",
            json!({"status": {"type": "string", "enum": automations::STATUSES}, "automation": {"type": "string"}, "limit": {"type": "integer"}, "offset": {"type": "integer"}}), &[], true, false));
    }
    if crate::remote_access::is_admin(actor) {
        t.push(tool("remote_access_status", "How this server is reached from outside (read only): whether a Cloudflare tunnel is on (quick, named or off), its public address, whether cloudflared is connected, when it last restarted, and what set it up (the --tunnel flag, KEELSON_TUNNEL or the saved settings). Remote access cannot be changed over MCP: an admin changes it in Settings > Remote access, or with `keelson remote-access`, on the computer running Keelson.", json!({}), &[], true, false));
    }
    if scope >= Scope::Owner {
        t.push(tool("retry_automation_run", "Run a failed or cancelled automation run again, from the step it stopped at (an action it completed, or a linked record a for_each already changed, is not repeated). Fix the cause first.",
            json!({"id": {"type": "string", "description": "Run id from list_automation_runs"}}), &["id"], false, false));
        t.push(tool("pause_automation", "Pause or resume an automation. While paused nothing new is queued for it and its queued runs wait.",
            json!({"name": {"type": "string"}, "paused": {"type": "boolean"}}), &["name", "paused"], false, false));
    }
    t
}

fn call(app: &mut App, actor: &Actor, name: &str, a: &Value) -> Result<Value, String> {
    let s = |k: &str| a.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let seg = |k: &str| -> Result<String, String> {
        let v = s(k);
        if v.is_empty() {
            Err(format!("`{}` is required", k))
        } else {
            // encoded, so an id with `:`, `/`, `?` or `%` reaches its record unchanged
            Ok(crate::path_encode(&v))
        }
    };
    let enc = |v: &str| v.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect::<String>();
    let selected = a.get("fields").map(|v| v.as_array().map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect::<Vec<_>>()).unwrap_or_default());
    let edef = app.contract.get("entities").and_then(|e| e.get(s("entity")));
    let fields = if matches!(name, "list_records" | "get_record") {
        edef.map(|e| crate::listing::check_fields(&app.contract, e, actor, selected.clone())).transpose().map_err(|(_, code, message, field)| json!({"code":code,"message":message,"field":field}).to_string())?.flatten()
    } else { None };
    if name == "list_records" {
        if let Some(e) = edef {
            let hidden = crate::access::hidden(&app.contract, e, actor);
            if let Some(k) = a.get("filter").and_then(Value::as_object).into_iter().flatten().map(|(k, _)| k).find(|k| hidden.contains(*k)) {
                return Err(json!({"code":"unknown_filter","message":format!("cannot filter on `{k}`: it is not a field"),"field":k}).to_string());
            }
        }
    }
    let mut query = vec![];
    if a.get("labels").and_then(Value::as_bool) == Some(true) { query.push("labels=1".to_string()); }
    if let Some(names) = &selected { query.push(format!("fields={}", enc(&names.join(",")))); }
    let pushed = name == "list_records" && edef.is_some_and(|e| {
        let hidden = crate::access::hidden(&app.contract, e, actor);
        a.get("filter").and_then(Value::as_object).into_iter().flatten().all(|(k, v)| {
            let Some(v) = v.as_str().filter(|v| !v.is_empty()) else { return false };
            crate::declared(e, k) && !hidden.contains(k) && !crate::is_file_field(e, k)
                && !matches!(k.as_str(), "version" | "fields" | "labels" | "q" | "sort" | "limit" | "offset")
                && crate::listing::classify_filter(v) == crate::listing::FilterClass::Plain
                && (e["fields"][k]["type"] != "datetime" || keelson_expr::normalize_datetime(v).is_none_or(|n| n == v))
        })
    });
    if pushed {
        query.push(format!("limit={}", a.get("limit").and_then(Value::as_u64).unwrap_or(50).clamp(1,500)));
        query.push(format!("offset={}", a.get("offset").and_then(Value::as_u64).unwrap_or(0)));
        for (k,v) in a.get("filter").and_then(Value::as_object).into_iter().flatten() { query.push(format!("{}={}",enc(k),enc(v.as_str().unwrap()))); }
    }
    let body = |k: &str| a.get(k).cloned().unwrap_or(json!({})).to_string();
    let (method, path, body) = match name {
        "describe_app" => ("GET", "/api/v1/meta".to_string(), String::new()),
        "list_records" => ("GET", format!("/api/v1/records/{}{}", seg("entity")?, if pushed { format!("?{}",query.join("&")) } else { String::new() }), String::new()),
        "list_notifications" => {
            let mut q = vec![];
            if a.get("unread").and_then(|v| v.as_bool()) == Some(true) {
                q.push("unread=1".to_string());
            }
            if let Some(n) = a.get("limit").and_then(|v| v.as_u64()) {
                q.push(format!("limit={}", n));
            }
            ("GET", format!("/api/v1/notifications?{}", q.join("&")), String::new())
        }
        "my_pending_approvals" => {
            let mut q = vec![];
            if let Some(n) = a.get("limit").and_then(|v| v.as_u64()) {
                q.push(format!("limit={}", n));
            }
            if !s("entity").is_empty() {
                q.push(format!("entity={}", seg("entity")?));
            }
            ("GET", format!("/api/v1/inbox?{}", q.join("&")), String::new())
        }
        "mark_notifications_read" => match (a.get("all").and_then(|v| v.as_bool()), s("id")) {
            (Some(true), _) => ("POST", "/api/v1/notifications/read-all".to_string(), String::new()),
            (_, id) if !id.is_empty() => ("POST", format!("/api/v1/notifications/{}/read", seg("id")?), String::new()),
            _ => return Err("give the notification's id, or all=true".into()),
        },
        "search_records" => {
            let enc = |v: &str| v.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{:02X}", b) }).collect::<String>();
            let mut q = vec![format!("q={}", enc(&s("q")))];
            for k in ["limit", "per_entity"] {
                if let Some(n) = a.get(k).and_then(|v| v.as_u64()) {
                    q.push(format!("{}={}", k, n));
                }
            }
            for e in a.get("entities").and_then(|e| e.as_array()).into_iter().flatten().filter_map(|e| e.as_str()) {
                q.push(format!("entity={}", enc(e)));
            }
            ("GET", format!("/api/v1/search?{}", q.join("&")), String::new())
        }
        "get_record" => {
            ("GET", format!("/api/v1/records/{}/{}?{}", seg("entity")?, seg("id")?, query.join("&")), String::new())
        }
        "create_record" => ("POST", format!("/api/v1/records/{}", seg("entity")?), body("data")),
        "update_record" => ("PATCH", format!("/api/v1/records/{}/{}", seg("entity")?, seg("id")?), body("data")),
        "delete_record" => {
            if a.get("confirm").and_then(|c| c.as_bool()) != Some(true) {
                return Err("not deleted: ask the user to confirm, then call again with confirm=true".into());
            }
            ("DELETE", format!("/api/v1/records/{}/{}", seg("entity")?, seg("id")?), String::new())
        }
        "batch_records" => {
            let ops = a.get("operations").cloned().unwrap_or(json!([]));
            let deletes = ops.as_array().map(|o| o.iter().any(|op| op.get("method").and_then(|m| m.as_str()) == Some("DELETE"))).unwrap_or(false);
            if deletes && a.get("confirm").and_then(|c| c.as_bool()) != Some(true) {
                return Err("not saved: this batch deletes records; ask the user to confirm, then call again with confirm=true".into());
            }
            ("POST", "/api/v1/batch".to_string(), json!({"operations": ops}).to_string())
        }
        "list_documents" => ("GET", format!("/api/v1/documents/{}/{}", seg("entity")?, seg("id")?), String::new()),
        "get_document_data" => {
            let mut q = vec![];
            if let Some(v) = a.get("version").and_then(|v| v.as_i64()) {
                q.push(format!("version={}", v));
            }
            if a.get("preview").and_then(|v| v.as_bool()) == Some(true) {
                q.push("preview=1".to_string());
            }
            ("GET", format!("/api/v1/documents/{}/{}/{}?{}", seg("entity")?, seg("id")?, seg("document")?, q.join("&")), String::new())
        }
        "list_assets" => ("GET", "/api/v1/assets".to_string(), String::new()),
        "remote_access_status" => ("GET", "/api/v1/remote-access".to_string(), String::new()),
        "explain_record" => ("GET", format!("/api/v1/explain/{}/{}", seg("entity")?, seg("id")?), String::new()),
        "get_contract" => ("GET", "/api/v1/contract".to_string(), String::new()),
        "validate_change" => ("POST", "/api/v1/changes/validate".to_string(), json!({"contract": s("contract")}).to_string()),
        "propose_change" => ("POST", "/api/v1/changes".to_string(), json!({"contract": s("contract"), "summary": s("summary")}).to_string()),
        "list_changes" => ("GET", "/api/v1/changes".to_string(), String::new()),
        "check_access" => ("GET", "/api/v1/access".to_string(), String::new()),
        "list_automations" => ("GET", "/api/v1/automations".to_string(), String::new()),
        "list_automation_runs" => {
            let q: Vec<String> = ["status", "automation", "limit", "offset"]
                .iter()
                .filter_map(|k| a.get(*k).filter(|v| !v.is_null()).map(|v| format!("{}={}", k, v.as_str().map(String::from).unwrap_or_else(|| v.to_string()))))
                .collect();
            ("GET", format!("/api/v1/automations/runs?{}", q.join("&")), String::new())
        }
        "retry_automation_run" => ("POST", format!("/api/v1/automations/runs/{}/retry", seg("id")?), String::new()),
        "pause_automation" => ("PUT", format!("/api/v1/automations/{}/paused", seg("name")?), json!({"paused": a.get("paused").cloned().unwrap_or(Value::Null)}).to_string()),
        _ => return Err(format!("unknown tool `{}`", name)),
    };
    let mut out = match crate::route(app, actor, method, &path, &body) {
        // a failed batch answers with its error and the failing operation's index
        Ok((c, v)) if c >= 400 => return Err(v.get("error").cloned().unwrap_or(v).to_string()),
        Ok((_, v)) => v,
        Err((_, code, msg, field)) => return Err(json!({"code": code, "message": msg, "field": field}).to_string()),
    };
    if name == "list_records" && pushed { out["returned"] = json!(out["items"].as_array().map_or(0, Vec::len)); }
    if name == "list_records" && !pushed {
        let mut items = out["items"].as_array().cloned().unwrap_or_default();
        if let Some(f) = a.get("filter").and_then(|f| f.as_object()) {
            items.retain(|r| f.iter().all(|(k, v)| r.get(k) == Some(v)));
        }
        let total = items.len();
        let limit = a.get("limit").and_then(|l| l.as_u64()).unwrap_or(50).clamp(1, 500) as usize;
        let offset = a.get("offset").and_then(|o| o.as_u64()).unwrap_or(0) as usize;
        let items: Vec<Value> = items.into_iter().skip(offset).take(limit).collect();
        let next = offset + items.len();
        out = json!({"total": total, "returned": items.len(), "items": items});
        if next < total {
            out["next_offset"] = json!(next);
        }
        // names for this page only, as the REST list gives them with ?labels=1
        if a.get("labels").and_then(|l| l.as_bool()) == Some(true) {
            let ent = s("entity");
            if let Some(edef) = app.contract.get("entities").and_then(|e| e.get(&ent)) {
                out["_labels"] = crate::labels::for_items(&app.db, &app.contract, actor, &ent, edef, out["items"].as_array().map(|a| a.as_slice()).unwrap_or(&[]), fields.as_ref());
            }
        }
    }
    if name == "list_records" && !pushed {
        for r in out["items"].as_array_mut().unwrap() { crate::listing::project(r, fields.as_ref()); }
    }
    Ok(out)
}

/// Handle one JSON-RPC message. `None` = notification, nothing to send back.
pub fn handle(app: &mut App, actor: &Actor, msg: &Value) -> Option<Value> {
    let id = msg.get("id").cloned();
    let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("");
    let params = msg.get("params").cloned().unwrap_or(json!({}));
    let id = match id {
        Some(i) if !i.is_null() => i,
        _ => return None, // notifications (e.g. notifications/initialized) and responses
    };
    let ok = |result: Value| Some(json!({"jsonrpc": "2.0", "id": id, "result": result}));
    let err = |code: i64, message: &str| Some(json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}));
    match method {
        "initialize" => {
            let want = params.get("protocolVersion").and_then(|v| v.as_str()).unwrap_or("");
            let version = if PROTOCOLS.contains(&want) { want } else { PROTOCOLS[0] };
            let title = app.contract["app"]["title"].as_str().unwrap_or("Keelson");
            ok(json!({
                "protocolVersion": version,
                "capabilities": { "tools": { "listChanged": false }, "resources": { "listChanged": false, "subscribe": false }, "prompts": { "listChanged": false } },
                "serverInfo": { "name": "keelson", "title": format!("Keelson - {}", title), "version": env!("CARGO_PKG_VERSION") },
                "instructions": guides::instructions(actor),
            }))
        }
        "ping" => ok(json!({})),
        "tools/list" => ok(json!({ "tools": tools(actor) })),
        "tools/call" => {
            let name = params.get("name").and_then(|n| n.as_str()).unwrap_or("");
            if !tools(actor).iter().any(|t| t["name"] == name) {
                return err(-32602, &format!("unknown tool `{}`", name));
            }
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            match call(app, actor, name, &args) {
                Ok(v) => ok(json!({ "content": [{ "type": "text", "text": serde_json::to_string_pretty(&v).unwrap_or_default() }], "isError": false })),
                Err(e) => ok(json!({ "content": [{ "type": "text", "text": e }], "isError": true })),
            }
        }
        // the guides, for any MCP client (guides.rs)
        "resources/list" => ok(guides::resources(actor)),
        "resources/templates/list" => ok(json!({ "resourceTemplates": [] })),
        "resources/read" => guides::read(app, actor, &params).map_or_else(|(c, m)| err(c, &m), ok),
        "prompts/list" => ok(guides::prompts(actor)),
        "prompts/get" => guides::get_prompt(app, actor, &params).map_or_else(|(c, m)| err(c, &m), ok),
        _ => err(-32601, &format!("method `{}` not found", method)),
    }
}
