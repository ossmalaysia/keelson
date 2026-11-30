#!/usr/bin/env python3
"""End-to-end test of a running Keelson that can only be reached over HTTP
(the Cloudflare Worker build under `wrangler dev`, or any fresh deployment).
Usage: python3 scripts/worker-smoke.py http://127.0.0.1:8787 <SETUP-CODE>
The workspace must be new: no admin account and no contract yet."""
import base64, hashlib, json, os, sys, time, urllib.parse
from http.client import HTTPConnection, HTTPSConnection

BASE = sys.argv[1].rstrip("/")
SETUP_CODE = sys.argv[2]
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
u = urllib.parse.urlparse(BASE)
passed = 0
cookie = None

def check(name, cond, detail=""):
    global passed
    if not cond:
        print(f"FAIL {name} {detail}")
        sys.exit(1)
    passed += 1
    print(f"ok   {name}")

def raw(method, path, body=None, headers=None):
    c = (HTTPSConnection if u.scheme == "https" else HTTPConnection)(u.netloc, timeout=60)
    c.request(method, path, body=body, headers=headers or {})
    r = c.getresponse()
    return r.status, dict((k.lower(), v) for k, v in r.getheaders()), r.read().decode("latin-1")

def http(method, path, body=None, key=None, anon=False, session=None):
    h = {"Content-Type": "application/json"}
    if key:
        h["Authorization"] = "Bearer " + key
    elif not anon and (session or cookie):
        h["Cookie"] = session or cookie
    st, hd, text = raw(method, path, json.dumps(body) if body is not None else None, h)
    return st, (json.loads(text) if text and "json" in hd.get("content-type", "") else text)

def login(name, pw):
    st, hd, text = raw("POST", "/api/v1/auth/login", json.dumps({"name": name, "password": pw}), {"Content-Type": "application/json"})
    assert st == 200, text
    return hd["set-cookie"].split(";")[0]

def tool(name, args=None, **kw):
    c, r = http("POST", "/mcp", {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args or {}}}, **kw)
    res = r["result"]; text = res["content"][0]["text"]
    try:
        text = json.loads(text)
    except ValueError:
        pass
    return res["isError"], text

J = {"Content-Type": "application/json"}
c, r = http("GET", "/healthz", anon=True); check("health", c == 200 and r["ok"] is True)
c, r = http("GET", "/api/v1/auth/state", anon=True); check("new workspace: unclaimed, setup code needed", r["claimed"] is False and r["setup_code_required"] is True)
c, r = http("GET", "/api/v1/meta", anon=True); check("nothing readable before sign-in", c == 401)
c, r = http("POST", "/api/v1/auth/setup", {"name": "jazz", "password": "correct horse battery"}, anon=True); check("admin cannot be created without the setup code", c == 403)
t0 = time.time()
st, hd, text = raw("POST", "/api/v1/auth/setup", json.dumps({"name": "jazz", "password": "correct horse battery", "setup_code": SETUP_CODE}), J)
check(f"first admin created with the setup code ({time.time() - t0:.1f}s incl. password hashing)", st == 201 and "HttpOnly" in hd.get("set-cookie", ""), text)
cookie = hd["set-cookie"].split(";")[0]
c, r = http("GET", "/assets/icon.png", anon=True); check("portal assets served", c == 200)
c, r = http("GET", "/api/v1/templates"); check("templates listed", {t["id"] for t in r["items"]} >= {"crm", "empty"})
c, r = http("POST", "/api/v1/workspace", {"template": "crm"}); check("workspace created from the CRM template", c == 201, str(r)[:200])
c, r = http("POST", "/api/v1/workspace", {"template": "empty"}); check("workspace not overwritten", c == 409)

