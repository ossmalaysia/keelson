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
        tool("list_views", "List readable named summaries and calendars. Prefer a view when one fits. State its description/where when answering; never add up different currencies. _empty counts records without a value. Draw charts yourself.", json!({}), &[], true, false),
        tool("run_view", "Run a named summary or calendar, or drill into a summary group. Calendars take both from and to as inclusive YYYY-MM-DD dates and default to the current local month when omitted. State the view's description/where and period, report truncation and _empty counts, and keep currencies separate.", json!({"name": {"type": "string"}, "from": {"type": "string"}, "to": {"type": "string"}, "filters": {"type": "object"}, "group": {"type": "object"}}), &["name"], true, false),
        tool("describe_app", "Describe this app: entities, fields with types, computed fields, invariants and lifecycle states/transitions. Call this first.", json!({}), &[], true, false),
        tool("list_records", "List records of an entity. Optional exact-match filters, inclusive field.from/field.to ranges on date, datetime, number and money (plain datetime dates use app.timezone), and field.in comma-separated lists of 1 to 50 text, enum, ref, user or email values, a limit (default 50, max 500) and an offset. When more records follow, the result has next_offset: call again with offset=next_offset to read the rest. With labels=true the result also has _labels: {Entity: {id: name}} for the records returned and the records their ref fields point at, so you can say \"Happy Client\" instead of an id.",
            json!({"entity": ent, "fields": fields, "filter": {"type": "object", "description": "Field filters support field.from, field.to and field.in as well as exact matches, e.g. {\"stage\": \"Proposal\"}"}, "limit": {"type": "integer"}, "offset": {"type": "integer", "description": "Records to skip; use next_offset from the previous call"}, "labels": {"type": "boolean", "description": "Also return the names (labels) of these records and of the records they link to"}, "all_fields": {"type": "boolean", "description": "Return every field you may read. Without it (and without fields), an entity with a `card` in describe_app lists only the card's fields, and the result says which under summary"}}), &["entity"], true, false),
        tool("related", "A record's related records, as its page shows them: the sections its entity declares under `related` (e.g. a customer's contacts, deals and unpaid invoices), only those you may see, each with total. Without section: the first rows of every section. A timeline section merges several entities newest first by date (items: entity, id, at, title, text, direction; total and left_out, records with no date, come with its first page only; a section that cannot be read has error instead of items). With section: one page of it; pass offset=next_offset (a list) or cursor=next_cursor (a timeline) for the next page (limit default 20, max 100).",
            json!({"entity": ent, "id": id, "section": {"type": "string", "description": "A section name from describe_app (entity's `related`)"}, "limit": {"type": "integer"}, "offset": {"type": "integer", "description": "Rows to skip in a list section; use next_offset from the previous call"}, "cursor": {"type": "string", "description": "A timeline section's next page: next_cursor from the previous call, as given"}}), &["entity", "id"], true, false),
        tool("start_from", "Start a record from another one, as a button on its page does (the entity's `create_from` in describe_app, e.g. an invoice's Record payment): returns the new record's filled-in values, its one filled-in line when it has one, and `batch`, the operations that save both. Nothing is saved: show the person the values, change what they ask, then send `batch` with batch_records (keep `$new.id` and `$new.<field>` as they are). Without name: every button that applies to the record now. With name: that one; not_available when it does not apply now.",
            json!({"entity": ent, "id": id, "name": {"type": "string", "description": "A button name from describe_app (the entity's `create_from`)"}}), &["entity", "id"], true, false),
        tool("search_records", "Find records anywhere in the app by name or by a searchable field (a customer name, a quotation number, an email) when you do not know the entity or the id. Returns {items: [{entity, id, label, match: {field, value}}], truncated}: only records you may read, in menu order, names starting with the text first. Then use get_record with the entity and id.",
            json!({"q": {"type": "string", "description": "Text to look for, ignoring case"}, "limit": {"type": "integer", "description": "At most this many in all (default 20, max 50)"}, "per_entity": {"type": "integer", "description": "At most this many from one entity (default 5, max 20)"}, "entities": {"type": "array", "items": {"type": "string"}, "description": "Only these entities (any readable entity with a name or searchable field, even one left out of the search)"}}), &["q"], true, false),
        tool("my_pending_approvals", "Records waiting for an approval decision you may make right now (every entity; your roles, access and the moves' guards are checked), newest waiting first. Each item has entity, id, label, state, waiting_since, a summary of its list columns and decisions: [{move, title, field, to, inputs, needs_input}]. Make a decision with update_record, setting `field` to `to` and filling the move's inputs, e.g. {\"status\": \"APPROVED\"} or {\"status\": \"DRAFT\", \"reject_reason\": \"...\"}. needs_input=true: the move's guard reads its inputs, so it is only known once they are filled. Ask the person before deciding for them.",
            json!({"entity": {"type": "string", "description": "Only this entity"}, "limit": {"type": "integer", "description": "Default 50, max 200"}}), &[], true, false),
        tool("list_notifications", "Your own notifications (what the app's automations told you about), newest first, with how many are unread (unread) and how many read ones are still listed (read), and more=true when another page follows. Each has id, title, body, url (a link inside the app such as #/Quotation/<id>), entity, record_id, created_at and read_at. Cleared ones are left out, and so are read ones older than 30 days (they are kept, not deleted). With group=true, repeats of the same alert about the same record come as one item with count and ids (every member's id): mark or clear each id to act on the group.",
            json!({"unread": {"type": "boolean", "description": "Only unread ones"}, "read": {"type": "boolean", "description": "Only read ones"}, "group": {"type": "boolean", "description": "Fold repeats into one item; limit and offset then count groups"}, "limit": {"type": "integer", "description": "Default 50, max 200"}, "offset": {"type": "integer", "description": "Skip this many (for the next page)"}}), &[], true, false),
        tool("mark_notifications_read", "Mark one of your notifications read (id), or all of them (all=true).",
            json!({"id": {"type": "string"}, "all": {"type": "boolean"}}), &[], false, false),
        tool("clear_notifications", "Take one of your notifications off your list (id; it is marked read too), or every read one (read=true). Cleared ones are kept on the server, not deleted, and are no longer listed. Ask the person before clearing all their read ones.",
            json!({"id": {"type": "string"}, "read": {"type": "boolean"}}), &[], false, false),
        tool("send_test_notification", "Send yourself a \"Test notification\" on every device where you turned notifications on, to check that they arrive (for example when the person says notifications do not show). Fixed text, no record; at most one every 30 seconds. Returns {id, devices, if_not_shown}. Use the if_not_shown checklist if the test does not pop up. An error says when no device has them turned on.",
            json!({}), &[], false, false),
        tool("get_record","Get one record by id. With labels=true the result also has _labels: {Entity: {id: name}} for it and the records its ref fields point at. A readable email waiting to be sent during a stall includes $sending with stalled_since (Unix milliseconds) and queued_at (the record's own approval time).", json!({"entity": ent, "id": id, "fields": fields, "labels": {"type": "boolean", "description": "Also return the names (labels) of this record and of the records it links to"}}), &["entity", "id"], true, false),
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
        tool("preview_merge", "Preview merging two duplicate records of one entity (describe_app shows `can.merge`): drop is merged into keep. Returns the plan (records whose link moves, collapsed children such as contacts with the same email, the kept record's empty fields filled from the dropped one, what happens to the dropped record: deleted or kept and marked), warnings, and a confirm_token good for 10 minutes. A move through a hidden field omits field, leaves ids empty, and counts all records as hidden. Child merges with unreadable records or links are counted by entity in hidden_collapses. Matching values and labels follow field access. Changes nothing. Show the person the returned plan and warnings in full; only a person signed in may confirm, never an API key.",
            json!({"entity": ent, "keep": {"type": "string", "description": "Id of the record that stays"}, "drop": {"type": "string", "description": "Id of the duplicate merged into it"}}), &["entity", "keep", "drop"], true, false),
        tool("merge_records", "Merge drop into keep, as preview_merge showed. Only after the person has seen the preview and agreed. Pass the confirm_token from that preview (single use, 10 minutes, yours only); if anything changed since, it is refused and you preview again. All or nothing.",
            json!({"entity": ent, "keep": {"type": "string"}, "drop": {"type": "string"}, "confirm_token": {"type": "string"}}), &["entity", "keep", "drop", "confirm_token"], false, true),
        tool("upload_file", "Upload a file (such as a photo of a name card) to put into a record's file field. Two steps: upload_file, then create_record or update_record with the field set to the returned id (a list of ids if the field holds several). Until then the file is pending and only you can see or attach it. The field's own limits (accepted types, max_mb) are checked when it is attached. A field with reuse: true (describe_app) also takes the id of a file already in the app that you may read, such as a proposal version or a mail attachment from get_record: name that id instead of uploading the file again. Here the file goes as base64 inside this call (about one token per 1.5 bytes): for anything but a small file, use create_upload_link if you have a code or shell tool.",
            json!({"name": {"type": "string", "description": "File name with its extension, e.g. card.jpg"}, "mime": {"type": "string", "description": "Media type, e.g. image/jpeg or application/pdf"}, "content_base64": {"type": "string", "description": "The file's bytes in base64. The whole call must fit the server's request limit (KEELSON_MAX_UPLOAD_MB, 10 MB by default), so a file can be about three quarters of it (7.5 MB by default)."}}), &["name", "content_base64"], false, false),
        tool("create_upload_link", "Upload a file without writing it out as base64: use this instead of upload_file for anything but a small file, when you have a code or shell tool that can reach this server. Answers a one-time url (10 minutes, one file) and an example: send the file's raw bytes there with PUT or POST (curl -sS -T file url). That answers {id, name, mime, size, sha256}, the same as upload_file: then set a file field to the id with create_record or update_record. The file is pending and only you can see or attach it until then. No sign-in is needed on that url: the link is the permission, so never show it to anyone or put it in a record.",
            json!({"name": {"type": "string", "description": "File name with its extension, e.g. proposal.pdf"}, "mime": {"type": "string", "description": "Media type, e.g. application/pdf (else taken from the upload's Content-Type)"}}), &["name"], false, false),
        tool("read_file", "Read a file from a record's file field by its id (a file field's value is {id, name, mime, size}). Only when you may read that record and field. An image (PNG, JPEG, GIF, WebP) comes back as an image you can look at; text as text; other files as their bytes. Files over 5 MB come back as name, type and size only: download them with GET /api/v1/files/{id}.",
            json!({"id": {"type": "string", "description": "File id"}}), &["id"], true, false),
        tool("list_files", "Find a file anywhere in the app: every file in a record's file field (an uploaded document, a proposal version, a mail attachment) and every kept version of an issued document (a quotation's or invoice's PDF) you may open, newest first. Filter by q (text in the file name, the record's name or the document type), type (pdf, image, spreadsheet, document, presentation, text, archive, email, other), kind (the document type, e.g. Quotation or RFP; `kinds` in the answer lists them) and entity; sort by name, at, size, kind or type (- first for descending); limit (default 50, max 200) and offset (next_offset). Each item has its record (entity, record_id, record_label) and file_id for a file: name that id in an email's attachments field to attach it without uploading again. An issued document is attached with the email's own quotation or invoice field instead. Open a file with read_file (file_id) or get_document (entity, record_id as id, doc as document, version).",
            json!({"q": {"type": "string"}, "type": {"type": "string"}, "kind": {"type": "string"}, "entity": {"type": "string"}, "sort": {"type": "string"}, "limit": {"type": "integer"}, "offset": {"type": "integer"}}), &[], true, false),
        tool("list_documents", "Pass exactly one of id and template. With entity and id, list a record's documents and their kept versions. draft_current is true when an unversioned request opens a draft and the document has a kept version. preview_available is false when only kept versions are available. With entity and template (the template record id), list the readable document entities and definitions bound to that template entity. Each row reports whether the record is in use and whether its layout is valid, with every error. The current template is shown as id and version when readable, or null when unreadable or the fallback is used. The requested template record and source field must be readable.",
            json!({"entity": ent, "id": id, "template": {"type": "string", "description": "Template record id, instead of id"}}), &["entity"], true, false),
        tool("preview_email", "Preview an email record before approving it. Shows intended recipients, message, attachment details, problems and status. Does not send or queue it.",
            json!({"entity": ent, "id": id}), &["entity", "id"], true, false),
        tool("get_document_data", "The data a document shows: the record, its lines and the document's state, with what its audience may not see left out. Without version, you get a draft if no version has been kept. A non-terminal state reachable from the initial state without taking the move that keeps the document also shows a draft, except when the state is reachable from where that move ends without going through the initial state or any state where the move starts. Otherwise you get the latest kept version. Set preview=true without a version to ask for the draft. A conditional document offers a draft only when the record uses it.",
            json!({"entity": ent, "id": id, "document": {"type": "string", "description": "Document name from list_documents, e.g. quotation"}, "version": {"type": "integer"}, "preview": {"type": "boolean"}}), &["entity", "id", "document"], true, false),
        tool("get_document", "A document as a PDF file, the same file the screen opens. Without version, you get a draft if no version has been kept. A non-terminal state reachable from the initial state without taking the move that keeps the document also shows a draft, except when the state is reachable from where that move ends without going through the initial state or any state where the move starts. Otherwise you get the latest kept version. Set preview=true without a version to always get the draft. Set template to a template record id to preview that layout on this record. You must be able to read both records and the template source field. Omit version for a template preview. Every draft page is marked DRAFT (for staff only). version: a kept version from list_documents. Only when you may read the record; a version made by someone who sees more than you is refused. The PDF comes back as an embedded application/pdf resource; over 5 MB, as its name and size only, with the REST address to download it.",
            json!({"entity": ent, "id": id, "document": {"type": "string", "description": "Document name from list_documents, e.g. quotation"}, "version": {"type": "integer"}, "preview": {"type": "boolean"}, "template": {"type": "string", "description": "Template record id for a draft preview"}}), &["entity", "id", "document"], true, false),
        tool("list_assets", "List the asset library: named images such as the logo or stamp that documents use, with their versions, which are missing and which documents use them. Read only: only an admin uploads or restores assets, in the Keelson UI.", json!({}), &[], true, false),
        tool("explain_record", "Explain a record from engine facts: each computed value and invariant with its expression, result and evaluation trace. Use this to answer 'why'.",
            json!({"entity": ent, "id": id}), &["entity", "id"], true, false),
    ];
    if scope >= Scope::Build {
        t.push(tool("backup_status", "Backup settings without secrets, last runs and provider archives.", json!({}), &[], true, false));
        t.push(tool("connector_status", "Connector settings without secrets, last and next sync, counts and errors. For admins, `jobs` also gives the background worker state, last tick and error, disk free space, queued sends, and individual job schedules.", json!({}), &[], true, false));
        t.push(tool("connector_sends", "List an entity's email send attempts, newest first. Includes recipients, mailbox, state and errors.",
            json!({"entity": {"type": "string"}, "limit": {"type": "integer"}, "offset": {"type": "integer"}}), &["entity"], true, false));
        let contract = json!({"type": "string", "description": "The complete new contract as YAML. Prefer `edits`: re-sending a large contract is slow."});
        let edits = json!({"type": "array", "description": "Changes to the live contract's text, applied in order: each replaces `old` (copied exactly from get_contract, found exactly once; add a neighbouring line if it repeats) with `new` (empty text removes it). Needs base_version.",
            "items": {"type": "object", "properties": {"old": {"type": "string"}, "new": {"type": "string"}}, "required": ["old", "new"]}});
        let base = json!({"type": "integer", "description": "The contract version you read (get_contract's `version`). Refused if another version went live since: read again and redo the change."});
        t.push(tool("get_contract", "Read the live contract and its version before proposing a change. With no arguments: its outline (each top-level section and each entity, with its lines). `part`: one entity or section's YAML, exactly as written, to copy `old` text for edits from. `full: true`: the whole contract (large; slow to read); `with_tests: true` adds the kept contract tests (larger still; list_tests reads them one by one).",
            json!({"part": {"type": "string", "description": "An entity name (e.g. Quotation) or a top-level section (e.g. roles, automations)"}, "full": {"type": "boolean"}, "with_tests": {"type": "boolean"}}), &[], true, false));
        t.push(tool("validate_change", "Dry run a proposed contract: validates it, runs the contract tests on it and reports the plain-language diff and the impact on existing data: `impact` is only what this change brings in or makes worse; `already_true` is what is already true of the stored data on the live contract (not caused by the change). Stores nothing. propose_change runs the same checks and returns the same report, so you need not validate first. Give `edits` and `base_version` (or the whole `contract`).",
            json!({"edits": edits.clone(), "base_version": base.clone(), "contract": contract.clone()}), &[], true, false));
        t.push(tool("propose_change", "Submit a contract change as a change request for a human owner to approve in the Keelson UI. It is validated and tested first and the report comes back with it (`impact`: what this change brings in or makes worse; `already_true`: what the live contract already has, not caused by it). This does NOT apply it; nothing goes live without approval. Give `edits` and `base_version` (or the whole `contract`).",
            json!({"edits": edits, "base_version": base, "contract": contract, "summary": {"type": "string", "description": "One plain-language sentence on what changes and why."}}), &["summary"], false, false));
        t.push(tool("check_access", "Who can do what: for each role in the contract, which entities it can read, create, update and delete (and under what condition), and which fields are hidden or read-only. A condition may read through links (`account.owner.login == user.name`); `reads_through_links` names the linked records it reads, which are checked as stored and never shown. Use it to answer questions like 'can sales see cost?' and to check a contract before proposing it.", json!({}), &[], true, false));
        t.push(tool("list_changes", "List change requests, proposed first and newest first within each group. Give a limit (recommended) or offset for a light page with status, applied version, change class and test counts. With neither argument, returns up to 200 changes with their reports. Use get_change to read one report. A proposed change marked updating is being brought up to date and tested again.",
            json!({"limit": {"type": "integer", "description": "Page size, 1 to 200 (default 25 for a light page)"}, "offset": {"type": "integer", "description": "Rows to skip, from next_offset (default 0)"}}), &[], true, false));
        t.push(tool("get_change", "Read one change request and its full report. Set contract to true to include the proposed contract text and its test cases. Check updating, report.rebased, or a stale change's note before acting on it.",
            json!({"id": {"type": "string", "description": "Change id from list_changes"}, "contract": {"type": "boolean", "default": false}}), &["id"], true, false));
        t.push(tool("list_automations", "List the contract's automations (what fires each, the role it acts as), whether each is paused, and how many runs it has in each status.", json!({}), &[], true, false));
        t.push(tool("list_automation_runs", "List automation runs, newest first: what fired them, the step reached, for failures the error and how many times it happened, and for a for_each the linked records it changed or that were refused (children). Filter by status (queued, done, failed, cancelled, skipped) and automation.",
            json!({"status": {"type": "string", "enum": automations::STATUSES}, "automation": {"type": "string"}, "limit": {"type": "integer"}, "offset": {"type": "integer"}}), &[], true, false));
        t.push(tool("list_tests", "List the contract tests (cases) kept with the live contract: each has name, given (records loaded first), when (the actions) and expect (what must be true afterwards).", json!({}), &[], true, false));
        t.push(tool("get_test", "Read one contract test (case) by name.", json!({"name": {"type": "string"}}), &["name"], true, false));
        t.push(tool("run_tests", "Run contract tests, each in an empty scratch database of its own (never the app's data): all kept tests, those named, or one case given here. With `contract` (YAML) they run against that proposed contract instead of the live one. Returns passed, failed and, per case, failures in words.",
            json!({"names": {"type": "array", "items": {"type": "string"}}, "case": {"type": "object", "description": "An unsaved case to run"}, "contract": {"type": "string", "description": "A proposed contract (YAML) to run them against"}}), &[], true, false));
    }
    if crate::remote_access::is_admin(actor) {
        t.push(tool("remote_access_status", "How this server is reached from outside (read only): whether a Cloudflare tunnel is on (quick, named or off), its public address, whether cloudflared is connected, when it last restarted, what set it up (the --tunnel flag, KEELSON_TUNNEL or the saved settings), and `gate`: whether a sign-in gate in front of the site (Cloudflare Access) was seen and when AI clients last got past it. `gate` is informational, noticed in memory since the server started; Keelson never trusts the gate for sign-in. Remote access cannot be changed over MCP: an admin changes it in Settings > Remote access, or with `keelson remote-access`, on the computer running Keelson.", json!({}), &[], true, false));
    }
    if scope >= Scope::Owner {
        t.push(tool("connector_restart_jobs", "Ask the background worker to run a tick now, starting a replacement if the old thread has exited. If a tick is still running, the request waits for it to finish. Check connector_status to see progress.", json!({}), &[], false, false));
        t.push(tool("backup_now", "Run an encrypted backup using saved settings.", json!({}), &[], false, false));
        t.push(tool("list_people", "List the accounts that can sign in (admin only, read only): each has name (the sign-in name a `user` field holds), role (its access: use, build or owner), created_at and roles (the app roles from the contract, which decide what records and fields the person can see and change). Roles are changed by an admin in Settings > People, not here and not on a record.", json!({}), &[], true, false));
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

/// `get_document`: a document's PDF, the same as
/// `GET /api/v1/documents/{Entity}/{id}/{doc}?format=pdf` (the same checks:
/// the record must be readable, a kept version must not have been made by
/// someone who sees more, and a draft shows only what the caller may see),
/// as MCP content: its description, then the PDF as an embedded resource.
fn get_document(app: &App, actor: &Actor, a: &Value) -> Result<Vec<Value>, String> {
    if let Some(k) = a.as_object().into_iter().flatten().map(|(k, _)| k).find(|k| !["entity", "id", "document", "version", "preview", "template"].contains(&k.as_str())) {
        return Err(format!("unknown argument `{k}`"));
    }
    let text = |k: &str| a.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let (ent, id, doc) = (text("entity"), text("id"), text("document"));
    if let Some(k) = [("entity", &ent), ("id", &id), ("document", &doc)].iter().find(|(_, v)| v.is_empty()).map(|(k, _)| *k) {
        return Err(api_err((422, "required", format!("{k} is required"), Some(k.into()))));
    }
    let mut q = vec!["format=pdf".to_string()];
    match a.get("version") {
        None | Some(Value::Null) => {}
        Some(v) => q.push(format!("version={}", v.as_i64().filter(|n| *n > 0).ok_or_else(|| api_err((400, "bad_request", "version must be a whole number from 1".into(), Some("version".into()))))?)),
    }
    if a.get("preview").and_then(Value::as_bool) == Some(true) {
        q.push("preview=1".into());
    }
    if let Some(template) = a.get("template") {
        let template = template.as_str().filter(|id| !id.is_empty()).ok_or_else(|| api_err((422, "invalid_document_template", "template must be a record id".into(), Some("template".into()))))?;
        q.push(format!("template={}", crate::path_encode(template)));
    }
    if crate::documents::has_record_templates(&app.contract) || app.contract["entities"][&ent]["documents"][&doc].get("when").is_some() {
        crate::set_clock(&app.contract);
    }
    let served = crate::documents::serve(&app.db, &app.contract, app.files.as_deref(), actor, &ent, &id, &doc, &q.join("&"), false).map_err(api_err)?;
    let crate::documents::Served::Pdf { body, file_id, filename, version, warnings } = served else {
        return Err(api_err((500, "server_error", "the document did not come back as a PDF".into(), None)));
    };
    let bytes = match (body, file_id) {
        (Some(b), _) => b,
        (None, Some(fid)) => {
            let store = app.files.as_ref().ok_or_else(|| api_err((501, "files_not_configured", "this server has no file storage, so it cannot read the kept document".into(), None)))?;
            match store.read(&fid) {
                Ok(b) => b,
                // the host (Cloudflare R2) fetches the bytes and runs the call again
                Err(_) if store.fetching(&fid) => return Err(api_err(crate::files::fetch_needed(&format!("document {}", filename)))),
                Err(e) => return Err(api_err((500, "file_store_error", format!("could not read the document: {}", e), None))),
            }
        }
        (None, None) => return Err(api_err((500, "server_error", "the PDF is missing".into(), None))),
    };
    let rest = format!("/api/v1/documents/{}/{}/{}?{}", crate::path_encode(&ent), crate::path_encode(&id), crate::path_encode(&doc), q.join("&"));
    let mut meta = json!({"name": filename, "mime": "application/pdf", "size": bytes.len(), "version": version, "draft": version.is_none(), "warnings": warnings});
    if version.is_none() {
        meta["note"] = json!("a DRAFT, drawn now and marked DRAFT on every page: not issued and not for the customer");
    }
    if bytes.len() > READ_FILE_MAX {
        meta["note"] = json!(format!("larger than {} MB, so not returned here: download it with GET {}", READ_FILE_MAX / (1024 * 1024), rest));
        return Ok(vec![json!({"type": "text", "text": meta.to_string()})]);
    }
    let uri = format!("keelson://documents/{}/{}/{}{}", crate::path_encode(&ent), crate::path_encode(&id), crate::path_encode(&doc), version.map(|v| format!("/v{v}")).unwrap_or_else(|| "/draft".into()));
    Ok(vec![json!({"type": "text", "text": meta.to_string()}), json!({"type": "resource", "resource": {"uri": uri, "mimeType": "application/pdf", "blob": crate::assets::base64(&bytes)}})])
}

fn call(app: &mut App, actor: &Actor, name: &str, a: &Value) -> Result<Value, String> {
    if name == "upload_file" {
        return upload_file(app, actor, a);
    }
    if name == "create_upload_link" {
        return crate::uploadlink::create(app, actor, a).map_err(api_err);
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
    let mut selected = a.get("fields").map(|v| v.as_array().map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect::<Vec<_>>()).unwrap_or_default());
    let edef = app.contract.get("entities").and_then(|e| e.get(s("entity")));
    // without `fields`, an entity with a `card` lists as a compact summary of the card's fields
    // (all_fields=true for every field); only fields this caller may read
    let mut summary: Option<Vec<String>> = None;
    if name == "list_records" && selected.is_none() && a.get("all_fields").and_then(Value::as_bool) != Some(true) {
        if let Some(e) = edef {
            let hidden = crate::access::hidden(&app.contract, e, actor);
            summary = crate::display::card_fields(e, &|n: &str| !hidden.contains(n)).filter(|f| !f.is_empty());
            selected = summary.clone();
        }
    }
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
            for k in ["unread", "read", "group"] {
                if a.get(k).and_then(|v| v.as_bool()) == Some(true) {
                    q.push(format!("{}=1", k));
                }
            }
            for k in ["limit", "offset"] {
                if let Some(n) = a.get(k).and_then(|v| v.as_u64()) {
                    q.push(format!("{}={}", k, n));
                }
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
        "send_test_notification" => ("POST", "/api/v1/push/test".to_string(), String::new()),
        "mark_notifications_read" => match (a.get("all").and_then(|v| v.as_bool()), s("id")) {
            (Some(true), _) => ("POST", "/api/v1/notifications/read-all".to_string(), String::new()),
            (_, id) if !id.is_empty() => ("POST", format!("/api/v1/notifications/{}/read", seg("id")?), String::new()),
            _ => return Err("give the notification's id, or all=true".into()),
        },
        "clear_notifications" => match (a.get("read").and_then(|v| v.as_bool()), s("id")) {
            (Some(true), _) => ("POST", "/api/v1/notifications/clear-read".to_string(), String::new()),
            (_, id) if !id.is_empty() => ("POST", format!("/api/v1/notifications/{}/clear", seg("id")?), String::new()),
            _ => return Err("give the notification's id, or read=true to clear every read one".into()),
        },
        "list_files" => {
            let enc = |v: &str| v.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{:02X}", b) }).collect::<String>();
            let mut q = vec![];
            for k in ["q", "type", "kind", "entity", "sort", "limit", "offset"] {
                match a.get(k) {
                    Some(Value::String(v)) if !v.is_empty() => q.push(format!("{}={}", k, enc(v))),
                    Some(Value::Number(n)) => q.push(format!("{}={}", k, n)),
                    _ => {}
                }
            }
            if let Some(k) = a.as_object().and_then(|o| o.keys().find(|k| !["q", "type", "kind", "entity", "sort", "limit", "offset"].contains(&k.as_str()))) {
                return Err(format!("unknown argument `{}`", k));
            }
            ("GET", format!("/api/v1/files?{}", q.join("&")), String::new())
        }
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
        "start_from" => {
            let name = s("name");
            let tail = if name.is_empty() { String::new() } else { format!("/{}", crate::path_encode(&name)) };
            ("GET", format!("/api/v1/records/{}/{}/create_from{}", seg("entity")?, seg("id")?, tail), String::new())
        }
        "preview_email" => ("GET", format!("/api/v1/records/{}/{}/email", seg("entity")?, seg("id")?), String::new()),
        "preview_merge" => ("POST", format!("/api/v1/records/{}/{}/merge", seg("entity")?, seg("keep")?), json!({"drop": s("drop")}).to_string()),
        "merge_records" => {
            if s("confirm_token").is_empty() {
                return Err("not merged: call preview_merge first, show the person the plan, then pass its confirm_token".into());
            }
            ("POST", format!("/api/v1/records/{}/{}/merge", seg("entity")?, seg("keep")?), json!({"drop": s("drop"), "confirm_token": s("confirm_token")}).to_string())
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
        "list_documents" => {
            let path = match (a.get("id"), a.get("template")) {
                (Some(_), None) => format!("/api/v1/documents/{}/{}", seg("entity")?, seg("id")?),
                (None, Some(_)) => format!("/api/v1/documents?entity={}&template={}", seg("entity")?, seg("template")?),
                (None, None) => return Err("provide either `id` or `template`".into()),
                (Some(_), Some(_)) => return Err("provide only one of `id` or `template`".into()),
            };
            ("GET", path, String::new())
        }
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
        "list_people" => ("GET", "/api/v1/users".into(), String::new()),
        "connector_status" => ("GET", "/api/v1/connectors".into(), String::new()),
        "connector_sends" => {
            let q = ["limit", "offset"].into_iter().filter_map(|k| a.get(k).map(|v| format!("{}={}", k, crate::path_encode(&v.to_string())))).collect::<Vec<_>>().join("&");
            ("GET", format!("/api/v1/connectors/{}/sends?{}", seg("entity")?, q), String::new())
        }
        "connector_settings" => ("PUT", format!("/api/v1/connectors/{}/settings", seg("entity")?), a["settings"].to_string()),
        "connector_sync_now" => ("POST", format!("/api/v1/connectors/{}/sync", seg("entity")?), "{}".into()),
        "connector_restart_jobs" => ("POST", "/api/v1/connectors/jobs/restart".into(), "{}".into()),
        "connector_reread" => ("POST", format!("/api/v1/connectors/{}/reread", seg("entity")?), match a.get("since").and_then(|v| v.as_str()) {
            Some(s) => json!({"since": s}).to_string(),
            None => "{}".into(),
        }),
        "remote_access_status" => ("GET", "/api/v1/remote-access".to_string(), String::new()),
        "explain_record" => ("GET", format!("/api/v1/explain/{}/{}", seg("entity")?, seg("id")?), String::new()),
        "get_contract" => {
            let flag = |k: &str| a.get(k).and_then(Value::as_bool) == Some(true);
            let q = if !s("part").is_empty() { format!("part={}", enc(&s("part"))) } else if flag("full") { if flag("with_tests") { String::new() } else { "cases=0".into() } } else { "outline=1".into() };
            ("GET", format!("/api/v1/contract?{}", q), String::new())
        }
        "validate_change" | "propose_change" => {
            let mut b = serde_json::Map::new();
            for k in ["contract", "edits", "base_version", "summary"] {
                if let Some(v) = a.get(k).filter(|v| !v.is_null()) {
                    b.insert(k.to_string(), v.clone());
                }
            }
            let path = if name == "validate_change" { "/api/v1/changes/validate" } else { "/api/v1/changes" };
            ("POST", path.to_string(), Value::Object(b).to_string())
        }
        "list_changes" => {
            let mut q = vec![];
            for k in ["limit", "offset"] {
                if let Some(v) = a.get(k).filter(|v| !v.is_null()) {
                    let n = v.as_i64().ok_or_else(|| format!("`{}` must be an integer", k))?;
                    q.push(format!("{}={}", k, n));
                }
            }
            let q = if q.is_empty() { "report=1&limit=200".into() } else { q.join("&") };
            ("GET", format!("/api/v1/changes?{}", q), String::new())
        }
        "get_change" => {
            let q = if a.get("contract").and_then(Value::as_bool) == Some(true) { "" } else { "?contract=0" };
            ("GET", format!("/api/v1/changes/{}{}", seg("id")?, q), String::new())
        }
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
    if let Some(f) = summary {
        out["summary"] = json!({"fields": f, "note": "A compact summary: only these fields (and id, version, created_at, updated_at) are returned. A field not listed here is left out, not empty. Pass all_fields=true, or fields, for more."});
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
            if name == "read_file" || name == "get_document" {
                let got = if name == "read_file" { read_file(app, actor, &args) } else { get_document(app, actor, &args) };
                return match got {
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
