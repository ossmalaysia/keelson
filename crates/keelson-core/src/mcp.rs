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

fn tools(actor: &Actor, contract: &Value) -> Vec<Value> {
    let scope = actor.scope;
    // records of a connector entity come from its connector: no create or delete here
    let fed: Vec<String> = crate::connectors::service::entities(contract).into_iter().map(|(e, _)| e).collect();
    let fed_note = if fed.is_empty() { String::new() } else { format!(" Not for {}: those records come from a connector (only their fields without `from` can be updated).", fed.join(", ")) };
    let ent = json!({"type": "string", "description": "Entity name, e.g. Deal. See describe_app."});
    let id = json!({"type": "string", "description": "Record id"});
    let fields = json!({"type":"array","items":{"type":"string"},"description":"Only these fields (and id, version, created_at, updated_at); unknown or hidden names are an error"});
    let data = json!({"type": "object", "description": "Field values keyed by field name. ref fields take the id of the referenced record. date fields take YYYY-MM-DD; datetime fields take ISO 8601 with a time zone (2026-11-29T09:30:00+08:00) and come back in UTC."});
    let mut t = vec![
        tool("summarize", "Use a named view when one fits; summarize is for questions no view answers. Structured filters only. Never add currencies together; report _empty counts. Each row has list_filter to show its records.", crate::views::summarize_schema()["properties"].clone(), &["entity", "group_by", "measures"], true, false),
        tool("list_views", "List readable named summaries. Prefer a view when one fits. State its description/where when answering; never add up different currencies. _empty counts records without a value. Draw charts yourself.", json!({}), &[], true, false),
        tool("run_view", "Run a named summary or drill into a group. Prefer a view when one fits; state its description/where and period when answering, never add up different currencies, and report _empty counts (records without a value).", json!({"name": {"type": "string"}, "from": {"type": "string"}, "to": {"type": "string"}, "filters": {"type": "object"}, "group": {"type": "object"}}), &["name"], true, false),
        tool("describe_app", "Describe this app: entities, fields with types, computed fields, invariants and lifecycle states/transitions. Call this first.", json!({}), &[], true, false),
        tool("list_records", "List records of an entity. Optional exact-match filters, inclusive field.from/field.to ranges on date, datetime, number and money (plain datetime dates use app.timezone), and field.in comma-separated lists of 1 to 50 text, enum, ref, user or email values, a limit (default 50, max 500) and an offset. When more records follow, the result has next_offset: call again with offset=next_offset to read the rest. With labels=true the result also has _labels: {Entity: {id: name}} for the records returned and the records their ref fields point at, so you can say \"Happy Client\" instead of an id.",
            json!({"entity": ent, "fields": fields, "filter": {"type": "object", "description": "Field filters support field.from, field.to and field.in as well as exact matches, e.g. {\"stage\": \"Proposal\"}"}, "limit": {"type": "integer"}, "offset": {"type": "integer", "description": "Records to skip; use next_offset from the previous call"}, "labels": {"type": "boolean", "description": "Also return the names (labels) of these records and of the records they link to"}}), &["entity"], true, false),
        tool("related", "A record's related records, as its page shows them: the sections its entity declares under `related` (e.g. a customer's contacts, deals and unpaid invoices), only those you may see, each with total. Without section: the first rows of every section. A timeline section merges several entities newest first by date (items: entity, id, at, title, text, direction; total and left_out, records with no date, come with its first page only; a section that cannot be read has error instead of items). With section: one page of it; pass offset=next_offset (a list) or cursor=next_cursor (a timeline) for the next page (limit default 20, max 100).",
            json!({"entity": ent, "id": id, "section": {"type": "string", "description": "A section name from describe_app (entity's `related`)"}, "limit": {"type": "integer"}, "offset": {"type": "integer", "description": "Rows to skip in a list section; use next_offset from the previous call"}, "cursor": {"type": "string", "description": "A timeline section's next page: next_cursor from the previous call, as given"}}), &["entity", "id"], true, false),
        tool("search_records", "Find records anywhere in the app by name or by a searchable field (a customer name, a quotation number, an email) when you do not know the entity or the id. Returns {items: [{entity, id, label, match: {field, value}}], truncated}: only records you may read, in menu order, names starting with the text first. Then use get_record with the entity and id.",
            json!({"q": {"type": "string", "description": "Text to look for, ignoring case"}, "limit": {"type": "integer", "description": "At most this many in all (default 20, max 50)"}, "per_entity": {"type": "integer", "description": "At most this many from one entity (default 5, max 20)"}, "entities": {"type": "array", "items": {"type": "string"}, "description": "Only these entities (any readable entity with a name or searchable field, even one left out of the search)"}}), &["q"], true, false),
        tool("my_pending_approvals", "Records waiting for an approval decision you may make right now (every entity; your roles, access and the moves' guards are checked), newest waiting first. Each item has entity, id, label, state, waiting_since, a summary of its list columns and decisions: [{move, title, field, to, inputs, needs_input}]. Make a decision with update_record, setting `field` to `to` and filling the move's inputs, e.g. {\"status\": \"APPROVED\"} or {\"status\": \"DRAFT\", \"reject_reason\": \"...\"}. needs_input=true: the move's guard reads its inputs, so it is only known once they are filled. Ask the person before deciding for them.",
            json!({"entity": {"type": "string", "description": "Only this entity"}, "limit": {"type": "integer", "description": "Default 50, max 200"}}), &[], true, false),
        tool("list_notifications", "Your own notifications (what the app's automations told you about), newest first, with how many are unread. Each has title, body, url (a link inside the app such as #/Quotation/<id>), entity and record_id.",
            json!({"unread": {"type": "boolean", "description": "Only unread ones"}, "limit": {"type": "integer", "description": "Default 50, max 200"}}), &[], true, false),
        tool("mark_notifications_read", "Mark one of your notifications read (id), or all of them (all=true).",
            json!({"id": {"type": "string"}, "all": {"type": "boolean"}}), &[], false, false),
        tool("get_record","Get one record by id. With labels=true the result also has _labels: {Entity: {id: name}} for it and the records its ref fields point at.", json!({"entity": ent, "id": id, "fields": fields, "labels": {"type": "boolean", "description": "Also return the names (labels) of this record and of the records it links to"}}), &["entity", "id"], true, false),
        tool("create_record", &format!("Create a record. The engine applies defaults, validation, lifecycle and invariants; errors explain what to fix.{}", fed_note),
            json!({"entity": ent, "data": data}), &["entity", "data"], false, false),
        tool("update_record", "Update fields of a record (partial). Lifecycle transitions, guards and who may make each move are enforced, e.g. a Deal cannot skip stages; describe_app marks each move `allowed` for you.",
            json!({"entity": ent, "id": id, "data": data}), &["entity", "id", "data"], false, false),
        tool("delete_record", &format!("Permanently delete a record. Ask the user to confirm first, then pass confirm=true.{}", fed_note),
            json!({"entity": ent, "id": id, "confirm": {"type": "boolean"}}), &["entity", "id", "confirm"], false, true),
        tool("batch_records", "Save several records in one all-or-nothing step, e.g. a quotation with its lines, or an invoice from a quotation with its lines copied. Each operation is {method: POST|PATCH|DELETE, path: /api/v1/records/{Entity} (POST) or /api/v1/records/{Entity}/{id}, body: field values, ref: optional name}. A value (or path segment) that is exactly \"$<ref>.<field>\" takes that field from an earlier operation's result, e.g. {\"quotation\": \"$q.id\"}. Every check of a single write applies. A record's own invariants are checked at its operation (so lines that check their header is a draft can be added before the header is issued in the same batch); one that fails there is checked again at the end, and a header's rules affected by its lines are checked at the end. If anything fails, nothing is saved and the error names the operation's index. At most 200 operations. If any operation deletes, ask the user to confirm first, then pass confirm=true.",
            json!({"operations": {"type": "array", "items": {"type": "object", "properties": {
                "method": {"type": "string", "enum": ["POST", "PATCH", "DELETE"]}, "path": {"type": "string"}, "body": {"type": "object"}, "ref": {"type": "string"}}, "required": ["method", "path"]}},
                "confirm": {"type": "boolean", "description": "true once the user has agreed to the deletes in this batch"}}), &["operations"], false, true),
        tool("upload_file", "Upload a file (such as a photo of a name card) to put into a record's file field. Two steps: upload_file, then create_record or update_record with the field set to the returned id (a list of ids if the field holds several). Until then the file is pending and only you can see or attach it. The field's own limits (accepted types, max_mb) are checked when it is attached.",
            json!({"name": {"type": "string", "description": "File name with its extension, e.g. card.jpg"}, "mime": {"type": "string", "description": "Media type, e.g. image/jpeg or application/pdf"}, "content_base64": {"type": "string", "description": "The file's bytes in base64. The whole call must fit the server's request limit (KEELSON_MAX_UPLOAD_MB, 10 MB by default), so a file can be about three quarters of it (7.5 MB by default)."}}), &["name", "content_base64"], false, false),
        tool("read_file", "Read a file from a record's file field by its id (a file field's value is {id, name, mime, size}). Only when you may read that record and field. An image (PNG, JPEG, GIF, WebP) comes back as an image you can look at; text as text; other files as their bytes. Files over 5 MB come back as name, type and size only: download them with GET /api/v1/files/{id}.",
            json!({"id": {"type": "string", "description": "File id"}}), &["id"], true, false),
        tool("list_documents", "List the documents a record has (such as a quotation or an invoice) and the versions kept when it was issued.",
            json!({"entity": ent, "id": id}), &["entity", "id"], true, false),
        tool("preview_email", "Preview an email record before approving it. Shows intended recipients, message, attachment details, problems and status. Does not send or queue it.",
            json!({"entity": ent, "id": id}), &["entity", "id"], true, false),
        tool("get_document_data", "The data a document shows: the record, its lines and the document's state, with what its audience may not see left out. Without version, the latest issued version, or a draft worked out now if none is issued; preview=true always gives the draft.",
            json!({"entity": ent, "id": id, "document": {"type": "string", "description": "Document name from list_documents, e.g. quotation"}, "version": {"type": "integer"}, "preview": {"type": "boolean"}}), &["entity", "id", "document"], true, false),
        tool("list_assets", "List the asset library: named images such as the logo or stamp that documents use, with their versions, which are missing and which documents use them. Read only: only an admin uploads or restores assets, in the Keelson UI.", json!({}), &[], true, false),
        tool("explain_record", "Explain a record from engine facts: each computed value and invariant with its expression, result and evaluation trace. Use this to answer 'why'.",
            json!({"entity": ent, "id": id}), &["entity", "id"], true, false),
    ];
    if scope >= Scope::Build {
        t.push(tool("backup_status", "Backup settings without secrets, last runs and provider archives.", json!({}), &[], true, false));
        t.push(tool("connector_status", "The connectors that fill entities from outside sources (such as a Microsoft 365 mailbox): for each, whether it is on and syncing, its settings without secrets, the last run and its counts, totals, failed items with their errors, the last error and the next run.", json!({}), &[], true, false));
        t.push(tool("connector_sends", "List an entity's email send attempts, newest first. Includes recipients, mailbox, state and errors.",
            json!({"entity": {"type": "string"}, "limit": {"type": "integer"}, "offset": {"type": "integer"}}), &["entity"], true, false));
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
        t.push(tool("list_tests", "List the contract tests (cases) kept with the live contract: each has name, given (records loaded first), when (the actions) and expect (what must be true afterwards).", json!({}), &[], true, false));
        t.push(tool("get_test", "Read one contract test (case) by name.", json!({"name": {"type": "string"}}), &["name"], true, false));
        t.push(tool("run_tests", "Run contract tests, each in an empty scratch database of its own (never the app's data): all kept tests, those named, or one case given here. With `contract` (YAML) they run against that proposed contract instead of the live one. Returns passed, failed and, per case, failures in words.",
            json!({"names": {"type": "array", "items": {"type": "string"}}, "case": {"type": "object", "description": "An unsaved case to run"}, "contract": {"type": "string", "description": "A proposed contract (YAML) to run them against"}}), &[], true, false));
    }
    if crate::remote_access::is_admin(actor) {
        t.push(tool("remote_access_status", "How this server is reached from outside (read only): whether a Cloudflare tunnel is on (quick, named or off), its public address, whether cloudflared is connected, when it last restarted, and what set it up (the --tunnel flag, KEELSON_TUNNEL or the saved settings). Remote access cannot be changed over MCP: an admin changes it in Settings > Remote access, or with `keelson remote-access`, on the computer running Keelson.", json!({}), &[], true, false));
    }
    if scope >= Scope::Owner {
        t.push(tool("backup_now", "Run an encrypted backup using saved settings.", json!({}), &[], false, false));
        t.push(tool("connector_settings", "Update settings for a connector entity. Set send_from to the list of addresses it may send from.",
            json!({"entity": {"type": "string"}, "settings": {"type": "object", "properties": {"send_from": {"type": "array", "items": {"type": "string"}}}}}), &["entity", "settings"], false, false));
        t.push(tool("connector_sync_now", "Start a sync of one connector entity now, in the background (connector_status shows how it went). Refused while one is running, or when it is off or not set up.",
            json!({"entity": {"type": "string", "description": "The connector entity, e.g. Mail"}}), &["entity"], false, false));
        t.push(tool("connector_reread", "Mark the items of one connector entity to be read again from the source by the next syncs (after a connector fix, to refresh their fields), without counting them as failed. With `since`, only items first seen on or after that date. Returns how many were marked; connector_status shows `rereading`, the items still waiting. At most 100 are read again per sync run.",
            json!({"entity": {"type": "string", "description": "The connector entity, e.g. Mail"}, "since": {"type": "string", "description": "Optional date (YYYY-MM-DD): only items first seen on or after it"}}), &["entity"], false, false));
        t.push(tool("retry_automation_run", "Run a failed or cancelled automation run again, from the step it stopped at (an action it completed, or a linked record a for_each already changed, is not repeated). Fix the cause first.",
            json!({"id": {"type": "string", "description": "Run id from list_automation_runs"}}), &["id"], false, false));
        t.push(tool("run_automation_on_existing", "Run an automation that fires when a record is created once on records made before it, a page of records at a time (call again with `after` set to the `next` it returns, until `done`). Each record gets an ordinary run, as the automation's role: its `if` decides (records it would not accept are skipped), every write is audited as the automation, and a page or the whole pass can be started again without anything being done twice. `runs` counts this pass's runs by status; list_automation_runs shows each (trigger: existing record).",
            json!({"name": {"type": "string"}, "after": {"type": "string", "description": "The `next` of the previous call; leave out to start"}, "limit": {"type": "integer", "description": "Records in this page, 1 to 500 (default 200)"}}), &["name"], false, false));
        t.push(tool("save_test", "Save a contract test (case) with the live contract, replacing one of the same name. Use run_tests with `case` first.",
            json!({"name": {"type": "string"}, "case": {"type": "object"}}), &["name", "case"], false, false));
        t.push(tool("delete_test", "Delete a contract test (case) by name.", json!({"name": {"type": "string"}}), &["name"], false, true));
        t.push(tool("try_automation", "Dry run: what one automation would do to one existing record, step by step (each step ran or skipped and why, each lookup and what it found, each create or update with its values), with nothing saved and nothing sent. Automations it would set off are listed, not run. With `contract` (YAML), tries a proposed contract's automation.",
            json!({"name": {"type": "string"}, "record": {"type": "string", "description": "Id of the record to try it on"}, "contract": {"type": "string"}}), &["name", "record"], true, false));
        t.push(tool("draft_test_from_trial", "A draft contract test from a dry run on a real record: its records with names, addresses, phone numbers and ids replaced by made-up ones, and what the run does as `expect`. Nothing is saved: show it to the person, then save_test.",
            json!({"name": {"type": "string"}, "record": {"type": "string"}}), &["name", "record"], true, false));
        t.push(tool("pause_automation", "Pause or resume an automation. While paused nothing new is queued for it and its queued runs wait.",
            json!({"name": {"type": "string"}, "paused": {"type": "boolean"}}), &["name", "paused"], false, false));
    }
    t
}

