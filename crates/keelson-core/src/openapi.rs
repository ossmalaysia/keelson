//! OpenAPI 3.1 description of the REST API, generated from the live contract,
//! so front-ends (and AI coding tools) can generate typed clients.
use serde_json::{json, Map, Value};

fn field_schema(f: &Value) -> Value {
    let mut s = match f.get("type").and_then(|t| t.as_str()).unwrap_or("text") {
        "number" | "money" => json!({"type": "number"}),
        "bool" => json!({"type": "boolean"}),
        "date" => json!({"type": "string", "format": "date"}),
        "datetime" => json!({"type": "string", "format": "date-time", "description": "ISO 8601 with Z or an offset; stored and returned in UTC as YYYY-MM-DDTHH:MM:SSZ"}),
        "email" => json!({"type": "string", "format": "email"}),
        "url" => json!({"type": "string", "format": "uri"}),
        "phone" => json!({"type": "string", "description": "phone number: digits, optional leading +, spaces, dashes, dots or brackets"}),
        "enum" => json!({"type": "string", "enum": f.get("values").cloned().unwrap_or(json!([]))}),
        "user" => json!({"type": "string", "description": "user name of an account; `default: current_user` fills in the caller"}),
        "ref" => json!({"type": "string", "description": format!("id of a {} record", f.get("entity").and_then(|e| e.as_str()).unwrap_or("?"))}),
        "file" => {
            let one = json!({"type": "string", "description": "id returned by POST /api/v1/files; sending back an existing value object unchanged keeps it; null clears it"});
            if multiple(f) { json!({"type": "array", "items": one}) } else { one }
        }
        _ => json!({"type": "string"}),
    };
    if let Some(d) = f.get("default") {
        s["default"] = d.clone();
    }
    s
}

fn multiple(f: &Value) -> bool {
    f.get("multiple").and_then(|m| m.as_bool()).unwrap_or(false)
}

/// What a `file` field looks like when read back: metadata only, bytes come from GET /files/{id}.
fn file_output(f: &Value) -> Value {
    let one = json!({"type": "object", "properties": {
        "id": {"type": "string"}, "name": {"type": "string"}, "mime": {"type": "string"}, "size": {"type": "integer"}}});
    let mut s = if multiple(f) { json!({"type": "array", "items": one}) } else { one };
    s["description"] = json!("file metadata; download with GET /api/v1/files/{id}");
    s
}

fn ok_json(schema: Value) -> Value {
    json!({"description": "Created", "content": {"application/json": {"schema": schema}}})
}

