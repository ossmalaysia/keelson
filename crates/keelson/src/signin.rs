//! Signing in to a storage provider (OAuth 2.0 authorization code with PKCE),
//! so an owner can connect a backup provider without pasting keys.
//!
//! Generic over providers: a `Client` names the provider's endpoints, the
//! registered client id (and secret, for a confidential client) and the scopes.
//! Cloudflare is the first; a provider that only offers keys keeps using keys.
//! Tokens never leave the server: the browser only carries the one-time code.
use crate::backup::{error, hex, random, remap, Result};
use crate::backup_s3::{encode, response_text, Http, REQUEST_TIMEOUT};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, sync::Mutex};

/// A registered OAuth client at one provider.
#[derive(Clone, Debug, PartialEq)]
pub struct Client {
    pub provider: &'static str,
    pub authorize: String,
    pub token: String,
    pub revoke: String,
    pub id: String,
    pub secret: String,
    pub scopes: String,
}
/// Cloudflare's endpoints (developers.cloudflare.com/fundamentals/oauth/integrate-with-cloudflare).
pub const CLOUDFLARE_AUTHORIZE: &str = "https://dash.cloudflare.com/oauth2/auth";
pub const CLOUDFLARE_TOKEN: &str = "https://dash.cloudflare.com/oauth2/token";
pub const CLOUDFLARE_REVOKE: &str = "https://dash.cloudflare.com/oauth2/revoke";
/// R2 read and write (buckets and objects), the account list, and a refresh token
/// for unattended nightly runs. The ids are Cloudflare's (GET /oauth/scopes).
pub const CLOUDFLARE_SCOPES: &str = "account-settings.read workers-r2.write offline_access";

/// The Cloudflare client this server signs in with: `KEELSON_CLOUDFLARE_CLIENT_ID`
/// (and `KEELSON_CLOUDFLARE_CLIENT_SECRET` for a confidential client,
/// `KEELSON_CLOUDFLARE_SCOPES` to override the scopes). None when not set up.
pub fn cloudflare() -> Option<Client> {
    cloudflare_from(|name| std::env::var(name).ok())
}
pub fn cloudflare_from(var: impl Fn(&str) -> Option<String>) -> Option<Client> {
    let id = var("KEELSON_CLOUDFLARE_CLIENT_ID").map(|v| v.trim().to_string()).filter(|v| !v.is_empty())?;
    Some(Client {
        provider: "cloudflare",
        authorize: CLOUDFLARE_AUTHORIZE.into(), token: CLOUDFLARE_TOKEN.into(), revoke: CLOUDFLARE_REVOKE.into(),
        id,
        secret: var("KEELSON_CLOUDFLARE_CLIENT_SECRET").map(|v| v.trim().to_string()).unwrap_or_default(),
        scopes: var("KEELSON_CLOUDFLARE_SCOPES").map(|v| v.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|v| !v.is_empty()).unwrap_or_else(|| CLOUDFLARE_SCOPES.into()),
    })
}

/// Tokens from a sign-in. `expires_ms` is when the access token stops working.
#[derive(Clone, Debug, PartialEq)]
pub struct Grant { pub access: String, pub refresh: String, pub expires_ms: u64 }
impl Grant {
    pub fn value(&self) -> Value { json!({"access_token": self.access, "refresh_token": self.refresh, "expires_ms": self.expires_ms}) }
    pub fn parse(v: &Value) -> Result<Self> {
        let text = |k: &str| v[k].as_str().map(String::from).ok_or_else(|| error("invalid sign-in state"));
        Ok(Self { access: text("access_token")?, refresh: text("refresh_token")?, expires_ms: v["expires_ms"].as_u64().ok_or_else(|| error("invalid sign-in state"))? })
    }
    /// Still usable for a minute or more.
    pub fn fresh(&self, now_ms: u64) -> bool { !self.access.is_empty() && self.expires_ms > now_ms + 60_000 }
}

/// PKCE (RFC 7636): a random verifier and its S256 challenge.
pub fn pkce() -> Result<(String, String)> {
    let verifier = keelson_core::push::b64url(&random::<32>()?);
    let challenge = keelson_core::push::b64url(&Sha256::digest(verifier.as_bytes()));
    Ok((verifier, challenge))
}

/// The redirect back to this server: an `http(s)` origin with the fixed callback
/// path, which the owner registers at the provider. Nothing else is accepted, so
/// a caller cannot send the code anywhere else.
pub const CALLBACK: &str = "/connect/callback";
pub fn redirect_for(origin: &str) -> Result<String> {
    let origin = origin.trim_end_matches('/');
    let rest = origin.strip_prefix("https://").or_else(|| origin.strip_prefix("http://")).ok_or_else(|| error("invalid sign-in address"))?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_alphanumeric() || b"-.:[]".contains(&b)) { return Err(error("invalid sign-in address")); }
    Ok(format!("{origin}{CALLBACK}"))
}