# records and rules
c, co = http("POST", "/api/v1/records/Company", {"name": "Acme Sdn Bhd"}); check("create a record", c == 201 and co["id"], str(co))
c, deal = http("POST", "/api/v1/records/Deal", {"title": "Server refresh", "company": co["id"], "amount": 60000, "probability": 40})
check("computed field, default, ISO timestamp", c == 201 and deal["weighted_amount"] == 24000 and deal["stage"] == "Lead" and deal["created_at"].endswith("Z"), str(deal))
D = f"/api/v1/records/Deal/{deal['id']}"
c, r = http("PATCH", D, {"stage": "Won"}); check("lifecycle enforced", c == 422 and r["error"]["code"] == "transition_not_allowed")
c, r = http("PATCH", D, {"stage": "Lost"}); check("guard refuses with its message", c == 422 and r["error"]["message"] == "Give a lost reason before marking a deal Lost")
c, r = http("PATCH", D, {"amount": -1}); check("invariant enforced", c == 422 and r["error"]["code"] == "invariant_failed")
c, r = http("PATCH", D, {"stage": "Qualified", "version": 1}); check("valid change with version check", c == 200 and r["version"] == 2)
c, r = http("PATCH", D, {"probability": 50, "version": 1}); check("stale version refused", c == 409)
c, r = http("POST", "/api/v1/records/Deal", {"title": "x", "company": "nope", "amount": 1}); check("reference must exist", c == 422 and r["error"]["code"] == "invalid_reference")
c, r = http("GET", "/api/v1/records/Deal?stage=Qualified"); check("list filter", c == 200 and len(r["items"]) == 1)
c, r = http("DELETE", f"/api/v1/records/Company/{co['id']}"); check("a record others refer to cannot be deleted", c == 409)
c, r = http("GET", f"/api/v1/explain/Deal/{deal['id']}"); check("explain trace", r["computed"]["weighted_amount"]["trace"])

# MCP
c, r = http("POST", "/mcp", {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "0"}}})
check("mcp initialize", c == 200 and r["result"]["protocolVersion"] == "2025-06-18")
err, r = tool("list_records", {"entity": "Deal"}); check("mcp tool reads records", not err and r["total"] == 1)
err, r = tool("update_record", {"entity": "Deal", "id": deal["id"], "data": {"stage": "Won"}}); check("same rules through MCP", err and r["code"] == "transition_not_allowed")

# change flow: totals, locking, roles
c, live = http("GET", "/api/v1/contract"); base_yaml = live["contract"]
NEW = "roles:\n  sales: { title: Sales }\n  manager: { title: Sales manager, inherits: [sales] }\n" + base_yaml
NEW = NEW.replace("      lost_reason: { type: text, label: Lost reason }\n", "      lost_reason: { type: text, label: Lost reason }\n      owner: { type: user, default: current_user }\n      cost: { type: money, read: [manager], write: [manager] }\n", 1)
NEW = NEW.replace("    computed:\n      weighted_amount:", "    access:\n      - { roles: [sales], allow: [read, create, update], where: \"owner == user.name\" }\n      - { roles: [manager], allow: [all] }\n    computed:\n      quote_total: { type: money, rollup: { entity: Quote, via: deal, op: sum, field: amount } }\n      margin: { type: money, expr: \"amount - cost\" }\n      weighted_amount:", 1)
NEW += """  Quote:
    fields:
      number: { type: text, required: true, unique: true, label: "Quote number" }
      deal: { type: ref, entity: Deal, required: true }
      amount: { type: money, required: true }
      status: { type: enum, values: [Draft, Accepted], default: Draft }
      pdf: { type: file, label: Quote PDF, accept: [pdf] }
    lifecycle:
      field: status
      initial: Draft
      states: [Draft, Accepted]
      terminal: [Accepted]
      lock_terminal: true
      transitions:
        - { name: accept, from: [Draft], to: Accepted }
"""
check("fixture edited", "owner: { type: user" in NEW and "quote_total" in NEW)
c, r = http("POST", "/api/v1/changes/validate", {"contract": NEW.replace("roles: [manager], allow", "roles: [boss], allow")}); check("invalid contract refused", c == 422)
c, rep = http("POST", "/api/v1/changes/validate", {"contract": NEW}); check("impact report", c == 200 and any("becomes restricted" in i for i in rep["impact"]), str(rep)[:300])
c, chg = http("POST", "/api/v1/changes", {"contract": NEW, "summary": "Roles, quotes and totals"}); check("change proposed", c == 201 and chg["status"] == "proposed", str(chg)[:200])
c, r = http("POST", "/api/v1/records/Quote", {"number": "Q-1", "deal": deal["id"], "amount": 100}); check("not live before approval", c == 404)
c, r = http("POST", f"/api/v1/changes/{chg['id']}/approve", {}); check("approved: live with no restart", c == 200 and r["status"] == "applied", str(r)[:200])
c, q = http("POST", "/api/v1/records/Quote", {"number": "Q-1", "deal": deal["id"], "amount": 1500}); check("new entity usable", c == 201, str(q))
c, r = http("POST", "/api/v1/records/Quote", {"number": "Q-1", "deal": deal["id"], "amount": 5}); check("unique field, using its label", c == 422 and "Quote number" in r["error"]["message"])
http("POST", "/api/v1/records/Quote", {"number": "Q-2", "deal": deal["id"], "amount": 500})
c, r = http("GET", D); check("total across child records", r["quote_total"] == 2000, str(r))
c, r = http("PATCH", f"/api/v1/records/Quote/{q['id']}", {"status": "Accepted"}); check("accept quote", c == 200)
c, r = http("PATCH", f"/api/v1/records/Quote/{q['id']}", {"amount": 1}); check("final record is locked", c == 409 and r["error"]["code"] == "record_locked")

