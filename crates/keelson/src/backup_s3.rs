//! S3 storage with SigV4. Response bodies and transport errors never reach callers.
use crate::backup::{hex, private_file, random, Provider, Result};
use ring::hmac;
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, fs::File, io::{self, Read, Write}, path::Path};

pub const MULTIPART: u64 = 64 * 1024 * 1024;
const PART: u64 = 8 * 1024 * 1024;
pub fn error(message: &'static str) -> io::Error { io::Error::other(message) }
pub fn encode(value: &str) -> String {
    let mut out = String::new();
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { out.push(b as char); }
        else { out.push_str(&format!("%{b:02X}")); }
    }
    out
}
fn mac(key: &[u8], value: &str) -> Vec<u8> {
    hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), value.as_bytes()).as_ref().to_vec()
}
pub struct Credentials {
    pub access: String,
    pub secret: String,
}
impl Credentials {
    pub fn sign(&self, region: &str, date: &str, canonical: &str, headers: &str) -> String {
        let scope = format!("{}/{region}/s3/aws4_request", &date[..8]);
        let mut key = mac(format!("AWS4{}", self.secret).as_bytes(), &date[..8]);
        for s in [region, "s3", "aws4_request"] { key = mac(&key, s); }
        let signature = hex(&mac(&key, &format!("AWS4-HMAC-SHA256\n{date}\n{scope}\n{}", hex(&Sha256::digest(canonical.as_bytes())))));
        format!("AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={headers}, Signature={signature}", self.access)
    }
}
#[cfg(test)]
type Stub = std::sync::Arc<dyn Fn(&str, &str, &[(&str, &str)], &[u8]) -> Result<ureq::Response> + Send + Sync>;
#[cfg(test)]
std::thread_local! {
    static HTTP_STUB: std::cell::RefCell<Option<Stub>> = const { std::cell::RefCell::new(None) };
}
pub struct Http {
    #[cfg(not(test))]
    agent: ureq::Agent,
    #[cfg(test)]
    stub: Option<Stub>,
}
impl Http {
    pub fn new() -> Self {
        Self {
            #[cfg(not(test))]
            agent: ureq::AgentBuilder::new().redirects(0).timeout(std::time::Duration::from_secs(120)).build(),
            #[cfg(test)]
            stub: HTTP_STUB.with(|stub| stub.borrow().clone()),
        }
    }
    #[cfg(test)]
    pub fn stub(stub: Stub) -> Self { Self { stub: Some(stub) } }
    #[cfg(test)]
    pub fn with_stub<T>(stub: Stub, f: impl FnOnce() -> T) -> T {
        struct Reset(Option<Stub>);
        impl Drop for Reset { fn drop(&mut self) { HTTP_STUB.replace(self.0.take()); } }
        let _reset = Reset(HTTP_STUB.replace(Some(stub)));
        f()
    }
    #[cfg(test)]
    pub fn inherit_stub<T>(f: impl FnOnce() -> T + Send + 'static) -> impl FnOnce() -> T + Send + 'static {
        let stub = HTTP_STUB.with(|stub| stub.borrow().clone());
        move || match stub { Some(stub) => Self::with_stub(stub, f), None => f() }
    }
    pub fn send(&self, method: &str, url: &str, headers: &[(&str, &str)], body: &[u8]) -> Result<ureq::Response> {
        #[cfg(test)]
        { self.stub.as_ref().ok_or_else(|| error("backup tests require an HTTP stub"))?(method, url, headers, body) }
        #[cfg(not(test))]
        {
            let mut request = self.agent.request(method, url);
            for (name, value) in headers { request = request.set(name, value); }
            request.send_bytes(body).map_err(|_| error("provider request failed"))
        }
    }
}
// Only origins are accepted: credentials, query strings and path normalization
// must not change a signed URL. HTTP is useful for local S3 stores.
pub fn origin(endpoint: &str) -> Result<(&str, &str)> {
    let (scheme, host) = endpoint.trim_end_matches('/').split_once("://").ok_or_else(|| error("invalid storage endpoint"))?;
    if !matches!(scheme, "https" | "http") || host.is_empty() || host.contains(['/', '?', '#', '@', '\\'])
        || !host.bytes().all(|b| b.is_ascii_alphanumeric() || b".-:[]".contains(&b)) {
        return Err(error("invalid storage endpoint"));
    }
    Ok((scheme, host))
}
pub struct S3 {
    endpoint: String,
    region: String,
    bucket: String,
    credentials: Credentials,
    path_style: bool,
    http: Http,
}
impl S3 {
    pub fn new(endpoint: String, region: String, bucket: String, credentials: Credentials, path_style: bool) -> Result<Self> {
        origin(&endpoint)?;
        if bucket.is_empty() || !bucket.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b".-".contains(&b))
            || bucket.starts_with('.') || bucket.ends_with('.') || bucket.contains("..")
            || region.is_empty() || !region.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || credentials.access.is_empty() || credentials.secret.is_empty()
            || !credentials.access.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)) {
            return Err(error("invalid S3 settings"));
        }
        Ok(Self { endpoint, region, bucket, credentials, path_style, http: Http::new() })
    }
    #[cfg(test)]
    pub fn with_http(mut self, http: Http) -> Self { self.http = http; self }
    pub(crate) fn target(&self, name: &str, query: &[(&str, &str)]) -> Result<(String, String, String, String)> {
        if name.split('/').any(|p| p == "." || p == "..") || name.contains(['\0', '\\']) { return Err(error("invalid object name")); }
        let (scheme, host) = origin(&self.endpoint)?;
        let host = if self.path_style { host.to_string() } else { format!("{}.{host}", self.bucket) };
        let key = name.split('/').map(encode).collect::<Vec<_>>().join("/");
        let path = if self.path_style { format!("/{}/{key}", self.bucket) } else { format!("/{key}") };
        let mut query: Vec<_> = query.iter().map(|(k, v)| (encode(k), encode(v))).collect();
        query.sort();
        let query = query.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("&");
        let url = format!("{scheme}://{host}{path}{}", if query.is_empty() { String::new() } else { format!("?{query}") });
        Ok((url, host, path, query))
    }
    fn request(&self, method: &str, name: &str, query: &[(&str, &str)], body: &[u8]) -> Result<ureq::Response> {
        let (url, host, path, query) = self.target(name, query)?;
        let now = keelson_core::now();
        let date = format!("{}T{}Z", now[..10].replace('-', ""), now[11..19].replace(':', ""));
        let hash = hex(&Sha256::digest(body));
        let headers = "host;x-amz-content-sha256;x-amz-date";
        let canonical = format!("{method}\n{path}\n{query}\nhost:{host}\nx-amz-content-sha256:{hash}\nx-amz-date:{date}\n\n{headers}\n{hash}");
        let auth = self.credentials.sign(&self.region, &date, &canonical, headers);
        let response = self.http.send(method, &url, &[("Host", &host), ("x-amz-content-sha256", &hash),
            ("x-amz-date", &date), ("Authorization", &auth)], body)
            .map_err(|_| error("S3 request failed; check endpoint, credentials and bucket permissions"))?;
        if !(200..300).contains(&response.status()) { return Err(error("S3 request failed")); }
        Ok(response)
    }
    fn xml(&self, method: &str, name: &str, query: &[(&str, &str)], body: &[u8]) -> Result<Xml> {
        Xml::parse(&response_text(self.request(method, name, query, body)?)?)
    }
    fn multipart(&self, name: &str, mut file: File, size: u64) -> Result<()> {
        // Grow parts for very large archives to stay below S3's 10,000 part limit.
        let part_size = PART.max(size.div_ceil(10000));
        if part_size > 5 * 1024 * 1024 * 1024 { return Err(error("backup exceeds S3 multipart limits")); }
        let started = self.xml("POST", name, &[("uploads", "")], &[])?;
        if started.name != "InitiateMultipartUploadResult" { return Err(error("invalid S3 multipart response")); }
        let id = started.field("UploadId")?;
        if id.is_empty() { return Err(error("missing S3 upload id")); }
        let result = (|| {
            let mut complete = String::from("<CompleteMultipartUpload>");
            let mut left = size;
            let mut number = 1;
            while left > 0 {
                let mut bytes = vec![0; left.min(part_size) as usize];
                file.read_exact(&mut bytes).map_err(|_| error("cannot read backup for upload"))?;
                let part = number.to_string();
                let response = self.request("PUT", name, &[("partNumber", &part), ("uploadId", &id)], &bytes)?;
                let etag = response.header("ETag").filter(|s| !s.is_empty()).ok_or_else(|| error("S3 upload part has no ETag"))?;
                complete.push_str(&format!("<Part><PartNumber>{number}</PartNumber><ETag>{}</ETag></Part>", escape(etag)));
                left -= bytes.len() as u64;
                number += 1;
            }
            complete.push_str("</CompleteMultipartUpload>");
            let reply = self.xml("POST", name, &[("uploadId", &id)], complete.as_bytes())?;
            if reply.name != "CompleteMultipartUploadResult" || reply.field("ETag")?.is_empty() { return Err(error("S3 could not complete multipart upload")); }
            Ok(())
        })();
        if result.is_err() && self.request("DELETE", name, &[("uploadId", &id)], &[]).is_err() {
            return Err(error("S3 multipart upload failed and could not be aborted; remove incomplete uploads at the provider"));
        }
        result
    }
}
impl Provider for S3 {
    fn put(&self, name: &str, source: &Path) -> Result<()> {
        let mut file = File::open(source).map_err(|_| error("cannot read backup for upload"))?;
        let size = file.metadata().map_err(|_| error("cannot read backup size"))?.len();
        if size > MULTIPART { return self.multipart(name, file, size); }
        let mut bytes = Vec::new();
        Read::by_ref(&mut file).take(MULTIPART + 1).read_to_end(&mut bytes).map_err(|_| error("cannot read backup for upload"))?;
        if bytes.len() as u64 != size { return Err(error("backup changed during upload")); }
        self.request("PUT", name, &[], &bytes)?;
        Ok(())
    }
    fn list(&self) -> Result<Vec<(String, u64)>> {
        let mut out = Vec::new();
        let mut token = String::new();
        let mut seen = BTreeSet::new();
        loop {
            let mut query = vec![("list-type", "2")];
            if !token.is_empty() { query.push(("continuation-token", &token)); }
            let xml = self.xml("GET", "", &query, &[])?;
            if xml.name != "ListBucketResult" { return Err(error("invalid S3 list response")); }
            for item in xml.children.iter().filter(|n| n.name == "Contents") {
                out.push((item.field("Key")?, item.field("Size")?.parse().map_err(|_| error("invalid S3 object size"))?));
            }
            match xml.field("IsTruncated")?.as_str() {
                "false" => break,
                "true" => {
                    token = xml.field("NextContinuationToken")?;
                    if token.is_empty() || !seen.insert(token.clone()) { return Err(error("invalid S3 pagination")); }
                }
                _ => return Err(error("invalid S3 pagination")),
            }
        }
        out.sort();
        Ok(out)
    }
    fn get(&self, name: &str, dest: &Path) -> Result<()> {
        let response = self.request("GET", name, &[], &[])?;
        let mut file = private_file(dest).map_err(|_| error("cannot create backup download"))?;
        let result = io::copy(&mut response.into_reader(), &mut file).and_then(|_| file.flush());
        if result.is_err() { let _ = std::fs::remove_file(dest); }
        result.map_err(|_| error("cannot download backup"))
    }
    fn delete(&self, name: &str) -> Result<()> { self.request("DELETE", name, &[], &[])?; Ok(()) }
    fn check(&self) -> Result<()> {
        let name = format!(".keelson-check-{}", hex(&random::<16>()?));
        let bytes = b"Keelson backup check";
        self.request("PUT", &name, &[], bytes).map_err(|_| error("cannot write to backup bucket"))?;
        let read = self.request("GET", &name, &[], &[]).and_then(response_text);
        let delete = self.delete(&name);
        if read.ok().as_deref() != Some("Keelson backup check") { return Err(error("cannot read from backup bucket")); }
        delete.map_err(|_| error("cannot delete from backup bucket"))
    }
}
pub fn response_text(response: ureq::Response) -> Result<String> {
    let mut bytes = Vec::new();
    response.into_reader().take(8 * 1024 * 1024 + 1).read_to_end(&mut bytes).map_err(|_| error("cannot read provider response"))?;
    if bytes.len() > 8 * 1024 * 1024 { return Err(error("provider response too large")); }
    String::from_utf8(bytes).map_err(|_| error("invalid provider response"))
}
fn escape(s: &str) -> String { s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&apos;") }
fn unescape(s: &str) -> Result<String> {
    let mut out = String::new();
    let mut rest = s;
    while let Some((before, after)) = rest.split_once('&') {
        out.push_str(before);
        let (entity, tail) = after.split_once(';').ok_or_else(|| error("invalid S3 XML"))?;
        let c = match entity {
            "amp" => '&', "lt" => '<', "gt" => '>', "quot" => '"', "apos" => '\'',
            _ => {
                let n = if let Some(n) = entity.strip_prefix("#x") { u32::from_str_radix(n, 16).ok() }
                    else { entity.strip_prefix('#').and_then(|n| n.parse().ok()) };
                n.and_then(char::from_u32).ok_or_else(|| error("invalid S3 XML"))?
            }
        };
        out.push(c); rest = tail;
    }
    out.push_str(rest); Ok(out)
}
// S3 uses a small XML vocabulary. Reject declarations and entities rather than
// accepting external resources. Bound nesting and the response size.
pub(crate) struct Xml { pub name: String, text: String, pub children: Vec<Xml> }
impl Xml {
    pub fn field(&self, name: &str) -> Result<String> {
        let mut fields = self.children.iter().filter(|n| n.name == name);
        let node = fields.next().ok_or_else(|| error("missing S3 response field"))?;
        if fields.next().is_some() || !node.children.is_empty() { return Err(error("invalid S3 response field")); }
        Ok(node.text.clone())
    }
    pub fn parse(s: &str) -> Result<Self> {
        let mut stack: Vec<Self> = Vec::new();
        let mut root = None;
        let mut rest = s;
        while !rest.is_empty() {
            if !rest.starts_with('<') {
                let end = rest.find('<').unwrap_or(rest.len());
                let text = unescape(&rest[..end])?;
                if let Some(node) = stack.last_mut() { node.text.push_str(&text); }
                else if !text.trim().is_empty() { return Err(error("invalid S3 XML")); }
                rest = &rest[end..]; continue;
            }
            if rest.starts_with("<?xml ") && root.is_none() && stack.is_empty() {
                rest = rest.split_once("?>").ok_or_else(|| error("invalid S3 XML"))?.1; continue;
            }
            let end = rest.find('>').ok_or_else(|| error("invalid S3 XML"))?;
            let tag = &rest[1..end]; rest = &rest[end + 1..];
            if let Some(close) = tag.strip_prefix('/') {
                let node = stack.pop().ok_or_else(|| error("invalid S3 XML"))?;
                if node.name != close { return Err(error("invalid S3 XML")); }
                if let Some(parent) = stack.last_mut() { parent.children.push(node); }
                else if root.replace(node).is_some() { return Err(error("invalid S3 XML")); }
            } else {
                let empty = tag.ends_with('/');
                let tag = tag.trim_end_matches('/');
                let name = tag.split_whitespace().next().ok_or_else(|| error("invalid S3 XML"))?;
                if !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') || stack.len() >= 16 { return Err(error("invalid S3 XML")); }
                let node = Self { name: name.into(), text: String::new(), children: Vec::new() };
                if empty {
                    if let Some(parent) = stack.last_mut() { parent.children.push(node); }
                    else if root.replace(node).is_some() { return Err(error("invalid S3 XML")); }
                } else { stack.push(node); }
            }
        }
        if !stack.is_empty() { return Err(error("invalid S3 XML")); }
        root.ok_or_else(|| error("invalid S3 XML"))
    }
}
