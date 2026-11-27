#!/usr/bin/env python3
"""End-to-end smoke test: starts a real server in a temp dir and drives the
REST API and the MCP endpoint. Usage: python3 scripts/smoke.py [path/to/keelson]"""
import json, os, subprocess, sys, tempfile, time, urllib.request, urllib.error

BIN = os.path.abspath(sys.argv[1] if len(sys.argv) > 1 else "target/debug/keelson")
PORT = int(os.environ.get("KEELSON_SMOKE_PORT", "8931"))
BASE = f"http://127.0.0.1:{PORT}"
d = tempfile.mkdtemp(prefix="keelson-smoke-")
CONTRACT, DB = os.path.join(d, "contract.yaml"), os.path.join(d, "keelson.db")
passed = 0

def check(name, cond, detail=""):
    global passed
    if not cond:
        print(f"FAIL {name} {detail}")
        srv.kill()
        sys.exit(1)
    passed += 1
    print(f"ok   {name}")

def http(method, path, body=None, key=None):
    h = {"Content-Type": "application/json"}
    if key:
        h["Authorization"] = "Bearer " + key
    req = urllib.request.Request(BASE + path, method=method, headers=h, data=json.dumps(body).encode() if body is not None else None)
    try:
        with urllib.request.urlopen(req, timeout=10) as r:
            raw = r.read()
            return r.status, (json.loads(raw) if raw and "json" in r.headers.get("Content-Type", "") else raw)
    except urllib.error.HTTPError as e:
        raw = e.read()
        return e.code, (json.loads(raw) if raw else None)

_id = 0
def mcp(method, params=None, key=None):
    global _id
    _id += 1
    return http("POST", "/mcp", {"jsonrpc": "2.0", "id": _id, "method": method, "params": params or {}}, key)

def tool(name, args=None, key=None):
    c, r = mcp("tools/call", {"name": name, "arguments": args or {}}, key)
    res = r["result"]
    text = res["content"][0]["text"]
    try:
        text = json.loads(text)
    except ValueError:
        pass
    return res["isError"], text

def cli(*args):
    return subprocess.run([BIN, *args], capture_output=True, text=True)

import atexit
atexit.register(lambda: srv.kill())
srv = subprocess.Popen([BIN, "serve", "--contract", CONTRACT, "--db", DB, "--port", str(PORT)], stdout=subprocess.DEVNULL)
for _ in range(50):
    try:
        urllib.request.urlopen(BASE + "/", timeout=1)
        break
    except Exception:
        time.sleep(0.1)

# --- setup mode: gallery, start from EMPTY workspace
c, r = http("GET", "/api/v1/meta"); check("setup mode", c == 200 and r.get("setup") is True)
c, r = http("GET", "/api/v1/templates"); check("templates listed", {t["id"] for t in r["items"]} >= {"crm", "empty"})
c, r = http("GET", "/assets/icon.png"); check("icon served", c == 200 and r[:4] == b"\x89PNG")
c, r = http("POST", "/api/v1/workspace", {"template": "empty"}); check("empty workspace created", c == 201)
c, r = http("POST", "/api/v1/workspace", {"template": "crm"}); check("workspace not overwritten", c == 409)

