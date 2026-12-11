//! S3 storage with SigV4 and redacted provider diagnostics.
pub use crate::backup::error;
use crate::backup::{detail, detailed_error, fixed_message, hex, private_file, random, remap, Provider, Result};
use ring::hmac;
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, fs::File, io::{self, BufRead, Read, Write}, path::Path, time::{Duration, Instant}};

pub const MULTIPART: u64 = 64 * 1024 * 1024;
const PART: u64 = 8 * 1024 * 1024;
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
pub fn upload_timeout(size: u64) -> Duration { Duration::from_secs((60 + size / (256 * 1024)).clamp(120, 1800)) }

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
type Stub = std::sync::Arc<dyn Fn(&str, &str, &[(&str, &str)], &[u8], Duration) -> std::result::Result<ureq::Response, ureq::Error> + Send + Sync>;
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
            agent: ureq::AgentBuilder::new().redirects(0).timeout_connect(CONNECT_TIMEOUT).build(),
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
    pub fn send(&self, method: &str, url: &str, headers: &[(&str, &str)], body: &[u8], step: &'static str, limit: Duration) -> Result<Response> {
        let started = Instant::now();
        #[cfg(test)]
        let result = self.stub.as_ref().ok_or_else(|| error("backup tests require an HTTP stub"))?(method, url, headers, body, limit);
        #[cfg(not(test))]
        let result = {
            let mut request = self.agent.request(method, url).timeout(limit);
            for (name, value) in headers { request = request.set(name, value); }
            request.send_bytes(body)
        };
        let mut info = ResponseInfo { step, started, limit, status: 0, secrets: Vec::new() };
        let response = match result {
            Ok(response) | Err(ureq::Error::Status(_, response)) => response,
            Err(ureq::Error::Transport(err)) => return Err(detailed_error("provider request failed", transport_detail(&info, &err))),
        };
        info.status = response.status();
        for &(_, value) in headers.iter().filter(|(name, _)| name.eq_ignore_ascii_case("Authorization")) {
            info.secrets.push(value.into());
            if let Some(token) = value.strip_prefix("Bearer ") { info.secrets.push(token.into()); }
        }
        Ok(Response { response, info })
    }
}
fn is_timeout(err: &io::Error) -> bool { matches!(err.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock) }
fn transport_detail(info: &ResponseInfo, err: &ureq::Transport) -> String {
    use ureq::ErrorKind::{ConnectionFailed, Dns, ProxyConnect};
    let mut source = std::error::Error::source(err);
    let mut timed_out = false;
    while let Some(err) = source {
        if err.downcast_ref::<io::Error>().is_some_and(is_timeout) { timed_out = true; break; }
        source = err.source();
    }
    let (class, limit) = match (err.kind(), timed_out) {
        (ConnectionFailed | ProxyConnect, true) => ("timeout connecting", CONNECT_TIMEOUT),
        (_, true) => ("timeout", info.limit),
        (Dns, _) => ("DNS failure", info.limit),
        (ConnectionFailed | ProxyConnect, _) => ("connect failure", CONNECT_TIMEOUT),
        _ => ("other transport failure", info.limit),
    };
    format!("{}: {class} after {} s (limit {} s)", info.step, info.started.elapsed().as_secs(), limit.as_secs())
}
fn redact(text: &str, secrets: &[String]) -> String {
    let split = |c: char| c.is_whitespace() || c.is_control();
    let token_char = |c: char| c.is_ascii_alphanumeric() || "-_+/=.".contains(c);
    let mut spans = Vec::new();
    for secret in secrets.iter().filter(|s| !s.is_empty()) {
        spans.extend(text.match_indices(secret).map(|(start, s)| (start, start + s.len())));
    }
    // Inspect the original text so a credential inside a URL cannot hide the URL.
    let mut offset = 0;
    for piece in text.split_inclusive(split) {
        let word = piece.trim_end_matches(split);
        let lower = word.to_ascii_lowercase();
        if lower.contains("//") || lower.contains("www.") || lower.contains("mailto:") || lower.contains("file:")
            || lower.contains("data:") || lower.split_once('/').is_some_and(|(host, _)| host.contains('.')) {
            spans.push((offset, offset + word.len()));
        }
        offset += piece.len();
    }
    let mut offset = 0;
    for piece in text.split_inclusive(|c| !token_char(c)) {
        let token = piece.trim_end_matches(|c| !token_char(c));
        if token.len() >= 32 { spans.push((offset, offset + token.len())); }
        offset += piece.len();
    }
    spans.sort_unstable();
    let mut clean = String::new();
    let mut end = 0;
    for (start, stop) in spans {
        if stop <= end { continue; }
        if start >= end { clean.push_str(&text[end..start]); clean.push_str("[redacted]"); }
        end = stop;
    }
    clean.push_str(&text[end..]);
    clean.split(split).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ")
}