pub fn build(contract: &Value, base: &str, version: i64) -> Value {
    let empty = Map::new();
    let ents = contract.get("entities").and_then(|e| e.as_object()).unwrap_or(&empty);
    let mut schemas = Map::new();
    let mut paths = Map::new();
    let err = json!({"description": "Error", "content": {"application/json": {"schema": {"$ref": "#/components/schemas/Error"}}}});
    schemas.insert(
        "Error".into(),
        json!({"type": "object", "properties": {"error": {"type": "object", "properties": {
            "code": {"type": "string", "description": "e.g. transition_not_allowed, invariant_failed, guard_failed, unknown_field, conflict"},
            "message": {"type": "string"}, "field": {"type": ["string", "null"]},
            "operation": {"type": "integer", "description": "in a batch: the index of the operation that failed"}}}}}),
    );
    for (name, def) in ents {
        let fields = def.get("fields").and_then(|f| f.as_object()).unwrap_or(&empty);
        let mut input = Map::new();
        let mut required = vec![];
        for (k, f) in fields {
            input.insert(k.clone(), field_schema(f));
            if f.get("required").and_then(|r| r.as_bool()).unwrap_or(false) && f.get("default").is_none() {
                required.push(json!(k));
            }
        }
        let mut output = input.clone();
        for (k, f) in fields {
            if f.get("type").and_then(|t| t.as_str()) == Some("file") {
                output.insert(k.clone(), file_output(f));
            }
            // a numbered field is given by its series: read-only, never sent
            if let Some(n) = f.get("numbering") {
                input.remove(k);
                let mut s = field_schema(f);
                s["readOnly"] = json!(true);
                s["description"] = json!(format!("numbered automatically: {} (on {})", n.get("pattern").and_then(|p| p.as_str()).unwrap_or(""), n.get("on").and_then(|o| o.as_str()).unwrap_or("create")));
                output.insert(k.clone(), s);
            }
        }
        for k in ["id", "created_at", "updated_at"] {
            output.insert(k.into(), json!({"type": "string", "readOnly": true}));
        }
        output.insert("version".into(), json!({"type": "integer", "readOnly": true, "description": "send back on PATCH for optimistic concurrency"}));
        if let Some(c) = def.get("computed").and_then(|c| c.as_object()) {
            for (k, f) in c {
                let mut s = field_schema(f);
                s["readOnly"] = json!(true);
                s["description"] = json!(format!("computed: {}", f.get("expr").and_then(|e| e.as_str()).unwrap_or("")));
                output.insert(k.clone(), s);
            }
        }
        let mut desc = def.get("description").and_then(|d| d.as_str()).unwrap_or("").to_string();
        if let Some(lc) = def.get("lifecycle").filter(|l| l.is_object()) {
            let ts: Vec<String> = lc.get("transitions").and_then(|t| t.as_array()).map(|a| {
                a.iter().map(|t| {
                    let roles = t.get("roles").map(|r| format!(" (roles: {})", r)).unwrap_or_default();
                    format!("{} -> {}{}", t.get("from").map(|f| f.to_string()).unwrap_or_default(), t.get("to").and_then(|x| x.as_str()).unwrap_or("?"), roles)
                }).collect()
            }).unwrap_or_default();
            desc.push_str(&format!(" Lifecycle on `{}`: {}.", lc.get("field").and_then(|f| f.as_str()).unwrap_or("?"), ts.join("; ")));
        }
        schemas.insert(name.clone(), json!({"type": "object", "description": desc.trim(), "properties": output}));
        schemas.insert(format!("{}Input", name), json!({"type": "object", "properties": input, "required": required, "additionalProperties": false}));
        let rec = json!({"$ref": format!("#/components/schemas/{}", name)});
        let inp = json!({"content": {"application/json": {"schema": {"$ref": format!("#/components/schemas/{}Input", name)}}}});
        let ok = |schema: Value| json!({"description": "OK", "content": {"application/json": {"schema": schema}}});
        let id = json!([{"name": "id", "in": "path", "required": true, "schema": {"type": "string"}}]);
        // record names (labels.rs): `?labels=1` adds `_labels: { Entity: { id: name } }`
        let fields_param = json!({"name":"fields", "in":"query", "required":false, "description":"Comma-separated readable fields to return; id, version, created_at and updated_at are always included. Unknown, hidden or empty names are an error.", "schema":{"type":"string"}});
        let labels_param = json!({"name": "labels", "in": "query", "required": false, "description": "1: also return _labels, the names of these records and of the records their ref fields point at", "schema": {"type": "string", "enum": ["1"]}});
        let labels_map = json!({"type": "object", "description": "{ Entity: { id: name } }", "additionalProperties": {"type": "object", "additionalProperties": {"type": "string"}}});
        paths.insert(format!("/api/v1/records/{}", name), json!({
            "get": {"operationId": format!("list{}", name), "tags": [name], "parameters": [labels_param.clone(), fields_param.clone()], "responses": {"200": ok(json!({"type": "object", "properties": {"items": {"type": "array", "items": rec}, "_labels": labels_map}}))}},
            "post": {"operationId": format!("create{}", name), "tags": [name], "requestBody": inp, "responses": {"201": ok(rec.clone()), "422": err}},
        }));
        paths.insert(format!("/api/v1/records/{}/{{id}}", name), json!({
            "parameters": id,
            "get": {"operationId": format!("get{}", name), "tags": [name], "parameters": [labels_param, fields_param], "description": "With labels=1 the record also has _labels: { Entity: { id: name } }.", "responses": {"200": ok(rec.clone()), "404": err}},
            "patch": {"operationId": format!("update{}", name), "tags": [name], "description": "Partial update. Lifecycle transitions, guards and invariants are enforced.",
                "requestBody": inp, "responses": {"200": ok(rec.clone()), "404": err, "409": err, "422": err}},
            "delete": {"operationId": format!("delete{}", name), "tags": [name], "responses": {"200": {"description": "Deleted"}, "404": err}},
        }));
        paths.insert(format!("/api/v1/explain/{}/{{id}}", name), json!({
            "parameters": id,
            "get": {"operationId": format!("explain{}", name), "tags": [name], "description": "Computed values and invariants with their evaluation trace.", "responses": {"200": {"description": "OK"}}},
        }));
    }
    paths.insert("/api/v1/search".into(), json!({
        "get": {"operationId": "search", "tags": ["search"],
            "description": "Find records across the app by their name (label) and searchable fields, ignoring case: only entities in the search (`search`, default: those in the menu), only fields and records the caller may read. Entities in menu order; names starting with the text first. Bounded: at most per_entity from each entity and limit in all; truncated is true when more may exist.",
            "parameters": [
                {"name": "q", "in": "query", "required": true, "schema": {"type": "string"}},
                {"name": "limit", "in": "query", "required": false, "description": "default 20, at most 50", "schema": {"type": "integer"}},
                {"name": "per_entity", "in": "query", "required": false, "description": "default 5, at most 20", "schema": {"type": "integer"}},
                {"name": "entity", "in": "query", "required": false, "description": "only this entity (repeatable)", "schema": {"type": "string"}}],
            "responses": {"200": ok_json(json!({"type": "object", "properties": {
                "items": {"type": "array", "items": {"type": "object", "properties": {
                    "entity": {"type": "string"}, "id": {"type": "string"}, "label": {"type": ["string", "null"]},
                    "match": {"type": "object", "properties": {"field": {"type": "string"}, "value": {"type": "string"}}}}}},
                "truncated": {"type": "boolean"}}})), "400": err.clone()}},
    }));
    let input = json!({"type": "object", "properties": {"field": {"type": "string"}, "title": {"type": "string"}, "type": {"type": "string"}, "values": {"type": ["array", "null"]}}});
    let decision = json!({"type": "object", "properties": {
        "move": {"type": ["string", "null"]}, "title": {"type": "string"}, "field": {"type": "string"}, "to": {"type": "string"},
        "inputs": {"type": "array", "items": input}, "needs_input": {"type": "boolean"}}});
    paths.insert("/api/v1/inbox".into(), json!({
        "get": {"operationId": "inbox", "tags": ["approvals"],
            "description": "The caller's approval inbox: every record, of every entity, in a state an approval move (`approval: true` on a transition) leaves, on which the caller may make at least one such move right now (read and update access, the move's roles, guard, invariants and locks, checked as the save would). A guard that reads the move's inputs is not evaluated; that decision has needs_input: true. Newest waiting first (waiting_since: the record's last change). Bounded: only entities with approval moves the caller's roles allow, at most 200 records read per entity; truncated is true when more may exist. Make a decision with PATCH /api/v1/records/{Entity}/{id}: { <field>: <to>, ...inputs, version }.",
            "parameters": [
                {"name": "limit", "in": "query", "required": false, "description": "default 50, at most 200", "schema": {"type": "integer"}},
                {"name": "entity", "in": "query", "required": false, "description": "only this entity (repeatable)", "schema": {"type": "string"}}],
            "responses": {"200": ok_json(json!({"type": "object", "properties": {
                "items": {"type": "array", "items": {"type": "object", "properties": {
                    "entity": {"type": "string"}, "id": {"type": "string"}, "version": {"type": "integer"}, "label": {"type": ["string", "null"]},
                    "state": {"type": "string"}, "waiting_since": {"type": "string"}, "summary": {"type": "object"},
                    "decisions": {"type": "array", "items": decision}}}},
                "count": {"type": "integer"}, "truncated": {"type": "boolean"}, "can_approve": {"type": "boolean"},
                "_labels": {"type": "object", "description": "{ Entity: { id: name } }"}}})), "400": err.clone(), "404": err.clone()}},
    }));
    let obj = json!({"type": "object"});
    paths.insert("/api/v1/notifications".into(), json!({
        "get": {"operationId": "listNotifications", "tags": ["notifications"], "description": "The caller's own notifications (from automations' notify actions), newest first, with the unread count.",
            "parameters": [{"name": "unread", "in": "query", "required": false, "schema": {"type": "string", "enum": ["1"]}}, {"name": "limit", "in": "query", "required": false, "schema": {"type": "integer"}}, {"name": "offset", "in": "query", "required": false, "schema": {"type": "integer"}}],
            "responses": {"200": ok_json(json!({"type": "object", "properties": {"unread": {"type": "integer"}, "items": {"type": "array", "items": {"type": "object", "properties": {
                "id": {"type": "string"}, "title": {"type": "string"}, "body": {"type": ["string", "null"]}, "url": {"type": ["string", "null"]}, "entity": {"type": ["string", "null"]}, "record_id": {"type": ["string", "null"]}, "created_at": {"type": "string"}, "read_at": {"type": ["string", "null"]}}}}}}))}},
    }));
    paths.insert("/api/v1/notifications/{id}/read".into(), json!({"post": {"operationId": "readNotification", "tags": ["notifications"], "parameters": [{"name": "id", "in": "path", "required": true, "schema": {"type": "string"}}], "responses": {"200": ok_json(obj.clone()), "404": err.clone()}}}));
    paths.insert("/api/v1/notifications/read-all".into(), json!({"post": {"operationId": "readAllNotifications", "tags": ["notifications"], "responses": {"200": ok_json(obj.clone())}}}));
    paths.insert("/api/v1/push/key".into(), json!({"get": {"operationId": "pushKey", "tags": ["notifications"], "description": "The server's VAPID public key (base64url) for PushManager.subscribe, or null when this server sends no pushes; and how many devices the caller has subscribed.", "responses": {"200": ok_json(obj.clone())}}}));
    paths.insert("/api/v1/push/subscriptions".into(), json!({
        "post": {"operationId": "subscribePush", "tags": ["notifications"], "description": "Store this browser's PushSubscription ({ endpoint, keys: { p256dh, auth } }) for the signed-in person. The endpoint must be a browser push service.", "requestBody": {"required": true, "content": {"application/json": {"schema": obj.clone()}}}, "responses": {"201": ok_json(obj.clone()), "403": err.clone(), "422": err.clone(), "501": err.clone()}},
        "delete": {"operationId": "unsubscribePush", "tags": ["notifications"], "description": "Forget this browser ({ endpoint }).", "requestBody": {"required": true, "content": {"application/json": {"schema": obj.clone()}}}, "responses": {"200": ok_json(obj)}},
    }));
    paths.insert("/api/v1/files".into(), json!({
        "post": {"operationId": "uploadFile", "tags": ["files"],
            "description": "Upload a file as the raw request body. It stays pending, visible only to the uploader, until a record write sets a file field to its id. Server cap: KEELSON_MAX_UPLOAD_MB (default 10). Not available on the Cloudflare Worker yet (501 files_not_configured).",
            "parameters": [{"name": "X-Filename", "in": "header", "required": true, "description": "percent-encoded file name", "schema": {"type": "string"}}],
            "requestBody": {"required": true, "content": {"application/octet-stream": {"schema": {"type": "string", "format": "binary"}}}},
            "responses": {"201": ok_json(json!({"type": "object", "properties": {
                "id": {"type": "string"}, "name": {"type": "string"}, "mime": {"type": "string"}, "size": {"type": "integer"}, "sha256": {"type": "string"}}})),
                "413": err.clone(), "422": err.clone(), "501": err.clone()}},
    }));
    paths.insert("/api/v1/files/{id}".into(), json!({
        "parameters": [{"name": "id", "in": "path", "required": true, "schema": {"type": "string"}}],
        "get": {"operationId": "downloadFile", "tags": ["files"],
            "description": "Download as an attachment. 404 if the caller cannot read the record or field the file is attached to.",
            "responses": {"200": {"description": "File bytes", "content": {"application/octet-stream": {"schema": {"type": "string", "format": "binary"}}}}, "404": err.clone(), "501": err.clone()}},
    }));
    paths.insert("/api/v1/batch".into(), json!({
        "post": {"operationId": "batch", "tags": ["batch"],
            "description": "Several record writes in one all-or-nothing step, e.g. a quotation with its lines. Each operation runs as the caller with every check a single request has. A string that is exactly `$<ref>.<field>`, in a body value or as a whole path segment, takes that field from the result of the earlier operation named by `ref` (e.g. `$q.id`). A record's own invariants are checked at each operation that writes it; one that fails there is checked again at the end, on the records as the batch leaves them. The invariants of the parents of every part (`part_of`) written are checked at the end. Any failure undoes everything and answers with that operation's status and error, plus `operation` (its index). At most 200 operations. Not available on the Cloudflare Worker (501 batch_not_supported).",
            "requestBody": {"required": true, "content": {"application/json": {"schema": {"type": "object", "required": ["operations"], "properties": {
                "operations": {"type": "array", "maxItems": crate::parts::BATCH_MAX, "items": {"type": "object", "required": ["method", "path"], "properties": {
                    "method": {"type": "string", "enum": ["POST", "PATCH", "DELETE"]},
                    "path": {"type": "string", "description": "/api/v1/records/{Entity} for POST, /api/v1/records/{Entity}/{id} for PATCH and DELETE"},
                    "body": {"type": "object", "description": "field values, as for the single request"},
                    "ref": {"type": "string", "description": "a name later operations use to refer to this one's result: $<ref>.<field>"}}}}}}}}},
            "responses": {"200": ok_json(json!({"type": "object", "properties": {"results": {"type": "array", "items": {"type": "object", "properties": {
                "status": {"type": "integer"}, "body": {"type": "object"}}}}}})),
                "400": err.clone(), "403": err.clone(), "404": err.clone(), "409": err.clone(), "413": err.clone(), "422": err.clone(), "501": err.clone()}},
    }));
    json!({
        "openapi": "3.1.0",
        "info": {
            "title": contract["app"]["title"].as_str().unwrap_or("Keelson"),
            "version": format!("contract-v{}", version),
            "description": "Generated from the live Keelson contract. Call it from your server with `Authorization: Bearer <API key>`; browsers on other origins are refused.",
        },
        "servers": [{"url": base}],
        "security": [{"bearer": []}],
        "paths": paths,
        "components": {"schemas": schemas, "securitySchemes": {"bearer": {"type": "http", "scheme": "bearer"}}},
    })
}
