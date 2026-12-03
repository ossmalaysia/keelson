#!/usr/bin/env python3
"""Generic list benchmark; standard library only. Never use a real workspace.

Seed: --seed --cli target/release/keelson --database /tmp/listbench.db --keys /tmp/keys.json
Run:  --base http://127.0.0.1:8932 --keys /tmp/keys.json --output results.json
Socket-free: --bridge <release test executable> --database <copy.db> --keys ...
Before: add --baseline (omit fields, which the old API did not support).
Postgres: --database defaults to KEELSON_TEST_POSTGRES / KEELSON_TEST_PG_URL.
Use a separate throwaway database for each before/after run; no Docker required.
"""
import argparse, concurrent.futures, datetime, http.client, json, os, pathlib
import random, selectors, statistics, subprocess, threading, time, urllib.parse

HERE = pathlib.Path(__file__).resolve().parent
CONTRACT = HERE / 'list-bench' / 'contract.yaml'


def seed(a):
    rng = random.Random(42)
    args = ['--database-url' if a.database.startswith(('postgres:', 'postgresql:')) else '--db', a.database]
    subprocess.run([a.cli, 'validate', str(CONTRACT)], check=True)
    folder = pathlib.Path(a.keys).resolve().parent / 'listbench-jsonl'
    folder.mkdir(parents=True, exist_ok=True)
    batch, batchno = [], 0
    def flush():
        nonlocal batch, batchno
        if not batch: return
        path = folder / f'{batchno:03}.jsonl'
        path.write_text('\n'.join(batch)+'\n')
        subprocess.run([a.cli, 'import', '--contract', str(CONTRACT), *args, str(path)], check=True, stdout=subprocess.DEVNULL)
        print(f'imported chunk {batchno}: {len(batch)} records', flush=True)
        batch, batchno = [], batchno+1
    def row(entity, id, data, second=0):
        date = (datetime.datetime(2026, 1, 1, tzinfo=datetime.timezone.utc)+datetime.timedelta(seconds=second)).isoformat().replace('+00:00','Z')
        batch.append(json.dumps(dict(entity=entity,id=id,created_at=date,updated_at=date,data=data),ensure_ascii=False,separators=(',',':')))
        if len(batch)==10000: flush()
    for i in range(50): row('Person',f'p{i:02}',dict(name=f'Person {i}',login=f'rep{i+1:02}' if i<49 else 'wide01'))
    for i in range(2000): row('Account',f'a{i:04}',dict(name=f'Account {i}',owner=f'p{i%50:02}'))
    for i in range(100000):
        data=dict(number=f'O-{i+1:06}',account=f'a{rng.randrange(2000):04}',status=rng.choice(['Draft','Sent','Won','Lost']),currency=rng.choice(['MYR','SGD','USD']),tax_rate=8,notes='n'*1000,terms='t'*1000,snapshot='s'*1000)
        if rng.random()>=.05: data['amount_hint']=rng.randrange(1000000)/100
        if rng.random()>=.10: data['issued_at']=(datetime.datetime(2026,1,1,tzinfo=datetime.timezone.utc)+datetime.timedelta(seconds=rng.randrange(31536000))).isoformat().replace('+00:00','Z')
        row('Order',f'o{i:06}',data,i-1 if i and i%10==0 else i)
    for i in range(300000): row('OrderLine',f'l{i:06}',dict(order=f'o{i//3:06}',description=f'Line {i}',quantity=rng.randint(1,10),unit_price=rng.randrange(100000)/100,taxable=rng.random()<.8),i)
    flush()
    keys={}
    for name,scope,roles in [('admin','owner',''),('rep07','use','rep'),('wide01','use','wide')]:
        keys[name]=subprocess.check_output([a.cli,'key','create',*args,'--name',name,'--scope',scope,'--roles',roles],text=True).strip()
    pathlib.Path(a.keys).write_text(json.dumps(keys))
    os.chmod(a.keys,0o600)


class Client:
    def __init__(self,a):
        self.a=a
        self.p=None
        if a.bridge:
            env=dict(os.environ,KEELSON_BENCH_CONTRACT=str(CONTRACT),KEELSON_BENCH_DATABASE=a.database)
            self.p=subprocess.Popen([a.bridge,'list_bench_bridge','--ignored','--nocapture','--test-threads=1'],stdin=subprocess.PIPE,stdout=subprocess.PIPE,text=True,bufsize=1,env=env)
            self.sel=selectors.DefaultSelector();self.sel.register(self.p.stdout,selectors.EVENT_READ)
            while True:
                line=self.p.stdout.readline()
                if not line: raise RuntimeError('bridge failed to start')
                if line.strip().endswith('BENCH_READY'): break
        else:
            u=urllib.parse.urlparse(a.base);self.c=(http.client.HTTPSConnection if u.scheme=='https' else http.client.HTTPConnection)(u.hostname,u.port,timeout=120)
    def line(self,timeout):
        if not self.sel.select(max(.001,timeout)): raise TimeoutError('scenario deadline')
        line=self.p.stdout.readline()
        if not line: raise RuntimeError('bridge exited')
        return line
    def req(self,key,path,method='GET',body=None,deadline=None):
        timeout=max(.001,(deadline-time.monotonic()) if deadline else 120)
        if self.p:
            msg=dict(key=key,path='/api/v1'+path,method=method)
            if body is not None:msg['body']=body
            self.p.stdin.write(json.dumps(msg)+'\n');self.p.stdin.flush()
            while True:
                line=self.line(timeout)
                if line.startswith('BENCH_RESULT '):
                    result=json.loads(line[13:]);break
        else:
            self.c.timeout=timeout
            if self.c.sock: self.c.sock.settimeout(timeout)
            start=time.perf_counter();self.c.request(method,'/api/v1'+path,json.dumps(body) if body is not None else None,{'Authorization':'Bearer '+key,'Content-Type':'application/json'})
            r=self.c.getresponse();data=r.read()
            result=dict(status=r.status,ms=(time.perf_counter()-start)*1000,bytes=len(data),body=json.loads(data))
        if result['status'] != (201 if method=='POST' else 200): raise RuntimeError(json.dumps(result))
        return result
    def close(self):
        if self.p:
            self.p.kill();self.p.wait();self.sel.close()
        else:self.c.close()