def person(name, roles):
    c, r = http("POST", "/api/v1/users", {"name": name, "password": name + " long password", "role": "use"}); assert c == 201, r
    c, r = http("POST", f"/api/v1/users/{name}/roles", {"roles": roles}); assert c == 200, r
    return login(name, name + " long password")
sam, mei = person("sam", ["sales"]), person("mei", ["manager"])
c, mine = http("POST", "/api/v1/records/Deal", {"title": "Sam deal", "company": co["id"], "amount": 1000}, session=sam); check("owner filled in", c == 201 and mine["owner"] == "sam", str(mine))
c, r = http("GET", "/api/v1/records/Deal", session=sam); check("sales sees only own records", [x["title"] for x in r["items"]] == ["Sam deal"])
c, r = http("GET", D, session=sam); check("another person's record looks absent", c == 404)
c, r = http("PATCH", f"/api/v1/records/Deal/{mine['id']}", {"cost": 400}, session=sam); check("reserved field cannot be set", c == 403)
c, r = http("PATCH", f"/api/v1/records/Deal/{mine['id']}", {"cost": 400}, session=mei); check("manager sets it and sees the margin", c == 200 and r["margin"] == 600)
c, r = http("GET", f"/api/v1/records/Deal/{mine['id']}", session=sam); check("hidden field and derived value withheld", "cost" not in r and "margin" not in r)
c, r = http("GET", "/api/v1/access"); check("who-can-do-what summary", r["roles"]["sales"]["entities"]["Deal"]["delete"] == "no")

# attachments, stored in the R2 bucket bound as FILES (set KEELSON_SMOKE_FILES=0 for a Worker without one)
def upload(name, data, mime="application/pdf", session=None):
    st, hd, text = raw("POST", "/api/v1/files", data, {"X-Filename": urllib.parse.quote(name), "Content-Type": mime, "Cookie": session or cookie})
    return st, (json.loads(text) if "json" in hd.get("content-type", "") else text)
FILES = os.environ.get("KEELSON_SMOKE_FILES", "1") != "0"
if FILES:
    PDF = b"%PDF-1.4 keelson worker test \x00\xff\x10 end"
    c, f = upload("sebut harga.pdf", PDF); check("upload stored in R2", c == 201 and f["size"] == len(PDF), str(f))
    c, q3 = http("POST", "/api/v1/records/Quote", {"number": "Q-3", "deal": deal["id"], "amount": 10, "pdf": f["id"]})
    check("file attached to a record", c == 201 and q3["pdf"]["name"] == "sebut harga.pdf", str(q3))
    st, hd, body = raw("GET", "/api/v1/files/" + f["id"], None, {"Cookie": cookie})
    check("download returns the same bytes from R2", st == 200 and body.encode("latin-1") == PDF and hd.get("content-disposition", "").startswith("attachment"), str(hd))
    c, other = upload("other.pdf", b"%PDF other")
    st, _, _ = raw("GET", "/api/v1/files/" + other["id"], None, {"Cookie": mei}); check("someone else's pending upload looks absent", st == 404)
    c, r = http("PATCH", f"/api/v1/records/Quote/{q3['id']}", {"pdf": other["id"]}, session=mei); check("and cannot be attached by them", c == 422 and r["error"]["code"] == "invalid_file", str(r))
    c, exe = upload("tool.exe", b"MZ", "application/octet-stream")
    c, r = http("PATCH", f"/api/v1/records/Quote/{q3['id']}", {"pdf": exe["id"]}); check("wrong file type refused", c == 422 and r["error"]["code"] == "file_type_not_allowed")
    c, r = http("PATCH", f"/api/v1/records/Quote/{q3['id']}", {"pdf": other["id"]}); check("file replaced", c == 200 and r["pdf"]["id"] == other["id"])
    st, _, _ = raw("GET", "/api/v1/files/" + f["id"], None, {"Cookie": cookie}); check("the replaced file is gone", st == 404)
    st, _, text = raw("POST", "/api/v1/files", b"%PDF" + b"0" * (1024 * 1024 + 512 * 1024), {"X-Filename": "big.pdf", "Content-Type": "application/pdf", "Cookie": cookie})
    check("upload over KEELSON_MAX_UPLOAD_MB refused", st == 413, text[:200])

