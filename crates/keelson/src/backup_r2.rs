//! Cloudflare's user-token setup API, and R2 over the Cloudflare REST API for
//! a signed-in owner. Only selected public fields leave here.
use crate::backup::{error, hex, private_file, random, remap, Provider, Result};
use crate::backup_s3::{encode, response_text, upload_timeout, Credentials, Http, Response, S3, REQUEST_TIMEOUT};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, fs::File, io::Read, path::Path, time::Duration};

pub fn token_url() -> String {
    let permissions = r#"[{"key":"workers_r2","type":"edit"},{"key":"account_settings","type":"read"}]"#;
    format!("https://dash.cloudflare.com/profile/api-tokens?permissionGroupKeys={}&accountId=%2A&zoneId=all&name=Keelson%20backups", encode(permissions))
}
pub fn credentials(id: &str, token: &str) -> Credentials {
    Credentials { access: id.into(), secret: hex(&Sha256::digest(token.as_bytes())) }
}
fn account(id: &str) -> Result<()> {
    if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) { return Err(error("invalid Cloudflare account id")); }
    Ok(())
}
pub struct Cloudflare { base: String, token: String, http: Http }
impl Cloudflare {
    pub fn new(token: String) -> Self {
        Self { base: "https://api.cloudflare.com/client/v4".into(), token, http: Http::new() }
    }
    #[cfg(test)]
    pub fn stub(base: String, token: String, http: Http) -> Self { Self { base, token, http } }
    /// For a signed-in owner: an OAuth access token works where a user token does,
    /// except the user-token verify endpoint.
    pub fn signed_in(access: String) -> Self { Self::new(access) }
    fn request(&self, method: &str, path: &str, body: Option<Value>, step: &'static str) -> Result<Value> {
        if self.token.is_empty() || !self.token.bytes().all(|b| b.is_ascii_graphic()) { return Err(error("invalid Cloudflare token")); }
        let body = body.map(|v| v.to_string()).unwrap_or_default();
        let failed = "Cloudflare request failed; check token permissions";
        let response = self.http.send(method, &format!("{}{path}", self.base),
            &[("Authorization", &format!("Bearer {}", self.token)), ("Content-Type", "application/json")], body.as_bytes(), step, REQUEST_TIMEOUT)
            .map_err(|err| remap(err, failed))?;
        let status = response.status();
        if !(200..300).contains(&status) {
            return Err(rejected(response, if status >= 400 { failed } else { "Cloudflare request failed" }));
        }
        cloudflare_json(response, failed)
    }
    pub fn verify(&self) -> Result<String> {
        let value = self.request("GET", "/user/tokens/verify", None, "verify token")?;
        let result = &value["result"];
        if result["status"] != "active" { return Err(error("Cloudflare token is not active")); }
        let id = result["id"].as_str().filter(|s| !s.is_empty()).ok_or_else(|| error("invalid Cloudflare token response"))?;
        Ok(id.into())
    }
    pub fn accounts(&self) -> Result<Vec<(String, String)>> {
        let mut out = Vec::new();
        let mut seen = BTreeSet::new();
        for page in 1.. {
            let value = self.request("GET", &format!("/accounts?per_page=50&page={page}"), None, "list accounts")?;
            let items = value["result"].as_array().ok_or_else(|| error("invalid Cloudflare accounts response"))?;
            for item in items {
                let id = field(item, "id")?;
                if !seen.insert(id.clone()) { return Err(error("invalid Cloudflare accounts pagination")); }
                out.push((id, field(item, "name")?));
            }
            if items.len() < 50 { break; }
        }
        Ok(out)
    }
    pub fn buckets(&self, id: &str) -> Result<Vec<String>> {
        account(id)?;
        let mut out = Vec::new();
        let mut cursor = String::new();
        let mut seen = BTreeSet::new();
        loop {
            let path = format!("/accounts/{id}/r2/buckets?per_page=1000{}", if cursor.is_empty() { String::new() } else { format!("&cursor={}", encode(&cursor)) });
            let value = self.request("GET", &path, None, "list buckets")?;
            for item in value["result"]["buckets"].as_array().ok_or_else(|| error("invalid Cloudflare buckets response"))? {
                out.push(field(item, "name")?);
            }
            cursor = value["result_info"]["cursor"].as_str().unwrap_or("").into();
            if cursor.is_empty() { break; }
            if !seen.insert(cursor.clone()) { return Err(error("invalid Cloudflare buckets pagination")); }
        }
        Ok(out)
    }
    pub fn create_bucket(&self, id: &str, name: &str) -> Result<()> {
        account(id)?;
        if !(3..=63).contains(&name.len()) || !name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            || name.starts_with('-') || name.ends_with('-') { return Err(error("invalid R2 bucket name")); }
        let value = self.request("POST", &format!("/accounts/{id}/r2/buckets"), Some(json!({"name": name})), "create bucket")?;
        if value["result"]["name"] != name { return Err(error("invalid Cloudflare create bucket response")); }
        Ok(())
    }
    pub fn provider(&self, id: &str, bucket: String) -> Result<S3> {
        account(id)?;
        let token_id = self.verify()?;
        S3::new(format!("https://{id}.r2.cloudflarestorage.com"), "auto".into(), bucket, credentials(&token_id, &self.token), true)
    }
}
fn field(value: &Value, name: &str) -> Result<String> {
    value[name].as_str().map(String::from).ok_or_else(|| error("invalid Cloudflare response"))
}
fn cloudflare_errors(value: &Value) -> String {
    value["errors"].as_array().into_iter().flatten().take(8).map(|err| {
        let code = match &err["code"] { Value::Number(n) => n.to_string(), Value::String(s) => s.clone(), _ => String::new() };
        format!("{code} {}", err["message"].as_str().unwrap_or(""))
    }).collect::<Vec<_>>().join(" | ")
}
fn rejected(response: Response, message: &'static str) -> std::io::Error {
    response.reject(message, |text| serde_json::from_str(text).map_or_else(|_| String::new(), |value| cloudflare_errors(&value)))
}
fn cloudflare_json(response: Response, failed: &'static str) -> Result<Value> {
    let (info, text) = response.text()?;
    let value: Value = serde_json::from_str(&text).map_err(|_| info.rejected("invalid Cloudflare response", "invalid JSON"))?;
    if value["success"] != true { return Err(info.rejected(failed, &cloudflare_errors(&value))); }
    Ok(value)
}