pub struct Response { response: ureq::Response, info: ResponseInfo }
pub struct ResponseInfo { step: &'static str, started: Instant, limit: Duration, status: u16, secrets: Vec<String> }
impl ResponseInfo {
    pub fn rejected(&self, message: &'static str, summary: &str) -> io::Error {
        let summary = redact(summary, &self.secrets);
        let head = format!("{}: HTTP {}", self.step, self.status);
        let text = if summary.is_empty() { head } else { format!("{head}: {summary}") };
        detailed_error(message, text.chars().take(200).collect())
    }
    fn read_error(&self, message: &'static str, err: &io::Error) -> io::Error {
        let class = if is_timeout(err) { "read timeout" } else { "read failed" };
        detailed_error(message, format!("{}: HTTP {}: {class} after {} s (limit {} s)",
            self.step, self.status, self.started.elapsed().as_secs(), self.limit.as_secs()))
    }
}
impl Response {
    pub fn status(&self) -> u16 { self.info.status }
    fn header(&self, name: &str) -> Option<&str> { self.response.header(name) }
    pub fn with_secrets(mut self, secrets: &[&str]) -> Self {
        self.info.secrets.extend(secrets.iter().map(|s| (*s).into()));
        self
    }
    fn read_text(self, limit: u64) -> Result<(ResponseInfo, String)> {
        let mut bytes = Vec::new();
        self.response.into_reader().take(limit + 1).read_to_end(&mut bytes)
            .map_err(|err| self.info.read_error("cannot read provider response", &err))?;
        if bytes.len() as u64 > limit { return Err(self.info.rejected("provider response too large", "response too large")); }
        let text = String::from_utf8(bytes).map_err(|_| self.info.rejected("invalid provider response", "invalid UTF-8"))?;
        Ok((self.info, text))
    }
    pub fn text(self) -> Result<(ResponseInfo, String)> { self.read_text(8 * 1024 * 1024) }
    pub fn reject(self, message: &'static str, summarize: impl FnOnce(&str) -> String) -> io::Error {
        match self.read_text(16 * 1024) {
            Ok((info, text)) => info.rejected(message, &summarize(&text)),
            Err(err) => remap(err, message),
        }
    }
    pub fn download(self, file: &mut File) -> Result<()> {
        let message = "cannot download backup";
        let mut reader = io::BufReader::new(self.response.into_reader());
        loop {
            let buf = match reader.fill_buf() {
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                result => result.map_err(|err| self.info.read_error(message, &err))?,
            };
            if buf.is_empty() { break; }
            file.write_all(buf).map_err(|_| error(message))?;
            let len = buf.len();
            reader.consume(len);
        }
        file.flush().map_err(|_| error(message))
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
    fn request(&self, method: &str, name: &str, query: &[(&str, &str)], body: &[u8], step: &'static str, limit: Duration) -> Result<Response> {
        let (url, host, path, query) = self.target(name, query)?;
        let now = keelson_core::now();
        let date = format!("{}T{}Z", now[..10].replace('-', ""), now[11..19].replace(':', ""));
        let hash = hex(&Sha256::digest(body));
        let headers = "host;x-amz-content-sha256;x-amz-date";
        let canonical = format!("{method}\n{path}\n{query}\nhost:{host}\nx-amz-content-sha256:{hash}\nx-amz-date:{date}\n\n{headers}\n{hash}");
        let auth = self.credentials.sign(&self.region, &date, &canonical, headers);
        let failed = "S3 request failed; check endpoint, credentials and bucket permissions";
        let response = self.http.send(method, &url, &[("Host", &host), ("x-amz-content-sha256", &hash),
            ("x-amz-date", &date), ("Authorization", &auth)], body, step, limit)
            .map_err(|err| remap(err, failed))?
            .with_secrets(&[&self.credentials.access, &self.credentials.secret]);
        let status = response.status();
        if !(200..300).contains(&status) {
            // ureq used to send HTTP errors through the request's error mapping.
            return Err(response.reject(if status >= 400 { failed } else { "S3 request failed" },
                |text| Xml::parse(text).map_or_else(|_| String::new(), |xml| s3_error(&xml))));
        }
        Ok(response)
    }
    fn multipart(&self, name: &str, mut file: File, size: u64) -> Result<()> {
        // Grow parts for very large archives to stay below S3's 10,000 part limit.
        let part_size = PART.max(size.div_ceil(10000));
        if part_size > 5 * 1024 * 1024 * 1024 { return Err(error("backup exceeds S3 multipart limits")); }
        let (info, started) = response_xml(self.request("POST", name, &[("uploads", "")], &[], "start multipart upload", REQUEST_TIMEOUT)?)?;
        if started.name != "InitiateMultipartUploadResult" { return Err(info.rejected("invalid S3 multipart response", &s3_error(&started))); }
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
                let response = self.request("PUT", name, &[("partNumber", &part), ("uploadId", &id)], &bytes, "upload part", upload_timeout(bytes.len() as u64))?;
                let etag = response.header("ETag").filter(|s| !s.is_empty())
                    .ok_or_else(|| response.info.rejected("S3 upload part has no ETag", "missing ETag"))?;
                complete.push_str(&format!("<Part><PartNumber>{number}</PartNumber><ETag>{}</ETag></Part>", escape(etag)));
                left -= bytes.len() as u64;
                number += 1;
            }
            complete.push_str("</CompleteMultipartUpload>");
            let (info, reply) = response_xml(self.request("POST", name, &[("uploadId", &id)], complete.as_bytes(), "complete multipart upload", upload_timeout(size))?)?;
            if reply.name != "CompleteMultipartUploadResult" || reply.field("ETag")?.is_empty() {
                return Err(info.rejected("S3 could not complete multipart upload", &s3_error(&reply)));
            }
            Ok(())
        })();
        result.map_err(|err| {
            if self.request("DELETE", name, &[("uploadId", &id)], &[], "abort multipart upload", REQUEST_TIMEOUT).is_err() {
                let original = detail(&err).or_else(|| fixed_message(&err)).unwrap_or("S3 multipart upload failed");
                detailed_error("S3 multipart upload failed and could not be aborted; remove incomplete uploads at the provider", original.into())
            } else { err }
        })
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
        self.request("PUT", name, &[], &bytes, "upload", upload_timeout(size))?;
        Ok(())
    }
    fn list(&self) -> Result<Vec<(String, u64)>> {
        let mut out = Vec::new();
        let mut token = String::new();
        let mut seen = BTreeSet::new();
        loop {
            let mut query = vec![("list-type", "2")];
            if !token.is_empty() { query.push(("continuation-token", &token)); }
            let (info, xml) = response_xml(self.request("GET", "", &query, &[], "list", REQUEST_TIMEOUT)?)?;
            if xml.name != "ListBucketResult" { return Err(info.rejected("invalid S3 list response", &s3_error(&xml))); }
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
        let response = self.request("GET", name, &[], &[], "read", REQUEST_TIMEOUT)?;
        let mut file = private_file(dest).map_err(|_| error("cannot create backup download"))?;
        let result = response.download(&mut file);
        if result.is_err() { let _ = std::fs::remove_file(dest); }
        result
    }
    fn delete(&self, name: &str) -> Result<()> { self.request("DELETE", name, &[], &[], "delete", REQUEST_TIMEOUT)?; Ok(()) }
    fn check(&self) -> Result<()> {
        let name = format!(".keelson-check-{}", hex(&random::<16>()?));
        let bytes = b"Keelson backup check";
        self.request("PUT", &name, &[], bytes, "check upload", REQUEST_TIMEOUT).map_err(|err| remap(err, "cannot write to backup bucket"))?;
        let read = self.request("GET", &name, &[], &[], "check read", REQUEST_TIMEOUT).and_then(response_text);
        let delete = self.delete(&name);
        if read.map_err(|err| remap(err, "cannot read from backup bucket"))? != "Keelson backup check" {
            return Err(error("cannot read from backup bucket"));
        }
        delete.map_err(|err| remap(err, "cannot delete from backup bucket"))
    }
}
pub fn response_text(response: Response) -> Result<String> { Ok(response.text()?.1) }
fn response_xml(response: Response) -> Result<(ResponseInfo, Xml)> {
    let (info, text) = response.text()?;
    let xml = Xml::parse(&text).map_err(|_| info.rejected("invalid S3 XML", "invalid XML"))?;
    Ok((info, xml))
}
fn s3_error(xml: &Xml) -> String {
    ["Code", "Message"].into_iter().filter_map(|field| xml.field(field).ok()).collect::<Vec<_>>().join(" ")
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