/// An error of the core, as a tool error's text (the same shape as REST's `error`).
fn api_err((_, code, message, field): crate::ApiErr) -> String {
    json!({"code": code, "message": message, "field": field}).to_string()
}

/// `upload_file`: the same upload as `POST /api/v1/files` (a pending file
/// only this caller can see or attach), from base64 instead of a raw body.
fn upload_file(app: &App, actor: &Actor, a: &Value) -> Result<Value, String> {
    if let Some(k) = a.as_object().into_iter().flatten().map(|(k, _)| k).find(|k| !["name", "mime", "content_base64"].contains(&k.as_str())) {
        return Err(format!("unknown argument `{k}`"));
    }
    let text = |k: &str| a.get(k).and_then(Value::as_str).unwrap_or("");
    if text("name").trim().is_empty() {
        return Err(api_err((422, "required", "name is required: the file name with its extension, e.g. card.jpg".into(), Some("name".into()))));
    }
    let b64 = text("content_base64");
    // a data URL (data:image/png;base64,...) is taken as its base64 part
    let b64 = match b64.strip_prefix("data:").and_then(|r| r.split_once(";base64,")) {
        Some((_, rest)) => rest,
        None => b64,
    };
    let max = crate::files::upload_max();
    let size = |n: u64| if n < 1024 * 1024 { format!("{} KB", n.div_ceil(1024)) } else { format!("{:.1} MB", n as f64 / (1024.0 * 1024.0)) };
    let too_large = |n: u64| api_err((413, "too_large", format!("the file is {}, larger than the {} limit (KEELSON_MAX_UPLOAD_MB)", size(n), size(max)), Some("content_base64".into())));
    // before decoding: base64 is 4 characters for every 3 bytes
    let approx = (b64.bytes().filter(|b| !b.is_ascii_whitespace()).count() as u64 / 4) * 3;
    if approx > max + 3 {
        return Err(too_large(approx));
    }
    let bytes = crate::files::decode_base64(b64).ok_or_else(|| api_err((422, "invalid_base64", "content_base64 is not valid base64: send the file's bytes base64-encoded (A-Z, a-z, 0-9, + and /, with = padding)".into(), Some("content_base64".into()))))?;
    if bytes.len() as u64 > max {
        return Err(too_large(bytes.len() as u64));
    }
    crate::files::upload(app, actor, text("name"), text("mime"), &bytes).map_err(api_err)
}