/// The largest object the Cloudflare REST API accepts in one upload (300 MB).
pub const REST_MAX: u64 = 300 * 1000 * 1000;
/// Supplies a current access token, renewing (and saving) it when needed.
pub type Token = Box<dyn Fn() -> Result<String> + Send + Sync>;
/// R2 through `api.cloudflare.com` with a sign-in's access token: the S3 API
/// only accepts keys derived from an API token, which a sign-in does not have.
pub struct Rest { base: String, account: String, bucket: String, token: Token, http: Http }
impl Rest {
    pub fn new(account: String, bucket: String, token: Token) -> Result<Self> {
        Self::with(String::from("https://api.cloudflare.com/client/v4"), account, bucket, token, Http::new())
    }
    pub fn with(base: String, account: String, bucket: String, token: Token, http: Http) -> Result<Self> {
        self::account(&account)?;
        if !(3..=63).contains(&bucket.len()) || !bucket.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') {
            return Err(error("invalid R2 bucket name"));
        }
        Ok(Self { base, account, bucket, token, http })
    }
    fn url(&self, key: Option<&str>) -> String {
        let objects = format!("{}/accounts/{}/r2/buckets/{}/objects", self.base, self.account, self.bucket);
        match key { Some(k) => format!("{objects}/{}", encode(k)), None => objects }
    }
    fn send(&self, method: &str, url: &str, content_type: Option<&str>, body: &[u8], step: &'static str, limit: Duration) -> Result<Response> {
        let token = (self.token)()?;
        if token.is_empty() || !token.bytes().all(|b| b.is_ascii_graphic()) { return Err(error("sign in to Cloudflare again")); }
        let auth = format!("Bearer {token}");
        let mut headers = vec![("Authorization", auth.as_str())];
        if let Some(t) = content_type { headers.push(("Content-Type", t)); }
        let response = self.http.send(method, url, &headers, body, step, limit).map_err(|err| remap(err, "Cloudflare request failed"))?;
        if !(200..300).contains(&response.status()) { return Err(rejected(response, "Cloudflare request failed")); }
        Ok(response)
    }
    fn upload(&self, name: &str, bytes: &[u8], step: &'static str) -> Result<()> {
        let response = self.send("PUT", &self.url(Some(name)), Some("application/octet-stream"), bytes, step, upload_timeout(bytes.len() as u64))?;
        let value = cloudflare_json(response, "Cloudflare request failed")?;
        if value["result"]["key"].as_str().is_some_and(|k| k != name) { return Err(error("invalid Cloudflare upload response")); }
        Ok(())
    }
}
impl Provider for Rest {
    fn put(&self, name: &str, source: &Path) -> Result<()> {
        let mut file = File::open(source).map_err(|_| error("cannot read backup for upload"))?;
        let size = file.metadata().map_err(|_| error("cannot read backup size"))?.len();
        if size > REST_MAX { return Err(error("backup is over 300 MB, the most a Cloudflare sign-in can upload; connect with a Cloudflare API token instead")); }
        let mut bytes = Vec::new();
        Read::by_ref(&mut file).take(REST_MAX + 1).read_to_end(&mut bytes).map_err(|_| error("cannot read backup for upload"))?;
        if bytes.len() as u64 != size { return Err(error("backup changed during upload")); }
        self.upload(name, &bytes, "upload")
    }
    fn list(&self) -> Result<Vec<(String, u64)>> {
        let mut out = Vec::new();
        let mut cursor = String::new();
        let mut seen = BTreeSet::new();
        loop {
            let mut url = format!("{}?per_page=1000", self.url(None));
            if !cursor.is_empty() { url.push_str(&format!("&cursor={}", encode(&cursor))); }
            let value = cloudflare_json(self.send("GET", &url, None, &[], "list", REQUEST_TIMEOUT)?, "Cloudflare request failed")?;
            for item in value["result"].as_array().ok_or_else(|| error("invalid Cloudflare objects response"))? {
                out.push((field(item, "key")?, item["size"].as_u64().ok_or_else(|| error("invalid Cloudflare objects response"))?));
            }
            if value["result_info"]["is_truncated"] != true { break; }
            cursor = value["result_info"]["cursor"].as_str().unwrap_or("").into();
            if cursor.is_empty() || !seen.insert(cursor.clone()) { return Err(error("invalid Cloudflare objects pagination")); }
        }
        out.sort();
        Ok(out)
    }
    fn get(&self, name: &str, dest: &Path) -> Result<()> {
        let response = self.send("GET", &self.url(Some(name)), None, &[], "read", REQUEST_TIMEOUT)?;
        let mut file = private_file(dest).map_err(|_| error("cannot create backup download"))?;
        let result = response.download(&mut file);
        if result.is_err() { let _ = std::fs::remove_file(dest); }
        result
    }
    fn delete(&self, name: &str) -> Result<()> {
        cloudflare_json(self.send("DELETE", &self.url(Some(name)), None, &[], "delete", REQUEST_TIMEOUT)?, "Cloudflare request failed")?;
        Ok(())
    }
    fn check(&self) -> Result<()> {
        let name = format!(".keelson-check-{}", hex(&random::<16>()?));
        self.upload(&name, b"Keelson backup check", "check upload").map_err(|err| remap(err, "cannot write to backup bucket"))?;
        let read = self.send("GET", &self.url(Some(&name)), None, &[], "check read", REQUEST_TIMEOUT).and_then(response_text);
        let delete = self.delete(&name);
        if read.map_err(|err| remap(err, "cannot read from backup bucket"))? != "Keelson backup check" {
            return Err(error("cannot read from backup bucket"));
        }
        delete.map_err(|err| remap(err, "cannot delete from backup bucket"))
    }
}