# --- MCP handshake
c, r = mcp("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "smoke", "version": "0"}})
check("mcp initialize", c == 200 and r["result"]["protocolVersion"] == "2025-06-18" and "tools" in r["result"]["capabilities"])
c, r = http("POST", "/mcp", {"jsonrpc": "2.0", "method": "notifications/initialized"}); check("mcp notification -> 202", c == 202)
c, r = mcp("tools/list"); names = {t["name"] for t in r["result"]["tools"]}
check("mcp tools", {"describe_app", "create_record", "propose_change", "explain_record"} <= names)

# --- build the app through MCP: propose -> human approves -> live, no restart
crm = cli("init", "--template", "crm", os.path.join(d, "tpl")); check("cli init", crm.returncode == 0)
crm_yaml = open(os.path.join(d, "tpl", "contract.yaml")).read()
err, r = tool("validate_change", {"contract": "entities: {A: {fields: {x: {type: nope_missing}}}}\n"})
check("unknown type refused", err and "unknown type" in json.dumps(r))
err2, r2 = tool("validate_change", {"contract": "entities: {A: {fields: {x: {type: ref, entity: Zed}}}}"})
check("invalid contract refused", err2 and "unknown entity" in json.dumps(r2))
err, r = tool("validate_change", {"contract": crm_yaml}); check("validate reports diff", not err and r["class"] == "additive" and len(r["changes"]) >= 4)
err, chg = tool("propose_change", {"contract": crm_yaml, "summary": "Start the CRM: companies, contacts, deals, tasks"})
check("propose via mcp", not err and chg["status"] == "proposed")
err, r = tool("create_record", {"entity": "Company", "data": {"name": "Acme"}}); check("not live before approval", err)
c, r = http("POST", f"/api/v1/changes/{chg['id']}/approve", {}); check("owner approves", c == 200 and r["status"] == "applied")
err, co = tool("create_record", {"entity": "Company", "data": {"name": "Acme Sdn Bhd"}}); check("live after approval, no restart", not err and co["id"])
check("contract file written", "Deal" in open(CONTRACT).read())

# --- engine rules identical through MCP
err, deal = tool("create_record", {"entity": "Deal", "data": {"title": "Server refresh", "company": co["id"], "amount": 60000, "probability": 40}})
check("computed field", not err and deal["weighted_amount"] == 24000 and deal["stage"] == "Lead")
err, r = tool("update_record", {"entity": "Deal", "id": deal["id"], "data": {"stage": "Won"}}); check("lifecycle enforced", err and r["code"] == "transition_not_allowed")
err, r = tool("update_record", {"entity": "Deal", "id": deal["id"], "data": {"stage": "Qualified"}}); check("valid transition", not err and r["stage"] == "Qualified")
err, r = tool("update_record", {"entity": "Deal", "id": deal["id"], "data": {"amount": -1}}); check("invariant enforced", err and r["code"] == "invariant_failed")
err, r = tool("list_records", {"entity": "Deal", "filter": {"stage": "Qualified"}}); check("list with filter", not err and r["total"] == 1)
err, r = tool("explain_record", {"entity": "Deal", "id": deal["id"]}); check("explain trace", not err and r["computed"]["weighted_amount"]["trace"])
err, r = tool("delete_record", {"entity": "Deal", "id": deal["id"], "confirm": False}); check("delete needs confirm", err)
c, r = http("PATCH", f"/api/v1/records/Deal/{deal['id']}", {"probability": 50, "version": 1}); check("stale version -> 409", c == 409)

# --- impact report + rollback: no data lost
smaller = crm_yaml.replace("      website: { type: text }\n", "")
check("fixture edited", smaller != crm_yaml)
http("PATCH", f"/api/v1/records/Company/{co['id']}", {"website": "https://acme.example"})
c, rep = http("POST", "/api/v1/changes/validate", {"contract": smaller})
check("breaking change + impact", rep["class"] == "breaking" and any("website" in i for i in rep["impact"]) and rep["data_loss"] is False)
c, chg2 = http("POST", "/api/v1/changes", {"contract": smaller, "summary": "Drop website"})
c, r = http("POST", f"/api/v1/changes/{chg2['id']}/approve", {}); check("apply breaking change", c == 200)
c, r = http("POST", "/api/v1/records/Company", {"name": "B", "website": "x"}); check("removed field rejected", c == 422)
c, r = http("PATCH", f"/api/v1/records/Company/{co['id']}", {"employees": 12}); check("hidden field not shown", c == 200 and "website" not in r)
c, vs = http("GET", "/api/v1/versions"); prev = vs["current"] - 1
c, r = http("POST", f"/api/v1/versions/{prev}/rollback", {}); check("rollback", c == 200)
c, r = http("GET", f"/api/v1/records/Company/{co['id']}"); check("data survived rollback", r.get("website") == "https://acme.example")

# --- keys and scopes
use_key = cli("key", "create", "--name", "sales-ai", "--scope", "use", "--db", DB).stdout.strip()
build_key = cli("key", "create", "--name", "builder-ai", "--scope", "build", "--db", DB).stdout.strip()
owner_key = cli("key", "create", "--name", "owner", "--scope", "owner", "--db", DB).stdout.strip()
check("keys created", all(k.startswith("kl_") for k in (use_key, build_key, owner_key)))
c, r = http("GET", "/api/v1/meta"); check("no key -> 401", c == 401)
c, r = mcp("tools/list"); check("mcp no key -> 401", c == 401)
c, r = http("GET", "/api/v1/meta", key="kl_wrong"); check("wrong key -> 401", c == 401)
c, r = http("GET", "/"); check("ui shell still loads", c == 200)
c, r = mcp("tools/list", key=use_key); names = {t["name"] for t in r["result"]["tools"]}
check("use scope hides build tools", "propose_change" not in names and "create_record" in names)
c, r = mcp("tools/call", {"name": "propose_change", "arguments": {"contract": smaller, "summary": "x"}}, key=use_key); check("use key cannot call build tool", "error" in r)
c, r = http("GET", "/api/v1/contract", key=use_key); check("use key cannot read contract", c == 403)
err, chg3 = tool("propose_change", {"contract": smaller, "summary": "AI proposes dropping website"}, key=build_key); check("build key proposes", not err)
c, r = http("POST", f"/api/v1/changes/{chg3['id']}/approve", {}, key=build_key); check("build key cannot approve", c == 403)
c, r = http("POST", f"/api/v1/changes/{chg3['id']}/reject", {"note": "no"}, key=owner_key); check("owner rejects", c == 200 and r["status"] == "rejected")
c, r = http("GET", "/api/v1/audit", key=owner_key)
check("audit has actor + surface", any(a["actor"] == "builder-ai" and a["surface"] == "mcp" for a in r["items"]))
check("key revoke", cli("key", "revoke", "sales-ai", "--db", DB).returncode == 0 and http("GET", "/api/v1/meta", key=use_key)[0] == 401)

# --- OAuth for MCP: dynamic registration + PKCE, no static key in the client
import base64, hashlib, urllib.parse
from http.client import HTTPConnection
def raw(method, path, body=None, headers=None):
    c = HTTPConnection("127.0.0.1", PORT, timeout=10)
    c.request(method, path, body=body, headers=headers or {})
    r = c.getresponse()
    return r.status, dict((k.lower(), v) for k, v in r.getheaders()), r.read().decode()
FORM = {"Content-Type": "application/x-www-form-urlencoded"}
st, h, _ = raw("POST", "/mcp", "{}", {"Content-Type": "application/json"})
check("401 points to oauth metadata", st == 401 and "resource_metadata=" in h.get("www-authenticate", ""))
c, prm = http("GET", "/.well-known/oauth-protected-resource"); check("protected resource metadata", prm["resource"].endswith("/mcp"))
c, asm = http("GET", "/.well-known/oauth-authorization-server"); check("authorization server metadata", "S256" in asm["code_challenge_methods_supported"] and asm["registration_endpoint"].endswith("/oauth/register"))
c, bad = http("POST", "/oauth/register", {"redirect_uris": ["http://evil.example/cb"]}); check("non-https redirect refused", c == 400)
CB = "https://claude.ai/api/mcp/auth_callback"
c, cl = http("POST", "/oauth/register", {"client_name": "Claude <test>", "redirect_uris": [CB]}); check("dynamic client registration", c == 201 and cl["client_id"])
verifier = "v" * 50
challenge = base64.urlsafe_b64encode(hashlib.sha256(verifier.encode()).digest()).rstrip(b"=").decode()
q = {"response_type": "code", "client_id": cl["client_id"], "redirect_uri": CB, "state": "st 1&x", "code_challenge": challenge, "code_challenge_method": "S256"}
st, h, page = raw("GET", "/oauth/authorize?" + urllib.parse.urlencode(q))
check("consent page", st == 200 and "Claude &lt;test&gt;" in page and "<test>" not in page and h.get("x-frame-options") == "DENY")
st, h, page = raw("GET", "/oauth/authorize?" + urllib.parse.urlencode({**q, "redirect_uri": "https://evil.example/cb"}))
check("unregistered redirect refused, no redirect", st == 400 and "location" not in h)
def authorize(key, scope, action="allow"):
    return raw("POST", "/oauth/authorize", urllib.parse.urlencode({**q, "key": key, "grant_scope": scope, "action": action}), FORM)
st, h, page = authorize("kl_wrong", "use"); check("wrong key on consent page", st == 400 and "not accepted" in page)
st, h, page = authorize(build_key, "use", "deny"); check("deny returns error to client", st == 302 and "error=access_denied" in h["location"])
oauth_person = cli("key", "create", "--name", "aisha", "--scope", "use", "--db", DB).stdout.strip()
st, h, page = authorize(oauth_person, "build"); check("cannot grant more than the key has", st == 400)
st, h, _ = authorize(oauth_person, "use"); loc = urllib.parse.urlparse(h.get("location", "")); got = urllib.parse.parse_qs(loc.query)
check("approve redirects with code + state", st == 302 and h["location"].startswith(CB) and got["state"] == ["st 1&x"])
def token(**kw):
    st, h, body = raw("POST", "/oauth/token", urllib.parse.urlencode(kw), FORM)
    return st, json.loads(body)
code = got["code"][0]
st, t = token(grant_type="authorization_code", code=code, client_id=cl["client_id"], redirect_uri=CB, code_verifier="w" * 50)
check("wrong PKCE verifier refused", st == 400 and t["error"] == "invalid_grant")
st, t = token(grant_type="authorization_code", code=code, client_id=cl["client_id"], redirect_uri=CB, code_verifier=verifier)
check("code is single use", st == 400)
st, h, _ = authorize(oauth_person, "use"); code = urllib.parse.parse_qs(urllib.parse.urlparse(h["location"]).query)["code"][0]
st, t = token(grant_type="authorization_code", code=code, client_id=cl["client_id"], redirect_uri=CB, code_verifier=verifier)
check("token exchange", st == 200 and t["access_token"].startswith("kat_") and t["refresh_token"] and t["scope"] == "use")
err, r = tool("list_records", {"entity": "Company"}, key=t["access_token"]); check("mcp works with oauth token", not err and r["total"] == 1)
c, r = mcp("tools/list", key=t["access_token"]); check("oauth token scope applies", "propose_change" not in {x["name"] for x in r["result"]["tools"]})
c, r = http("GET", "/api/v1/audit", key=owner_key); check("audit names the person behind the token", any(a["actor"] == "aisha" and a["surface"] == "oauth" for a in r["items"]))
st, t2 = token(grant_type="refresh_token", refresh_token=t["refresh_token"], client_id=cl["client_id"]); check("refresh", st == 200 and t2["access_token"] != t["access_token"])
st, t3 = token(grant_type="refresh_token", refresh_token=t["refresh_token"], client_id=cl["client_id"]); check("refresh token rotates", st == 400)
cli("key", "revoke", "aisha", "--db", DB)
check("revoking the key kills its tokens", mcp("tools/list", key=t2["access_token"])[0] == 401 and token(grant_type="refresh_token", refresh_token=t2["refresh_token"], client_id=cl["client_id"])[0] == 400)
st, h, _ = raw("POST", "/api/v1/records/Company", json.dumps({"name": "x"}), {"Content-Type": "application/json", "Authorization": "Bearer " + owner_key, "Origin": "https://evil.example"})
check("cross-site browser request refused", st == 403)

# --- stdio MCP against the same workspace
msgs = [{"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "s", "version": "0"}}},
        {"jsonrpc": "2.0", "method": "notifications/initialized"},
        {"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "list_records", "arguments": {"entity": "Company"}}}]
out = subprocess.run([BIN, "mcp", "--contract", CONTRACT, "--db", DB], input="\n".join(json.dumps(m) for m in msgs) + "\n", capture_output=True, text=True, timeout=20)
lines = [json.loads(l) for l in out.stdout.splitlines() if l.strip()]
check("stdio mcp", len(lines) == 2 and json.loads(lines[1]["result"]["content"][0]["text"])["total"] == 1, out.stderr)

srv.terminate()

# --- open mode never answers on a public hostname (e.g. a tunnel started before keys exist)
d2 = tempfile.mkdtemp(prefix="keelson-smoke-")
srv = subprocess.Popen([BIN, "serve", "--contract", os.path.join(d2, "c.yaml"), "--db", os.path.join(d2, "k.db"), "--port", str(PORT)], stdout=subprocess.DEVNULL)
for _ in range(50):
    try:
        urllib.request.urlopen(BASE + "/", timeout=1)
        break
    except Exception:
        time.sleep(0.1)
st, h, body = raw("GET", "/api/v1/meta", headers={"Host": "keelson.example.com"}); check("open mode refuses public hostname", st == 403 and "keys_required" in body)
st, h, body = raw("POST", "/mcp", "{}", {"Host": "keelson.example.com", "Content-Type": "application/json"}); check("open mode refuses public mcp", st == 403)
st, h, body = raw("GET", "/api/v1/meta"); check("open mode still works on localhost", st == 200)
srv.terminate()
print(f"\nall {passed} checks passed")