/// Files over this are returned by `read_file` as their description only.
pub const READ_FILE_MAX: usize = 5 * 1024 * 1024;

/// The image type an MCP client can show, from the bytes themselves (the
/// stored type is whatever the uploader said).
fn image_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    crate::assets::sniff(bytes)
}

/// `read_file`: a file the caller may download with `GET /api/v1/files/{id}`
/// (the same check), as MCP content: its description, then an image, text or
/// the bytes as an embedded resource.
fn read_file(app: &App, actor: &Actor, a: &Value) -> Result<Vec<Value>, String> {
    if let Some(k) = a.as_object().into_iter().flatten().map(|(k, _)| k).find(|k| k.as_str() != "id") {
        return Err(format!("unknown argument `{k}`"));
    }
    let id = a.get("id").and_then(Value::as_str).unwrap_or("");
    if id.is_empty() {
        return Err(api_err((422, "required", "id is required: the file's id from its file field".into(), Some("id".into()))));
    }
    let f = crate::files::readable(app, actor, id).map_err(api_err)?;
    let mut meta = f.meta();
    if f.size as usize > READ_FILE_MAX {
        meta["note"] = json!(format!("larger than {} MB, so not returned here: download it with GET /api/v1/files/{}", READ_FILE_MAX / (1024 * 1024), f.id));
        return Ok(vec![json!({"type": "text", "text": meta.to_string()})]);
    }
    let store = app.files.as_ref().ok_or_else(|| api_err((501, "files_not_configured", "this Keelson server has no file storage set up, so attachments are not available".into(), None)))?;
    let bytes = match store.read(id) {
        Ok(b) => b,
        // the host (Cloudflare R2) fetches the bytes and runs the call again
        Err(_) if store.fetching(id) => return Err(api_err(crate::files::fetch_needed(&format!("file {}", f.name)))),
        Err(e) => return Err(api_err((500, "file_store_error", format!("could not read the file: {}", e), None))),
    };
    let uri = format!("keelson://files/{}", f.id);
    let body = if let Some(mime) = image_type(&bytes) {
        json!({"type": "image", "data": crate::assets::base64(&bytes), "mimeType": mime})
    } else {
        let textual = f.mime.starts_with("text/") || ["application/json", "application/xml", "application/csv", "application/x-yaml", "application/yaml"].contains(&f.mime.as_str()) || f.mime.ends_with("+json") || f.mime.ends_with("+xml");
        match std::str::from_utf8(&bytes) {
            Ok(text) if textual => json!({"type": "resource", "resource": {"uri": uri, "mimeType": f.mime, "text": text}}),
            _ => json!({"type": "resource", "resource": {"uri": uri, "mimeType": f.mime, "blob": crate::assets::base64(&bytes)}}),
        }
    };
    Ok(vec![json!({"type": "text", "text": meta.to_string()}), body])
}