struct Pending { client: Client, verifier: String, redirect: String, expires_ms: u64 }
/// Sign-ins started and not yet finished, by their `state`. Ten minutes each.
#[derive(Default)]
pub struct Signins(Mutex<HashMap<String, Pending>>);
const PENDING_MS: u64 = 10 * 60_000;
impl Signins {
    /// Starts a sign-in and returns the provider's page to open.
    pub fn start(&self, client: &Client, redirect: String, now_ms: u64) -> Result<String> {
        let (verifier, challenge) = pkce()?;
        let state = hex(&random::<16>()?);
        let url = format!("{}?response_type=code&client_id={}&redirect_uri={}&scope={}&state={state}&code_challenge={challenge}&code_challenge_method=S256",
            client.authorize, encode(&client.id), encode(&redirect), encode(&client.scopes));
        let mut all = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        all.retain(|_, p| p.expires_ms > now_ms);
        if all.len() >= 32 { return Err(error("too many sign-ins in progress; try again in a few minutes")); }
        all.insert(state, Pending { client: client.clone(), verifier, redirect, expires_ms: now_ms + PENDING_MS });
        Ok(url)
    }
    /// Finishes a sign-in once: the state is used up even when the exchange fails.
    pub fn finish(&self, http: &Http, state: &str, code: &str, now_ms: u64) -> Result<(Client, Grant)> {
        let pending = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(state)
            .filter(|p| p.expires_ms > now_ms).ok_or_else(|| error("this sign-in has expired; start again"))?;
        if code.is_empty() || code.len() > 4096 { return Err(error("sign-in was not completed")); }
        let grant = exchange(http, &pending.client, &[("grant_type", "authorization_code"), ("code", code),
            ("redirect_uri", &pending.redirect), ("code_verifier", &pending.verifier)], None, now_ms)?;
        Ok((pending.client, grant))
    }
}

/// Renews the access token. Providers may rotate the refresh token: the caller
/// saves the returned grant before using it.
pub fn refresh(http: &Http, client: &Client, grant: &Grant, now_ms: u64) -> Result<Grant> {
    if grant.refresh.is_empty() { return Err(error("sign in again: no refresh token was granted")); }
    exchange(http, client, &[("grant_type", "refresh_token"), ("refresh_token", &grant.refresh)], Some(&grant.refresh), now_ms)
        .map_err(|err| remap(err, "sign in again: the provider refused to renew access"))
}
/// Best effort: tells the provider to forget the refresh token.
pub fn revoke(http: &Http, client: &Client, grant: &Grant) {
    let mut form = vec![("token", grant.refresh.as_str()), ("token_type_hint", "refresh_token")];
    if client.secret.is_empty() { form.push(("client_id", &client.id)); }
    let _ = http.send("POST", &client.revoke, &auth_headers(client).iter().map(|(k, v)| (*k, v.as_str())).collect::<Vec<_>>(),
        form_body(&form).as_bytes(), "revoke sign-in", REQUEST_TIMEOUT);
}
fn auth_headers(client: &Client) -> Vec<(&'static str, String)> {
    let mut headers = vec![("Content-Type", "application/x-www-form-urlencoded".to_string()), ("Accept", "application/json".to_string())];
    if !client.secret.is_empty() {
        let basic = keelson_core::assets::base64(format!("{}:{}", encode(&client.id), encode(&client.secret)).as_bytes());
        headers.push(("Authorization", format!("Basic {basic}")));
    }
    headers
}
fn form_body(fields: &[(&str, &str)]) -> String {
    fields.iter().map(|(k, v)| format!("{k}={}", encode(v))).collect::<Vec<_>>().join("&")
}
fn exchange(http: &Http, client: &Client, fields: &[(&str, &str)], old_refresh: Option<&str>, now_ms: u64) -> Result<Grant> {
    let mut form: Vec<(&str, &str)> = fields.to_vec();
    // A public client (no secret) names itself in the body; a confidential one uses Basic.
    if client.secret.is_empty() { form.push(("client_id", &client.id)); }
    let headers = auth_headers(client);
    let failed = "the provider refused the sign-in";
    let response = http.send("POST", &client.token, &headers.iter().map(|(k, v)| (*k, v.as_str())).collect::<Vec<_>>(),
        form_body(&form).as_bytes(), "exchange sign-in token", REQUEST_TIMEOUT).map_err(|err| remap(err, failed))?;
    if !(200..300).contains(&response.status()) { return Err(response.reject(failed, |_| String::new())); }
    let value: Value = serde_json::from_str(&response_text(response)?).map_err(|_| error("invalid sign-in response"))?;
    let access = value["access_token"].as_str().filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_graphic()))
        .ok_or_else(|| error("invalid sign-in response"))?;
    if value["token_type"].as_str().is_some_and(|t| !t.eq_ignore_ascii_case("bearer")) { return Err(error("invalid sign-in response")); }
    let refresh = value["refresh_token"].as_str().map(String::from).or_else(|| old_refresh.map(String::from)).unwrap_or_default();
    let expires = value["expires_in"].as_u64().unwrap_or(3600).min(30 * 86_400);
    Ok(Grant { access: access.into(), refresh, expires_ms: now_ms + expires * 1000 })
}
