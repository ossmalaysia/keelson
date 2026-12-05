//! Cloudflare's user-token setup API. Only selected public fields leave here.
use crate::backup::{hex, Result};
use crate::backup_s3::{encode, error, response_text, Credentials, Http, S3};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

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
    fn request(&self, method: &str, path: &str, body: Option<Value>) -> Result<Value> {
        if self.token.is_empty() || !self.token.bytes().all(|b| b.is_ascii_graphic()) { return Err(error("invalid Cloudflare token")); }
        let body = body.map(|v| v.to_string()).unwrap_or_default();
        let response = self.http.send(method, &format!("{}{path}", self.base),
            &[("Authorization", &format!("Bearer {}", self.token)), ("Content-Type", "application/json")], body.as_bytes())
            .map_err(|_| error("Cloudflare request failed; check token permissions"))?;
        if !(200..300).contains(&response.status()) { return Err(error("Cloudflare request failed")); }
        let value: Value = serde_json::from_str(&response_text(response)?).map_err(|_| error("invalid Cloudflare response"))?;
        if value["success"] != true { return Err(error("Cloudflare request failed; check token permissions")); }
        Ok(value)
    }
    pub fn verify(&self) -> Result<String> {
        let value = self.request("GET", "/user/tokens/verify", None)?;
        let result = &value["result"];
        if result["status"] != "active" { return Err(error("Cloudflare token is not active")); }
        let id = result["id"].as_str().filter(|s| !s.is_empty()).ok_or_else(|| error("invalid Cloudflare token response"))?;
        Ok(id.into())
    }
    pub fn accounts(&self) -> Result<Vec<(String, String)>> {
        let mut out = Vec::new();
        let mut seen = BTreeSet::new();
        for page in 1.. {
            let value = self.request("GET", &format!("/accounts?per_page=50&page={page}"), None)?;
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
            let value = self.request("GET", &path, None)?;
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
        let value = self.request("POST", &format!("/accounts/{id}/r2/buckets"), Some(json!({"name": name})))?;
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
