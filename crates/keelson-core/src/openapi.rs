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
        // a connector entity: its `from:` fields are written by the connector alone
        for (k, f, fact) in crate::connectors::from_fields(def) {
            let connector = crate::connectors::from_connector(def, fact);
            input.remove(k);
            required.retain(|r| r.as_str() != Some(k.as_str()));
            let mut s = output.get(k).cloned().unwrap_or_else(|| field_schema(f));
            s["readOnly"] = json!(true);
            s["description"] = json!(format!("from the connector {} (fact `{}`); read-only", connector.unwrap_or("?"), fact));
            output.insert(k.clone(), s);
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
        let send = crate::connectors::sending::connector_of(def).is_some();
        let get_record = if send {
            json!({"allOf": [rec, {"type": "object", "properties": {"$sending": {"type": "object", "readOnly": true,
                "description": "Incident timing for a readable email whose latest send attempt is still queued during a stall",
                "properties": {"stalled_since": {"type": "integer", "description": "Unix milliseconds"}, "queued_at": {"type": "string", "format": "date-time"}}}}}]})
        } else { rec.clone() };
        let inp = json!({"content": {"application/json": {"schema": {"$ref": format!("#/components/schemas/{}Input", name)}}}});
        let ok = |schema: Value| json!({"description": "OK", "content": {"application/json": {"schema": schema}}});
        let id = json!([{"name": "id", "in": "path", "required": true, "schema": {"type": "string"}}]);
        // record names (labels.rs): `?labels=1` adds `_labels: { Entity: { id: name } }`
        let fields_param = json!({"name":"fields", "in":"query", "required":false, "description":"Comma-separated readable fields to return; id, version, created_at and updated_at are always included. Unknown, hidden or empty names are an error.", "schema":{"type":"string"}});
        let labels_param = json!({"name": "labels", "in": "query", "required": false, "description": "1: also return _labels, the names of these records and of the records their ref fields point at", "schema": {"type": "string", "enum": ["1"]}});
        let labels_map = json!({"type": "object", "description": "{ Entity: { id: name } }", "additionalProperties": {"type": "object", "additionalProperties": {"type": "string"}}});
        paths.insert(format!("/api/v1/records/{}", name), json!({
            "get": {"operationId": format!("list{}", name), "description": "Filter by field=value, inclusive field.from/field.to on date, datetime, number and money, or field.in=a,b on text, enum, ref, user and email (1 to 50 values). Plain dates on datetime fields cover the whole day in app.timezone; full datetimes normalize to UTC. Stored and computed fields are supported; total counts filtered records.", "tags": [name], "parameters": [labels_param.clone(), fields_param.clone()], "responses": {"200": ok(json!({"type": "object", "properties": {"items": {"type": "array", "items": rec}, "_labels": labels_map}}))}},
            "post": {"operationId": format!("create{}", name), "tags": [name], "requestBody": inp, "responses": {"201": ok(rec.clone()), "422": err}},
        }));
        paths.insert(format!("/api/v1/records/{}/{{id}}", name), json!({
            "parameters": id,
            "get": {"operationId": format!("get{}", name), "tags": [name], "parameters": [labels_param, fields_param], "description": "With labels=1 the record also has _labels: { Entity: { id: name } }.", "responses": {"200": ok(get_record), "404": err}},
            "patch": {"operationId": format!("update{}", name), "tags": [name], "description": "Partial update. Lifecycle transitions, guards and invariants are enforced.",
                "requestBody": inp, "responses": {"200": ok(rec.clone()), "404": err, "409": err, "422": err}},
            "delete": {"operationId": format!("delete{}", name), "tags": [name], "responses": {"200": {"description": "Deleted"}, "404": err}},
        }));
        if send {
            let strings = json!({"type": "array", "items": {"type": "string"}});
            paths.insert(format!("/api/v1/records/{}/{{id}}/email", name), json!({
                "parameters": id,
                "get": {"operationId": format!("preview{}Email", name), "tags": [name], "description": "Preview the email as the caller may read it, without queuing, sending or applying a test redirect.",
                    "responses": {"200": ok(json!({"type": "object", "properties": {
                        "from": {"type": "string"}, "from_name": {"type": ["string", "null"]},
                        "to": strings, "cc": strings, "subject": {"type": "string"}, "text": {"type": "string"}, "html": {"type": "string"},
                        "attachments": {"type": "array", "items": {"type": "object", "properties": {
                            "name": {"type": "string"}, "mime": {"type": "string"}, "size": {"type": "integer"}}}},
                        "reply": {"type": "boolean"}, "problems": strings, "stage": {"type": ["string", "null"]},
                        "error": {"type": ["string", "null"]}, "sent_at": {"type": ["string", "null"], "format": "date-time"}
                    }})), "404": err}
                }
            }));
        }
        // records of a connector entity are made and removed by the connector only
        if let Some(c) = crate::connectors::source_of(def) {
            let note = format!("Records come from the connector {}: they cannot be created or deleted here.", c);
            for p in [format!("/api/v1/records/{}", name), format!("/api/v1/records/{}/{{id}}", name)] {
                if let Some(o) = paths.get_mut(&p).and_then(|v| v.as_object_mut()) {
                    o.remove("post");
                    o.remove("delete");
                }
            }
            if let Some(s) = schemas.get_mut(name.as_str()) {
                let d = s["description"].as_str().unwrap_or("").to_string();
                s["description"] = json!(format!("{} {}", d, note).trim());
            }
        }
        paths.insert(format!("/api/v1/explain/{}/{{id}}", name), json!({
            "parameters": id,
            "get": {"operationId": format!("explain{}", name), "tags": [name], "description": "Computed values and invariants with their evaluation trace.", "responses": {"200": {"description": "OK"}}},
        }));
    }
    let obj = json!({"type": "object"});
    paths.insert("/api/v1/summarize".into(), json!({"post": {"operationId":"summarize", "tags":["views"], "description":"Ad-hoc summary of readable records (use scope). Prefer a named view. Never mix currencies; report _empty. Each row includes list_filter. The 20,000 record cap applies.", "requestBody":{"required":true,"content":{"application/json":{"schema":crate::views::summarize_schema()}}}, "responses":{"200":ok_json(obj.clone()),"400":err.clone(),"404":err.clone(),"422":err.clone()}}}));
    paths.insert("/api/v1/views".into(), json!({"get": {"operationId": "listViews", "tags": ["views"], "description": "Readable named summaries and calendars (use scope). Prefer a view when one fits; state its description/where and never add different currencies.", "responses": {"200": ok_json(json!({"type": "object", "properties": {"items": {"type": "array", "items": obj.clone()}}}))}}}));
    paths.insert("/api/v1/views/{name}".into(), json!({"get": {"operationId": "runView", "tags": ["views"], "description": "Run a named summary or calendar over readable records. Exact query filters must be declared by the view. Calendars take both from and to as inclusive YYYY-MM-DD dates and default to the current local month when omitted. For summaries, group.<entry> for every group_by entry returns up to 500 matching record ids; JSON scalar values preserve null, bool and number types. _empty counts records without a value. More than 20,000 source records is refused: narrow with from/to.", "parameters": [{"name": "name", "in": "path", "required": true, "schema": {"type": "string"}}, {"name": "from", "in": "query", "schema": {"type": "string"}}, {"name": "to", "in": "query", "schema": {"type": "string"}}], "responses": {"200": ok_json(obj.clone()), "400": err.clone(), "404": err.clone(), "422": err.clone()}}}));
    let rel_params = json!([{"name": "entity", "in": "path", "required": true, "schema": {"type": "string"}}, {"name": "id", "in": "path", "required": true, "schema": {"type": "string"}}]);
    paths.insert("/api/v1/records/{entity}/{id}/related".into(), json!({"get": {"operationId": "relatedSections", "tags": ["related"], "description": "The first rows of every related section of this record that the caller may see (the entity's `related`), each with name, title, kind, items and total. 404 when the caller may not read the record.", "parameters": rel_params, "responses": {"200": ok_json(json!({"type": "object", "properties": {"entity": {"type": "string"}, "id": {"type": "string"}, "sections": {"type": "array", "items": obj.clone()}}})), "404": err.clone()}}}));
    let mut one = rel_params.as_array().cloned().unwrap_or_default();
    one.push(json!({"name": "section", "in": "path", "required": true, "schema": {"type": "string"}}));
    one.push(json!({"name": "limit", "in": "query", "required": false, "description": "default 20, at most 100", "schema": {"type": "integer", "minimum": 1}}));
    one.push(json!({"name": "offset", "in": "query", "required": false, "description": "next_offset of the previous page", "schema": {"type": "integer", "minimum": 0}}));
    one.push(json!({"name": "cursor", "in": "query", "required": false, "description": "a timeline's next page: next_cursor of the previous page, as given", "schema": {"type": "string"}}));
    paths.insert("/api/v1/records/{entity}/{id}/related/{section}".into(), json!({"get": {"operationId": "relatedSection", "tags": ["related"], "description": "One page of a related section: items, total and next_offset (a list) or next_cursor (a timeline, newest first; total and left_out, records with no date, on the first page only) when more follow. 404 when the caller may not read the record or the section.", "parameters": one, "responses": {"200": ok_json(obj.clone()), "400": err.clone(), "404": err.clone(), "422": err.clone()}}}));
    paths.insert("/api/v1/records/{entity}/{id}/create_from".into(), json!({"get": {"operationId": "createFromButtons", "tags": ["related"], "description": "The entity's `create_from` buttons that the caller may use and that apply to this record now, each worked out: {name, title, entity, values, line?: {entity, link, values, copy}, batch: {operations}}. Nothing is saved: change the values if needed and send `batch` to POST /api/v1/batch (keep `$new.id` and `$new.<field>`). 404 when the caller may not read the record.", "parameters": rel_params.clone(), "responses": {"200": ok_json(obj.clone()), "404": err.clone(), "422": err.clone()}}}));
    let mut button = rel_params.as_array().cloned().unwrap_or_default();
    button.push(json!({"name": "name", "in": "path", "required": true, "schema": {"type": "string"}}));
    paths.insert("/api/v1/records/{entity}/{id}/create_from/{name}".into(), json!({"get": {"operationId": "createFromButton", "tags": ["related"], "description": "One `create_from` button worked out on this record (as in createFromButtons). 404 when the caller may not read the record or use the button; 409 not_available when its `when` does not hold now.", "parameters": button, "responses": {"200": ok_json(obj.clone()), "404": err.clone(), "409": err.clone(), "422": err.clone()}}}));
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
                    "subject": {"type": ["string", "null"], "description": "Visible email subject on sending entities"},
                    "state": {"type": "string"}, "waiting_since": {"type": "string"}, "summary": {"type": "object"},
                    "decisions": {"type": "array", "items": decision}}}},
                "count": {"type": "integer"}, "truncated": {"type": "boolean"}, "can_approve": {"type": "boolean"},
                "_labels": {"type": "object", "description": "{ Entity: { id: name } }"}}})), "400": err.clone(), "404": err.clone()}},
    }));
    let obj = json!({"type": "object"});
    // contract tests and the dry run (cases.rs, automations/run.rs)
    let body = |props: Value, req: &[&str]| json!({"required": true, "content": {"application/json": {"schema": {"type": "object", "properties": props, "required": req}}}});
    let name_param = json!([{"name": "name", "in": "path", "required": true, "schema": {"type": "string"}}]);
    let results = json!({"type": "object", "properties": {"passed": {"type": "integer"}, "failed": {"type": "integer"}, "results": {"type": "array", "items": {"type": "object", "properties": {
        "name": {"type": "string"}, "passed": {"type": "boolean"}, "failures": {"type": "array", "items": {"type": "string"}}, "refused": {"type": ["object", "null"]}, "runs": {"type": "array", "items": obj.clone()}}}}}});
    paths.insert("/api/v1/tests".into(), json!({"get": {"operationId": "listTests", "tags": ["tests"], "description": "The contract tests (cases) kept with the live contract. Build scope.", "responses": {"200": ok_json(json!({"type": "object", "properties": {"version": {"type": "integer"}, "items": {"type": "array", "items": obj.clone()}}})), "403": err.clone()}}}));
    paths.insert("/api/v1/tests/run".into(), json!({"post": {"operationId": "runTests", "tags": ["tests"], "description": "Runs contract tests, each in an empty scratch database: all kept ones, `names`, or one unsaved `case`; against the live contract or a proposed `contract` (YAML). Build scope.",
        "requestBody": {"required": false, "content": {"application/json": {"schema": {"type": "object", "properties": {"names": {"type": "array", "items": {"type": "string"}}, "case": obj.clone(), "contract": {"type": "string"}}}}}}, "responses": {"200": ok_json(results.clone()), "403": err.clone(), "422": err.clone()}}}));
    paths.insert("/api/v1/tests/{name}".into(), json!({
        "get": {"operationId": "getTest", "tags": ["tests"], "parameters": name_param.clone(), "responses": {"200": ok_json(obj.clone()), "404": err.clone()}},
        "put": {"operationId": "saveTest", "tags": ["tests"], "description": "Saves a case with the live contract (no new contract version). Owner scope.", "parameters": name_param.clone(), "requestBody": body(json!({"case": obj.clone()}), &["case"]), "responses": {"200": ok_json(obj.clone()), "403": err.clone(), "422": err.clone()}},
        "delete": {"operationId": "deleteTest", "tags": ["tests"], "description": "Owner scope.", "parameters": name_param.clone(), "responses": {"200": ok_json(obj.clone()), "404": err.clone()}},
    }));
    paths.insert("/api/v1/tests/{name}/run".into(), json!({"post": {"operationId": "runTest", "tags": ["tests"], "parameters": name_param.clone(), "responses": {"200": ok_json(results), "404": err.clone()}}}));
    paths.insert("/api/v1/automations/{name}/try".into(), json!({"post": {"operationId": "tryAutomation", "tags": ["tests"], "description": "Dry run of one automation on one existing record: a step-by-step trace, inside a transaction that is always rolled back; nothing is saved or sent. `contract` (YAML) tries a proposed contract. Owner scope (the trace quotes stored values).",
        "parameters": name_param.clone(), "requestBody": body(json!({"record": {"type": "string"}, "contract": {"type": "string"}}), &["record"]), "responses": {"200": ok_json(obj.clone()), "403": err.clone(), "404": err.clone(), "409": err.clone()}}}));
    paths.insert("/api/v1/automations/{name}/try/case".into(), json!({"post": {"operationId": "draftTestFromTrial", "tags": ["tests"], "description": "A draft case from a dry run on a real record, with names, addresses, phone numbers and ids made up. Not saved. Owner scope.",
        "parameters": name_param, "requestBody": body(json!({"record": {"type": "string"}}), &["record"]), "responses": {"200": ok_json(obj.clone()), "403": err.clone(), "404": err.clone()}}}));
    let since = json!({"name": "since", "in": "query", "schema": {"type": "string"}, "description": "Opaque cursor from the last live response."});
    paths.insert("/api/v1/live".into(), json!({
        "get": {"operationId": "checkLive", "tags": ["live"], "description": "Use scope. Distinct changed entity types the caller can read, their unread notifications, and the current contract and screen build. Pass the returned cursor to the next check. A missing or invalid cursor resets to the current log position.",
            "parameters": [since.clone()], "responses": {"200": ok_json(json!({"type": "object",
                "required": ["cursor", "reset", "types", "unread", "contract_version", "build"], "properties": {
                    "cursor": {"type": "string"}, "reset": {"type": "boolean"}, "types": {"type": "array", "items": {"type": "string"}},
                    "unread": {"type": "integer"}, "contract_version": {"type": "integer"}, "build": {"type": "string"}}})),
                "400": err.clone(), "401": err.clone()}}
    }));
    paths.insert("/api/v1/live/stream".into(), json!({
        "get": {"operationId": "streamLive", "tags": ["live"], "description": "Use scope. Native Server-Sent Events carrying the live check response. Use the JSON check if streaming is unavailable.",
            "parameters": [since, {"name": "Last-Event-ID", "in": "header", "schema": {"type": "string"}, "description": "Resume cursor. Takes precedence over since."}],
            "responses": {"200": {"description": "Live events and heartbeat comments", "content": {"text/event-stream": {"schema": {"type": "string"}}}},
                "400": err.clone(), "401": err.clone(), "429": err.clone(), "501": err.clone()}}
    }));
    paths.insert("/api/v1/notifications".into(), json!({
        "get": {"operationId": "listNotifications", "tags": ["notifications"], "description": "The caller's own notifications (from automations' notify actions), newest first, with the unread count, the count of read ones still listed and whether more follow. API keys receive an empty inbox. Cleared ones and read ones older than 30 days are left out (kept, not deleted). group=1 folds repeats of the same rule about the same record into one item with count and ids; limit and offset then count groups.",
            "parameters": [{"name": "unread", "in": "query", "required": false, "schema": {"type": "string", "enum": ["1"]}}, {"name": "read", "in": "query", "required": false, "schema": {"type": "string", "enum": ["1"]}}, {"name": "group", "in": "query", "required": false, "schema": {"type": "string", "enum": ["1"]}}, {"name": "limit", "in": "query", "required": false, "schema": {"type": "integer"}}, {"name": "offset", "in": "query", "required": false, "schema": {"type": "integer"}}],
            "responses": {"200": ok_json(json!({"type": "object", "properties": {"unread": {"type": "integer"}, "read": {"type": "integer"}, "more": {"type": "boolean"}, "items": {"type": "array", "items": {"type": "object", "properties": {
                "id": {"type": "string"}, "title": {"type": "string"}, "body": {"type": ["string", "null"]}, "url": {"type": ["string", "null"]}, "entity": {"type": ["string", "null"]}, "record_id": {"type": ["string", "null"]}, "created_at": {"type": "string"}, "read_at": {"type": ["string", "null"]}, "count": {"type": "integer"}, "ids": {"type": "array", "items": {"type": "string"}}}}}}}))}},
    }));
    paths.insert("/api/v1/notifications/{id}/read".into(), json!({"post": {"operationId": "readNotification", "tags": ["notifications"], "parameters": [{"name": "id", "in": "path", "required": true, "schema": {"type": "string"}}], "responses": {"200": ok_json(obj.clone()), "403": err.clone(), "404": err.clone()}}}));
    paths.insert("/api/v1/notifications/read-all".into(), json!({"post": {"operationId": "readAllNotifications", "tags": ["notifications"], "responses": {"200": ok_json(obj.clone()), "403": err.clone()}}}));
    paths.insert("/api/v1/notifications/{id}/clear".into(), json!({"post": {"operationId": "clearNotification", "tags": ["notifications"], "description": "Take one of the caller's notifications off their list (it is marked read too). Kept, not deleted.", "parameters": [{"name": "id", "in": "path", "required": true, "schema": {"type": "string"}}], "responses": {"200": ok_json(obj.clone()), "403": err.clone(), "404": err.clone()}}}));
    paths.insert("/api/v1/notifications/clear-read".into(), json!({"post": {"operationId": "clearReadNotifications", "tags": ["notifications"], "description": "Take every read notification off the caller's list. Kept, not deleted.", "responses": {"200": ok_json(obj.clone()), "403": err.clone()}}}));
    paths.insert("/api/v1/push/key".into(), json!({"get": {"operationId": "pushKey", "tags": ["notifications"], "description": "The server's VAPID public key (base64url) for PushManager.subscribe, or null when this server sends no pushes; and how many devices the caller has subscribed.", "responses": {"200": ok_json(obj.clone())}}}));
    paths.insert("/api/v1/push/test".into(), json!({"post": {"operationId": "sendTestNotification", "tags": ["notifications"], "description": "Send the signed-in person a fixed \"Test notification\" on every device where they turned notifications on (and to their list), to check that notifications arrive. At most one every 30 seconds; people only, not API keys. Returns { id, devices, if_not_shown }. Use the if_not_shown checklist if the test does not pop up.", "responses": {"200": ok_json(obj.clone()), "403": err.clone(), "409": err.clone(), "429": err.clone(), "501": err.clone()}}}));
    paths.insert("/api/v1/push/subscriptions".into(), json!({
        "post": {"operationId": "subscribePush", "tags": ["notifications"], "description": "Store this browser's PushSubscription ({ endpoint, keys: { p256dh, auth } }) for the signed-in person. The endpoint must be a browser push service.", "requestBody": {"required": true, "content": {"application/json": {"schema": obj.clone()}}}, "responses": {"201": ok_json(obj.clone()), "403": err.clone(), "422": err.clone(), "501": err.clone()}},
        "delete": {"operationId": "unsubscribePush", "tags": ["notifications"], "description": "Forget this browser ({ endpoint }).", "requestBody": {"required": true, "content": {"application/json": {"schema": obj.clone()}}}, "responses": {"200": ok_json(obj)}},
    }));
    // connectors: settings, status and sync of the entities an outside source fills (native server only)
    let ent_param = json!([{"name": "entity", "in": "path", "required": true, "schema": {"type": "string"}, "description": "An entity with a `source` or `send` connector"}]);
    let job_time = json!({"type": ["integer", "null"], "description": "Unix milliseconds"});
    let job_date = json!({"type": ["string", "null"], "format": "date-time"});
    let jobs = json!({"type": "object", "properties": {
        "state": {"enum": ["running", "stalled", "not_started"]}, "last_tick": job_time,
        "interval_seconds": {"type": "integer", "const": 30}, "stalled_since": job_time,
        "last_error": {"type": ["object", "null"], "properties": {"message": {"type": "string"}, "at": job_time}},
        "restarts": {"type": "integer"}, "disk_free_bytes": {"type": "integer"},
        "queue": {"type": "object", "properties": {"waiting": {"type": ["integer", "null"]}, "oldest_at": job_date}},
        "rows": {"type": "array", "items": {"type": "object", "properties": {
            "kind": {"enum": ["send", "sync"]}, "entity": {"type": "string"}, "last_run": job_date, "next_run": job_date,
            "status": {"enum": ["ok", "overdue", "stalled", "waiting"]}, "waiting": {"type": ["integer", "null"]}, "enabled": {"type": "boolean"}
        }}}
    }});
    paths.insert("/api/v1/connectors".into(), json!({
        "get": {"operationId": "connectorStatus", "tags": ["connectors"], "description": "Build or owner scope. For each connector entity: whether this server syncs it (and why not), whether it is on, its settings without secrets (client_secret_set says whether a secret is saved), the last run and its counts, totals, failed items (at most 20, with failed_count), the last error in plain words and the next run. Admins also receive `jobs`.",
            "responses": {"200": ok_json(json!({"type": "object", "properties": {"available": {"type": "boolean"}, "connectors": {"type": "array", "items": {"type": "object"}}, "jobs": jobs}})), "403": err.clone()}},
    }));
    paths.insert("/api/v1/connectors/jobs".into(), json!({
        "get": {"operationId": "backgroundJobs", "tags": ["connectors"], "description": "Admin with build scope or higher. Returns the jobs block from connector status.",
            "responses": {"200": ok_json(jobs), "403": err.clone()}},
    }));
    paths.insert("/api/v1/connectors/jobs/restart".into(), json!({
        "post": {"operationId": "restartBackgroundJobs", "tags": ["connectors"], "description": "Owner scope. Request a tick now or after the active tick. Replace an exited worker.",
            "responses": {"200": ok_json(json!({"type": "object", "properties": {"requested": {"type": "boolean"}, "respawned": {"type": "boolean"}}})), "403": err.clone(), "409": err.clone(), "503": err.clone()}},
    }));
    paths.insert("/api/v1/connectors/{entity}/sends".into(), json!({
        "get": {"operationId": "connectorSends", "tags": ["connectors"], "description": "List an entity's email send attempts newest first. Build scope or higher.",
            "parameters": [{"name": "entity", "in": "path", "required": true, "schema": {"type": "string"}},
                {"name": "limit", "in": "query", "schema": {"type": "integer", "default": 100, "maximum": 500}},
                {"name": "offset", "in": "query", "schema": {"type": "integer", "minimum": 0}}],
            "responses": {"200": ok_json(json!({"type": "object", "properties": {"items": {"type": "array", "items": {"type": "object", "properties": {
                "id": {"type": "string"}, "when": {"type": "string", "format": "date-time"}, "record": {"type": "string"}, "label": {"type": ["string", "null"]}, "mailbox": {"type": ["string", "null"]},
                "recipients": {"type": ["object", "null"], "properties": {"to": {"type": "array", "items": {"type": "string"}}, "cc": {"type": "array", "items": {"type": "string"}}}},
                "state": {"enum": ["queued", "sending", "sent", "failed", "unknown"]}, "error": {"type": ["string", "null"]}, "provider_code": {"type": ["string", "null"]}}}},
                "next_offset": {"type": ["integer", "null"]}}})), "400": err.clone(), "403": err.clone(), "404": err.clone(), "422": err.clone()}}
    }));
    paths.insert("/api/v1/connectors/{entity}/settings".into(), json!({
        "parameters": ent_param.clone(),
        "put": {"operationId": "connectorSettings", "tags": ["connectors"], "description": "Owner scope. Change the private settings: tenant_id, client_id, client_secret, mailbox, start_date (YYYY-MM-DD, or null), interval_minutes (at least 1, default 2), enabled, and send_from (allowed sender addresses). Fields left out keep their value; a client_secret left out or empty keeps the saved one. Returns the entity's status.",
            "requestBody": {"required": true, "content": {"application/json": {"schema": {"type": "object", "properties": {
                "tenant_id": {"type": "string"}, "client_id": {"type": "string"}, "client_secret": {"type": "string", "writeOnly": true}, "mailbox": {"type": "string"},
                "send_from": {"type": "array", "items": {"type": "string", "format": "email"}}, "start_date": {"type": ["string", "null"]}, "interval_minutes": {"type": "integer", "minimum": 1}, "enabled": {"type": "boolean"}}}}}},
            "responses": {"200": ok_json(json!({"type": "object"})), "400": err.clone(), "403": err.clone(), "404": err.clone()}},
    }));
    paths.insert("/api/v1/connectors/{entity}/connect".into(), json!({
        "parameters": ent_param.clone(),
        "post": {"operationId": "connectorConnect", "tags": ["connectors"], "description": "Owner scope. Start signing in with Microsoft (device code): returns {state: waiting, user_code, verification_uri, expires_at, interval}. A person opens verification_uri, types user_code and signs in; the server polls Microsoft until then. Body {admin: true} asks for the group permissions (an administrator's sign-in). One sign-in at a time: while one waits, the same code is returned.",
            "requestBody": {"required": false, "content": {"application/json": {"schema": {"type": "object", "properties": {"admin": {"type": "boolean"}}}}}},
            "responses": {"200": ok_json(json!({"type": "object"})), "403": err.clone(), "409": err.clone()}},
        "get": {"operationId": "connectorConnectState", "tags": ["connectors"], "description": "Owner scope. The sign-in's state: not_connected, waiting (with the code), connected (account {name, address}), needs_admin (a group mailbox needs an administrator's sign-in), failed (message).",
            "responses": {"200": ok_json(json!({"type": "object"})), "403": err.clone()}},
    }));
    paths.insert("/api/v1/connectors/{entity}/disconnect".into(), json!({
        "parameters": ent_param.clone(),
        "post": {"operationId": "connectorDisconnect", "tags": ["connectors"], "description": "Owner scope. Forget the saved sign-in (the refresh token). Records are kept; syncing stops until someone signs in again.",
            "responses": {"200": ok_json(json!({"type": "object"})), "403": err.clone()}},
    }));
    paths.insert("/api/v1/connectors/{entity}/mailboxes".into(), json!({
        "parameters": [ent_param[0].clone(), {"name": "verify", "in": "query", "required": false, "schema": {"type": "string"}, "description": "An address to check now: readable, and its kind"}],
        "get": {"operationId": "connectorMailboxes", "tags": ["connectors"], "description": "Owner scope. The mailboxes the signed-in account can choose: its own, the Microsoft 365 groups it belongs to (a group needs an administrator's sign-in), and a note that shared mailboxes must be typed. With verify=<address>: that address's kind (user or group) or why it cannot be read. Save the chosen list with PUT .../settings {mailboxes: [{address}]}.",
            "responses": {"200": ok_json(json!({"type": "object"})), "403": err.clone(), "409": err.clone(), "422": err.clone()}},
    }));
    for (action, desc) in [("check", "Owner scope. Check the saved settings: sign in, then read one message. ok and a message in plain words saying which step failed."), ("sync", "Owner scope. Start a sync now, in the background. 409 while one is running, or when the connector is off or not set up.")] {
        paths.insert(format!("/api/v1/connectors/{{entity}}/{}", action), json!({
            "parameters": ent_param.clone(),
            "post": {"operationId": format!("connector{}", if action == "check" { "Check" } else { "Sync" }), "tags": ["connectors"], "description": desc,
                "responses": {"200": ok_json(json!({"type": "object"})), "403": err.clone(), "404": err.clone(), "409": err.clone()}},
        }));
    }
    paths.insert("/api/v1/connectors/{entity}/reread".into(), json!({
        "parameters": ent_param.clone(),
        "post": {"operationId": "connectorReread", "tags": ["connectors"], "description": "Owner scope. Read again: marks the entity's items (neither failed nor removed; with since, those first seen on or after that date) to be read again from the source by the next syncs, at most 100 per run. Not failures: never counted as failed and no alert. Returns {entity, marked, rereading}; the status shows rereading until done.",
            "requestBody": {"required": false, "content": {"application/json": {"schema": {"type": "object", "properties": {"since": {"type": "string", "description": "YYYY-MM-DD"}}}}}},
            "responses": {"200": ok_json(json!({"type": "object", "properties": {"entity": {"type": "string"}, "marked": {"type": "integer"}, "rereading": {"type": "integer"}}})), "400": err.clone(), "403": err.clone(), "404": err.clone(), "409": err.clone()}},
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