# API key
c, k = http("POST", "/api/v1/keys", {"name": "builder-ai", "scope": "build"}); key = k["key"]
c, r = http("POST", f"/api/v1/changes/{chg['id']}/approve", {}, key=key); check("a build key can never approve", c == 403)
c, r = http("GET", "/api/v1/meta", key="kl_wrong"); check("wrong key refused", c == 401)

# OAuth for MCP clients
FORM = {"Content-Type": "application/x-www-form-urlencoded"}
st, h, _ = raw("POST", "/mcp", "{}", J); check("401 points to OAuth metadata", st == 401 and "resource_metadata=" in h.get("www-authenticate", ""))
c, asm = http("GET", "/.well-known/oauth-authorization-server", anon=True); check("OAuth metadata", "S256" in asm["code_challenge_methods_supported"])
CB = "https://claude.ai/api/mcp/auth_callback"
c, cl = http("POST", "/oauth/register", {"client_name": "Claude", "redirect_uris": [CB]}, anon=True); check("dynamic client registration", c == 201)
verifier = "v" * 50
challenge = base64.urlsafe_b64encode(hashlib.sha256(verifier.encode()).digest()).rstrip(b"=").decode()
q = {"response_type": "code", "client_id": cl["client_id"], "redirect_uri": CB, "state": "s1", "code_challenge": challenge, "code_challenge_method": "S256"}
st, h, page = raw("GET", "/oauth/authorize?" + urllib.parse.urlencode(q)); check("sign-in page", st == 200 and 'name="password"' in page)
# a browser submitting this page's form sends `Origin: null` under `Referrer-Policy: no-referrer`
policy = h.get("referrer-policy", "")
OWN_FORM = {**FORM, "Origin": "null" if policy == "no-referrer" else f"{u.scheme}://{u.netloc}", "Sec-Fetch-Site": "same-origin"}
st, h, page = raw("POST", "/oauth/authorize", urllib.parse.urlencode({**q, "username": "sam", "password": "sam long password", "grant_scope": "use", "action": "allow"}), OWN_FORM)
check("sign-in redirects back with a code", st == 302 and h["location"].startswith(CB), page[:200])
code = urllib.parse.parse_qs(urllib.parse.urlparse(h["location"]).query)["code"][0]
st, h, body = raw("POST", "/oauth/token", urllib.parse.urlencode({"grant_type": "authorization_code", "code": code, "client_id": cl["client_id"], "redirect_uri": CB, "code_verifier": verifier}), FORM)
tok = json.loads(body); check("token exchange with PKCE", st == 200 and tok["access_token"].startswith("kat_"), body[:200])
err, r = tool("list_records", {"entity": "Deal"}, key=tok["access_token"]); check("AI client sees exactly what its person sees", not err and r["total"] == 1)

# versions, rollback, audit
c, vs = http("GET", "/api/v1/versions"); check("contract versions kept", vs["current"] == 2)
c, r = http("POST", "/api/v1/versions/1/rollback", {}); check("rollback", c == 200)
c, r = http("GET", "/api/v1/meta"); check("rolled back contract is live", "Quote" not in r["entities"])
c, r = http("POST", "/api/v1/versions/2/rollback", {}); c, r = http("GET", "/api/v1/records/Quote"); check("data survived the rollback and return", c == 200 and len(r["items"]) == (3 if FILES else 2))
c, r = http("GET", "/api/v1/audit"); acts = [(a["actor"], a["surface"]) for a in r["items"]]
check("audit names the person and the surface", ("sam", "mcp") in acts or ("sam", "ui") in acts and ("jazz", "ui") in acts)
check("audit is newest first", r["items"][0]["at"] >= r["items"][-1]["at"])
print(f"\nall {passed} checks passed against {BASE}")
