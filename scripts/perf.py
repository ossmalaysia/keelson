#!/usr/bin/env python3
"""Keelson API baseline: latency percentiles and throughput per endpoint.
Usage: perf.py <base url> <api key>

Run it against a NEW workspace on the CRM template (it adds 200 companies
and 10,000 deals), never against a server with real data. It seeds through
the API, then runs each scenario at 1 and 10 concurrent clients, first with
1,000 deals and then with 10,000. Standard library only; keep-alive
connections. See docs/performance.md for the recorded baseline and how to
reproduce it."""
import json, random, sys, threading, time, urllib.parse
from http.client import HTTPConnection

BASE, KEY = sys.argv[1].rstrip("/"), sys.argv[2]
U = urllib.parse.urlparse(BASE)
H = {"Authorization": "Bearer " + KEY, "Content-Type": "application/json"}


class Client:
    def __init__(self):
        self.c = HTTPConnection(U.hostname, U.port, timeout=60)
        self.reconnects = 0
        self.last_reconnected = False

    def req(self, method, path, body=None):
        self.last_reconnected = False
        for attempt in range(2):
            try:
                self.c.request(method, path, json.dumps(body) if body is not None else None, H)
                r = self.c.getresponse()
                data = r.read()
                return r.status, data
            except (ConnectionError, OSError):
                # the server dropped the kept-alive connection: count it, open a new one, send again
                self.c.close()
                self.c = HTTPConnection(U.hostname, U.port, timeout=60)
                self.reconnects += 1
                self.last_reconnected = True
        raise RuntimeError("connection failed")


def seed(n_companies, n_deals, start=0):
    c = Client()
    t0 = time.perf_counter()
    cos = []
    for i in range(n_companies):
        st, d = c.req("POST", "/api/v1/records/Company", {"name": f"Company {start + i:05d} Sdn Bhd", "industry": random.choice(["Retail", "Services", "Technology", "Manufacturing"]), "employees": random.randint(5, 500)})
        assert st == 201, d
        cos.append(json.loads(d)["id"])
    deals = []
    for i in range(n_deals):
        st, d = c.req("POST", "/api/v1/records/Deal", {"title": f"Deal {start + i:06d} {random.choice(['ERP', 'POS', 'Cloud', 'WMS', 'CRM'])}", "company": random.choice(cos), "amount": random.randint(1, 500) * 1000, "probability": random.choice([10, 25, 40, 60, 80])})
        assert st == 201, d
        deals.append(json.loads(d)["id"])
    secs = time.perf_counter() - t0
    return cos, deals, (n_companies + n_deals) / secs


def run(name, conc, total, make):
    """make(i) -> (method, path, body). Returns stats dict."""
    lat, errs, lock = [], [0], threading.Lock()
    reconnects, slow = [0], []
    per = total // conc

    def worker(w):
        c, mine = Client(), []
        for i in range(per):
            m, p, b = make(w * per + i)
            t = time.perf_counter()
            st, _ = c.req(m, p, b)
            ms = (time.perf_counter() - t) * 1000
            mine.append(ms)
            if ms > 2000:
                with lock:
                    slow.append({"ms": round(ms), "client": w, "request": i, "reconnected": c.last_reconnected})
            if st >= 400:
                with lock:
                    errs[0] += 1
        with lock:
            lat.extend(mine)
            reconnects[0] += c.reconnects

    ths = [threading.Thread(target=worker, args=(w,)) for w in range(conc)]
    t0 = time.perf_counter()
    for t in ths:
        t.start()
    for t in ths:
        t.join()
    wall = time.perf_counter() - t0
    lat.sort()
    q = lambda p: lat[min(len(lat) - 1, int(len(lat) * p))]
    return {"scenario": name, "conc": conc, "n": len(lat), "rps": round(len(lat) / wall), "p50": round(q(.50), 2), "p95": round(q(.95), 2), "p99": round(q(.99), 2), "max": round(lat[-1], 2), "errors": errs[0], "reconnects": reconnects[0], "over_2s": slow}


def suite(label, deals, results):
    pick = lambda i: random.choice(deals)
    big = len(deals) >= 5000
    scen = [
        ("health check", 3000, lambda i: ("GET", "/healthz", None)),
        ("get one deal", 2000, lambda i: ("GET", f"/api/v1/records/Deal/{pick(i)}", None)),
        ("list 50 deals", 200 if big else 600, lambda i: ("GET", "/api/v1/records/Deal?limit=50", None)),
        ("list sorted by amount", 200 if big else 600, lambda i: ("GET", "/api/v1/records/Deal?sort=-amount&limit=50", None)),
        ("search 'erp'", 200 if big else 600, lambda i: ("GET", "/api/v1/records/Deal?q=erp&limit=50", None)),
        ("filter stage=Lead (indexed)", 200 if big else 600, lambda i: ("GET", "/api/v1/records/Deal?stage=Lead&limit=50", None)),
        ("update a deal", 1000, lambda i: ("PATCH", f"/api/v1/records/Deal/{pick(i)}", {"probability": random.choice([10, 25, 40, 60, 80])})),
        ("create a deal", 1000, lambda i: ("POST", "/api/v1/records/Deal", {"title": f"Load {label} {i}", "company": COS[0], "amount": 1000, "probability": 10})),
    ]
    for name, total, make in scen:
        for conc in (1, 10):
            r = run(name, conc, max(total, conc), make)
            r["data"] = label
            results.append(r)
            print(f"{label:>12} | {name:<28} | c={conc:<2} | {r['rps']:>6} req/s | p50 {r['p50']:>8} ms | p95 {r['p95']:>8} ms | p99 {r['p99']:>8} ms | max {r['max']:>8} ms | err {r['errors']} | reconnects {r['reconnects']}", flush=True)
            for s in r["over_2s"]:
                print(f"{'':>12}   slow: {s['ms']} ms (client {s['client']}, request {s['request']}, reconnected {s['reconnected']})", flush=True)


if __name__ == "__main__":
    random.seed(7)
    results = []
    COS, deals, wps = seed(200, 1000)
    print(f"seeded 200 companies + 1,000 deals at {wps:.0f} writes/s", flush=True)
    suite("1k deals", deals, results)
    _, more, wps2 = seed(50, 9000, start=1000)
    deals += more
    print(f"seeded 9,000 more deals at {wps2:.0f} writes/s ({len(deals)} total)", flush=True)
    suite("10k deals", deals, results)
    print("JSON " + json.dumps(results))
