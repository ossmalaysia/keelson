//! Socket-free adapter for restricted environments. Uses the same HTTP
//! handler, authentication, serialization and headers as the network server.
use std::io::{BufRead, Write};
#[test]
#[ignore]
fn list_bench_bridge() {
    let contract = std::env::var("KEELSON_BENCH_CONTRACT").unwrap();
    let database = std::env::var("KEELSON_BENCH_DATABASE").unwrap();
    let app = crate::open_app(&contract, &database).unwrap();
    let mut server = keelson_core::http::Server::new(app, "", false, false);
    println!("BENCH_READY");
    std::io::stdout().flush().unwrap();
    for line in std::io::stdin().lock().lines() {
        let line = line.unwrap();
        let v: serde_json::Value = serde_json::from_str(&line).unwrap();
        let path = v["path"].as_str().unwrap();
        let (path, query) = path.split_once('?').unwrap_or((path, ""));
        let request = keelson_core::http::Request {
            method: v["method"].as_str().unwrap_or("GET").into(), path:path.into(), query:query.into(),
            body: v.get("body").map(|v| v.to_string().into_bytes()).unwrap_or_default(),
            headers: vec![("Authorization".into(),format!("Bearer {}",v["key"].as_str().unwrap())),("Host".into(),"localhost".into()),("Content-Type".into(),"application/json".into())],
            peer_loopback:true,peer_ip:Some("127.0.0.1".into()),
        };
        let start=std::time::Instant::now();
        let response=server.handle(&request);
        let ms=start.elapsed().as_secs_f64()*1000.0;
        println!("BENCH_RESULT {}",serde_json::json!({"status":response.status,"ms":ms,"bytes":response.body.len(),"body":serde_json::from_slice::<serde_json::Value>(&response.body).unwrap_or_default()}));
        std::io::stdout().flush().unwrap();
    }
}