def run(a):
    keys=json.loads(pathlib.Path(a.keys).read_text())
    c=Client(a)
    fields={}
    for actor in keys:
        meta=c.req(keys[actor],'/meta')['body']['entities']['Order']
        fields[actor]=[f for f in meta.get('list',[]) if f in meta.get('fields',{}) or f in meta.get('computed',{})]
    c.close()
    cases=[('S1','admin',''),('S2','admin',''),('S3','admin','sort=-issued_at'),('S4','admin','sort=amount_hint&offset=50000'),('S5','admin','status=Won&sort=-issued_at'),('S6','admin',''),('S7','admin','q=12345'),('S8','admin','sort=-total'),('S9','rep07',''),('S10','rep07','sort=-issued_at'),('S11','wide01',''),('S12','admin',''),('S12-fields','admin',''),('S13','admin',''),('S14','admin','')]
    cases += [('S1-c10','admin',''),('S9-c10','rep07','')]
    results=[]
    for name,actor,extra in cases:
        if a.only and name not in a.only.split(','):continue
        n=5 if name in ('S7','S8','S11') else 200
        clients=10 if name.endswith('c10') else 1
        start=time.monotonic();deadline=start+120; samples=[];lock=threading.Lock();completed=0;timeouts=0
        def worker(w):
            nonlocal completed,timeouts
            client=Client(a)
            try:
                warmup=20//clients
                for i in range(warmup+(n+clients-1)//clients):
                    if time.monotonic()>=deadline:raise TimeoutError()
                    fs='' if a.baseline or name=='S2' else '&fields='+urllib.parse.quote(','.join(fields[actor]) or 'id')
                    path='/records/Order?limit=25&labels=1'+fs+('&'+extra if extra else '')
                    if name=='S6':path='/records/OrderLine?order=o000000&limit=200&labels=1'
                    if name.startswith('S12'):path='/records/Order/o000000'+('?labels=1'+fs if name=='S12-fields' else '')
                    if name=='S13':
                        t=time.perf_counter();result=client.req(keys[actor],'/records/Order','POST',dict(number=f'NEW-{time.time_ns()}-{w}-{i}',account='a0000'),deadline)
                        size=result['bytes'];rid=result['body']['id']
                        for j in range(3):size+=client.req(keys[actor],'/records/OrderLine','POST',dict(order=rid,quantity=1,unit_price=10),deadline)['bytes']
                        result['ms']=(time.perf_counter()-t)*1000;result['bytes']=size
                    elif name=='S14':result=client.req(keys[actor],'/records/Order/o000000','PATCH',dict(notes=f'changed-{i}'),deadline)
                    else:result=client.req(keys[actor],path,deadline=deadline)
                    if i>=warmup:
                        with lock:samples.append((result['ms'],result['bytes'],len(result['body'].get('items',[result['body']]))));completed+=1
            except TimeoutError:
                with lock:timeouts+=1
            finally:client.close()
        with concurrent.futures.ThreadPoolExecutor(max_workers=clients) as pool:list(pool.map(worker,range(clients)))
        times=sorted(s[0] for s in samples)
        pct=lambda p:round(times[min(len(times)-1,int(len(times)*p))],3) if times else None
        result=dict(scenario=name,caller=actor,clients=clients,completed=completed,errors=0,timeouts=timeouts,p50=pct(.50),p95=pct(.95),p99=pct(.99),mean_bytes=round(statistics.mean(s[1] for s in samples)) if samples else None,rows=sorted(set(s[2] for s in samples)),seconds=round(time.monotonic()-start,2))
        results.append(result);print(json.dumps(result),flush=True)
        pathlib.Path(a.output).write_text(json.dumps(dict(transport='in-process HTTP handler' if a.bridge else 'HTTP',baseline=a.baseline,results=results),indent=2)+'\n')


def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('--seed',action='store_true');p.add_argument('--cli',default='target/release/keelson')
    p.add_argument('--database',default=os.getenv('KEELSON_TEST_POSTGRES',os.getenv('KEELSON_TEST_PG_URL','listbench.db')))
    p.add_argument('--keys',required=True);p.add_argument('--base',default='http://127.0.0.1:8932');p.add_argument('--bridge')
    p.add_argument('--baseline',action='store_true');p.add_argument('--output',default='listbench-results.json');p.add_argument('--only')
    a=p.parse_args();seed(a) if a.seed else run(a)
if __name__=='__main__':main()