fn call(app: &mut App, actor: &Actor, name: &str, a: &Value) -> Result<Value, String> {
    if name == "upload_file" {
        return upload_file(app, actor, a);
    }
    if name == "run_view" {
        if let Some(k) = a.as_object().into_iter().flatten().map(|(k, _)| k).find(|k| !["name", "from", "to", "filters", "group"].contains(&k.as_str())) { return Err(format!("unknown argument `{k}`")); }
        let args = crate::views::action_args(a).map_err(|(_, _, message, _)| message)?;
        let name = a["name"].as_str().filter(|s| !s.is_empty()).ok_or("name is required")?;
        return crate::views::run(&app.db, &app.contract, actor, name, &args).map_err(|(_, code, message, field)| json!({"code":code,"message":message,"field":field}).to_string());
    }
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
            if let Some(k) = a.get("filter").and_then(Value::as_object).into_iter().flatten().map(|(k, _)| k).find(|k| hidden.contains(crate::listing::filter_key(k).0)) {
                return Err(json!({"code":"unknown_filter","message":format!("cannot filter on `{k}`: it is not a field"),"field":k}).to_string());
            }
        }
    }
    let mut query = vec![];
    if a.get("labels").and_then(Value::as_bool) == Some(true) { query.push("labels=1".to_string()); }
    if let Some(names) = &selected { query.push(format!("fields={}", enc(&names.join(",")))); }
    let has_operators = a.get("filter").and_then(Value::as_object).is_some_and(|f| f.keys().any(|k| k.contains('.')));
    let pushed = name == "list_records" && (has_operators || edef.is_some_and(|e| {
        let hidden = crate::access::hidden(&app.contract, e, actor);
        a.get("filter").and_then(Value::as_object).into_iter().flatten().all(|(k, v)| {
            let Some(v) = v.as_str().filter(|v| !v.is_empty()) else { return false };
            crate::declared(e, k) && !hidden.contains(k) && !crate::is_file_field(e, k)
                && !matches!(k.as_str(), "version" | "fields" | "labels" | "q" | "sort" | "limit" | "offset")
                && crate::listing::classify_filter(v) == crate::listing::FilterClass::Plain
                && (e["fields"][k]["type"] != "datetime" || keelson_expr::normalize_datetime(v).is_none_or(|n| n == v))
        })
    }));
    if pushed {
        query.push(format!("limit={}", a.get("limit").and_then(Value::as_u64).unwrap_or(50).clamp(1,500)));
        query.push(format!("offset={}", a.get("offset").and_then(Value::as_u64).unwrap_or(0)));
        for (k,v) in a.get("filter").and_then(Value::as_object).into_iter().flatten() { query.push(format!("{}={}",enc(k),enc(&v.as_str().map(String::from).unwrap_or_else(|| v.to_string())))); }
    }
    let body = |k: &str| a.get(k).cloned().unwrap_or(json!({})).to_string();
    let (method, path, body) = match name {
        "summarize" => ("POST", "/api/v1/summarize".into(), a.to_string()),
        "list_views" => ("GET", "/api/v1/views".into(), String::new()),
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
        "related" => {
            let mut q = vec![];
            for k in ["limit", "offset", "cursor"] {
                if let Some(v) = a.get(k).filter(|v| !v.is_null()) {
                    q.push(format!("{}={}", k, enc(&v.as_str().map(String::from).unwrap_or_else(|| v.to_string()))));
                }
            }
            let section = s("section");
            if section.is_empty() && !q.is_empty() {
                return Err("limit, offset and cursor page one section: give `section` too".into());
            }
            let tail = if section.is_empty() { String::new() } else { format!("/{}", crate::path_encode(&section)) };
            ("GET", format!("/api/v1/records/{}/{}/related{}?{}", seg("entity")?, seg("id")?, tail, q.join("&")), String::new())
        }
        "preview_email" => ("GET", format!("/api/v1/records/{}/{}/email", seg("entity")?, seg("id")?), String::new()),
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
        "backup_status" => ("GET", "/api/v1/backups".into(), String::new()),
        "backup_now" => ("POST", "/api/v1/backups/run".into(), "{}".into()),
        "connector_status" => ("GET", "/api/v1/connectors".into(), String::new()),
        "connector_sends" => {
            let q = ["limit", "offset"].into_iter().filter_map(|k| a.get(k).map(|v| format!("{}={}", k, crate::path_encode(&v.to_string())))).collect::<Vec<_>>().join("&");
            ("GET", format!("/api/v1/connectors/{}/sends?{}", seg("entity")?, q), String::new())
        }
        "connector_settings" => ("PUT", format!("/api/v1/connectors/{}/settings", seg("entity")?), a["settings"].to_string()),
        "connector_sync_now" => ("POST", format!("/api/v1/connectors/{}/sync", seg("entity")?), "{}".into()),
        "connector_reread" => ("POST", format!("/api/v1/connectors/{}/reread", seg("entity")?), match a.get("since").and_then(|v| v.as_str()) {
            Some(s) => json!({"since": s}).to_string(),
            None => "{}".into(),
        }),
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
        "run_automation_on_existing" => {
            let mut b = serde_json::Map::new();
            for k in ["after", "limit"] {
                if let Some(v) = a.get(k).filter(|v| !v.is_null()) {
                    b.insert(k.into(), v.clone());
                }
            }
            ("POST", format!("/api/v1/automations/{}/existing", seg("name")?), Value::Object(b).to_string())
        }
        "list_tests" => ("GET", "/api/v1/tests".to_string(), String::new()),
        "get_test" => ("GET", format!("/api/v1/tests/{}", crate::path_encode(&s("name"))), String::new()),
        "run_tests" => {
            let mut b = serde_json::Map::new();
            for k in ["names", "case", "contract"] {
                if let Some(v) = a.get(k).filter(|v| !v.is_null()) {
                    b.insert(k.into(), v.clone());
                }
            }
            ("POST", "/api/v1/tests/run".to_string(), Value::Object(b).to_string())
        }
        "save_test" => ("PUT", format!("/api/v1/tests/{}", crate::path_encode(&s("name"))), json!({"case": a.get("case").cloned().unwrap_or(Value::Null)}).to_string()),
        "delete_test" => ("DELETE", format!("/api/v1/tests/{}", crate::path_encode(&s("name"))), String::new()),
        "try_automation" => {
            let mut b = json!({"record": s("record")});
            if let Some(c) = a.get("contract").filter(|v| !v.is_null()) {
                b["contract"] = c.clone();
            }
            ("POST", format!("/api/v1/automations/{}/try", seg("name")?), b.to_string())
        }
        "draft_test_from_trial" => ("POST", format!("/api/v1/automations/{}/try/case", seg("name")?), json!({"record": s("record")}).to_string()),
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
    let actor = &Actor { via: crate::auth::Via::Mcp, ..actor.clone() };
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
        "tools/list" => ok(json!({ "tools": tools(actor, &app.contract) })),
        "tools/call" => {
            let name = params.get("name").and_then(|n| n.as_str()).unwrap_or("");
            if !tools(actor, &app.contract).iter().any(|t| t["name"] == name) {
                return err(-32602, &format!("unknown tool `{}`", name));
            }
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            if name == "read_file" {
                return match read_file(app, actor, &args) {
                    Ok(content) => ok(json!({ "content": content, "isError": false })),
                    Err(e) => ok(json!({ "content": [{ "type": "text", "text": e }], "isError": true })),
                };
            }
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
