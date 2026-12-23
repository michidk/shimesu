//! Minimal Cloudflare REST API client for the calls the cloudflare provider makes.

use crate::config::Config;
use crate::error::{Result, ShimesuError};
use reqwest::{Method, RequestBuilder, StatusCode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Duration;

const API_BASE: &str = "https://api.cloudflare.com/client/v4";
const MAX_ATTEMPTS: u32 = 4;
pub(crate) const TOKEN_ENV: &str = "CLOUDFLARE_API_TOKEN";

pub(crate) struct Api {
    http: reqwest::Client,
    token: String,
    pub(crate) account_id: String,
}

#[derive(Deserialize)]
struct Envelope<T> {
    success: bool,
    #[serde(default)]
    errors: Vec<ApiMessage>,
    result: Option<T>,
}

#[derive(Deserialize)]
struct ApiMessage {
    code: i64,
    message: String,
}

#[derive(Deserialize)]
pub(crate) struct TokenInfo {
    pub id: String,
    pub status: String,
}

#[derive(Deserialize)]
pub(crate) struct Zone {
    pub id: String,
    pub name: String,
}

#[derive(Deserialize)]
pub(crate) struct DnsRecord {
    pub id: String,
    pub name: String,
    #[serde(rename = "type")]
    pub record_type: String,
    #[serde(default)]
    pub comment: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct WorkerRoute {
    pub id: String,
    pub pattern: String,
    #[serde(default)]
    pub script: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct CertificatePack {
    #[serde(default)]
    pub hosts: Vec<String>,
    #[serde(default)]
    pub status: String,
}

/// Request outcome where "does not exist" is a normal answer, not an error.
pub(crate) enum Found<T> {
    Yes(T),
    No,
}

impl Api {
    pub(crate) fn from_config(config: &Config) -> Result<Self> {
        let token = std::env::var(TOKEN_ENV)
            .ok()
            .filter(|token| !token.is_empty());
        let token = token.ok_or_else(|| {
            ShimesuError::Config(format!(
                "Set {TOKEN_ENV} to a Cloudflare API token to use the cloudflare provider"
            ))
        })?;
        let account_id = config.account_id.clone().ok_or_else(|| {
            ShimesuError::Config(
                "Set CLOUDFLARE_ACCOUNT_ID or `account_id` under [installation] in the config file"
                    .into(),
            )
        })?;
        validate_account_id(&account_id)?;
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(60))
            .user_agent(concat!("shimesu/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|error| {
                ShimesuError::Generic(format!("Failed to build HTTP client: {error}"))
            })?;
        Ok(Self {
            http,
            token,
            account_id,
        })
    }

    /// R2 S3-API credentials derived from the API token: key ID = token ID,
    /// secret = SHA-256 of the token value (documented Cloudflare scheme).
    pub(crate) fn r2_secret_access_key(&self) -> String {
        use sha2::{Digest, Sha256};
        hex::encode(Sha256::digest(self.token.as_bytes()))
    }

    fn url(&self, path: &str) -> String {
        format!("{API_BASE}{path}")
    }

    fn account_path(&self, path: &str) -> String {
        format!("/accounts/{}{path}", self.account_id)
    }

    /// Sends a request built by `build`, retrying throttling and server errors with backoff.
    async fn send<T: DeserializeOwned>(
        &self,
        action: &str,
        build: impl Fn() -> RequestBuilder,
    ) -> Result<Found<T>> {
        let mut attempt = 0;
        loop {
            attempt += 1;
            let response = build().bearer_auth(&self.token).send().await;
            let response = match response {
                Ok(response) => response,
                Err(error)
                    if attempt < MAX_ATTEMPTS && (error.is_timeout() || error.is_connect()) =>
                {
                    backoff(attempt).await;
                    continue;
                }
                Err(error) => {
                    return Err(ShimesuError::Generic(format!("{action}: {error}")));
                }
            };
            let status = response.status();
            if attempt < MAX_ATTEMPTS
                && (status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error())
            {
                backoff(attempt).await;
                continue;
            }
            let body = response.text().await.unwrap_or_default();
            return parse_response(action, status, &body);
        }
    }

    async fn call<T: DeserializeOwned>(
        &self,
        action: &str,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<T> {
        match self.call_optional(action, method, path, body).await? {
            Found::Yes(value) => Ok(value),
            Found::No => Err(ShimesuError::NotFound(format!("{action}: not found"))),
        }
    }

    async fn call_optional<T: DeserializeOwned>(
        &self,
        action: &str,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Found<T>> {
        let url = self.url(path);
        self.send(action, || {
            let request = self.http.request(method.clone(), &url);
            match &body {
                Some(body) => request.json(body),
                None => request,
            }
        })
        .await
    }

    pub(crate) async fn verify_token(&self) -> Result<TokenInfo> {
        // User tokens verify at /user; account-owned tokens only at /accounts/{id}.
        match self
            .call_optional(
                "Failed to verify Cloudflare API token",
                Method::GET,
                "/user/tokens/verify",
                None,
            )
            .await
        {
            Ok(Found::Yes(info)) => Ok(info),
            _ => {
                self.call(
                    "Failed to verify Cloudflare API token",
                    Method::GET,
                    &self.account_path("/tokens/verify"),
                    None,
                )
                .await
            }
        }
    }

    /// Finds the account zone that contains `domain` by walking up its labels.
    pub(crate) async fn find_zone(&self, domain: &str) -> Result<Zone> {
        let labels: Vec<&str> = domain.split('.').collect();
        for start in 0..labels.len().saturating_sub(1) {
            let candidate = labels[start..].join(".");
            let url = self.url("/zones");
            let account_id = self.account_id.clone();
            let found: Found<Vec<Zone>> = self
                .send("Failed to look up Cloudflare zone", || {
                    self.http
                        .get(&url)
                        .query(&[("name", candidate.as_str()), ("account.id", &account_id)])
                })
                .await?;
            if let Found::Yes(mut zones) = found {
                if let Some(zone) = zones.pop() {
                    return Ok(zone);
                }
            }
        }
        Err(ShimesuError::NotFound(format!(
            "No Cloudflare zone in account {} contains '{domain}'. Add the domain to Cloudflare first.",
            self.account_id
        )))
    }

    pub(crate) async fn r2_bucket_exists(&self, bucket: &str) -> Result<bool> {
        let found: Found<Value> = self
            .call_optional(
                "Failed to inspect R2 bucket",
                Method::GET,
                &self.account_path(&format!("/r2/buckets/{bucket}")),
                None,
            )
            .await?;
        Ok(matches!(found, Found::Yes(_)))
    }

    pub(crate) async fn create_r2_bucket(&self, bucket: &str) -> Result<()> {
        let _: Value = self
            .call(
                "Failed to create R2 bucket",
                Method::POST,
                &self.account_path("/r2/buckets"),
                Some(json!({ "name": bucket })),
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn delete_r2_bucket(&self, bucket: &str) -> Result<bool> {
        let found: Found<Value> = self
            .call_optional(
                "Failed to delete R2 bucket",
                Method::DELETE,
                &self.account_path(&format!("/r2/buckets/{bucket}")),
                None,
            )
            .await?;
        Ok(matches!(found, Found::Yes(_)))
    }

    /// Uploads (creates or replaces) an ES-module Worker with its bindings.
    pub(crate) async fn put_worker(&self, name: &str, source: &str, metadata: Value) -> Result<()> {
        let url = self.url(&self.account_path(&format!("/workers/scripts/{name}")));
        let metadata = metadata.to_string();
        let uploaded: Found<Value> = self
            .send("Failed to upload Worker", || {
                let script = reqwest::multipart::Part::text(source.to_string())
                    .file_name("worker.js")
                    .mime_str("application/javascript+module")
                    .expect("static MIME type is valid");
                let meta = reqwest::multipart::Part::text(metadata.clone())
                    .mime_str("application/json")
                    .expect("static MIME type is valid");
                let form = reqwest::multipart::Form::new()
                    .part("metadata", meta)
                    .part("worker.js", script);
                self.http.put(&url).multipart(form)
            })
            .await?;
        match uploaded {
            Found::Yes(_) => Ok(()),
            Found::No => Err(ShimesuError::NotFound(format!(
                "Failed to upload Worker: account {} not found",
                self.account_id
            ))),
        }
    }

    pub(crate) async fn worker_exists(&self, name: &str) -> Result<bool> {
        let found: Found<Value> = self
            .call_optional(
                "Failed to inspect Worker",
                Method::GET,
                &self.account_path(&format!("/workers/scripts/{name}/settings")),
                None,
            )
            .await?;
        Ok(matches!(found, Found::Yes(_)))
    }

    pub(crate) async fn delete_worker(&self, name: &str) -> Result<bool> {
        let found: Found<Value> = self
            .call_optional(
                "Failed to delete Worker",
                Method::DELETE,
                &self.account_path(&format!("/workers/scripts/{name}")),
                None,
            )
            .await?;
        Ok(matches!(found, Found::Yes(_)))
    }

    pub(crate) async fn list_routes(&self, zone_id: &str) -> Result<Vec<WorkerRoute>> {
        self.call(
            "Failed to list Worker routes",
            Method::GET,
            &format!("/zones/{zone_id}/workers/routes"),
            None,
        )
        .await
    }

    pub(crate) async fn create_route(
        &self,
        zone_id: &str,
        pattern: &str,
        script: &str,
    ) -> Result<()> {
        let _: Value = self
            .call(
                "Failed to create Worker route",
                Method::POST,
                &format!("/zones/{zone_id}/workers/routes"),
                Some(json!({ "pattern": pattern, "script": script })),
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn delete_route(&self, zone_id: &str, route_id: &str) -> Result<()> {
        let _: Found<Value> = self
            .call_optional(
                "Failed to delete Worker route",
                Method::DELETE,
                &format!("/zones/{zone_id}/workers/routes/{route_id}"),
                None,
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn dns_records_named(
        &self,
        zone_id: &str,
        name: &str,
    ) -> Result<Vec<DnsRecord>> {
        let url = self.url(&format!("/zones/{zone_id}/dns_records"));
        match self
            .send("Failed to list DNS records", || {
                self.http
                    .get(&url)
                    .query(&[("name", name), ("per_page", "100")])
            })
            .await?
        {
            Found::Yes(records) => Ok(records),
            Found::No => Ok(Vec::new()),
        }
    }

    pub(crate) async fn create_dns_record(&self, zone_id: &str, record: &Value) -> Result<()> {
        let _: Value = self
            .call(
                "Failed to create DNS record",
                Method::POST,
                &format!("/zones/{zone_id}/dns_records"),
                Some(record.clone()),
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn delete_dns_record(&self, zone_id: &str, record_id: &str) -> Result<()> {
        let _: Found<Value> = self
            .call_optional(
                "Failed to delete DNS record",
                Method::DELETE,
                &format!("/zones/{zone_id}/dns_records/{record_id}"),
                None,
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn certificate_packs(&self, zone_id: &str) -> Result<Vec<CertificatePack>> {
        self.call(
            "Failed to list edge certificates",
            Method::GET,
            &format!("/zones/{zone_id}/ssl/certificate_packs?status=all"),
            None,
        )
        .await
    }
}

async fn backoff(attempt: u32) {
    tokio::time::sleep(Duration::from_millis(500 * 2_u64.pow(attempt))).await;
}

/// Maps a Cloudflare API response; HTTP 404 becomes `Found::No`.
fn parse_response<T: DeserializeOwned>(
    action: &str,
    status: StatusCode,
    body: &str,
) -> Result<Found<T>> {
    if status == StatusCode::NOT_FOUND {
        return Ok(Found::No);
    }
    let envelope: Option<Envelope<T>> = serde_json::from_str(body).ok();
    let detail = envelope
        .as_ref()
        .map(|envelope| {
            envelope
                .errors
                .iter()
                .map(|error| format!("{} ({})", error.message, error.code))
                .collect::<Vec<_>>()
                .join("; ")
        })
        .filter(|detail| !detail.is_empty())
        .unwrap_or_else(|| format!("HTTP {status}"));
    if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
        return Err(ShimesuError::CloudflareAuth(format!(
            "{action}: {detail}. Check that the API token is valid and has the permissions listed in the README."
        )));
    }
    match envelope {
        Some(Envelope {
            success: true,
            result,
            ..
        }) if status.is_success() => match result {
            Some(result) => Ok(Found::Yes(result)),
            // Some endpoints (deletes) answer `"result": null`.
            None => serde_json::from_value(Value::Null)
                .map(Found::Yes)
                .map_err(|_| ShimesuError::Generic(format!("{action}: empty API result"))),
        },
        _ => Err(ShimesuError::Generic(format!("{action}: {detail}"))),
    }
}

pub(crate) fn validate_account_id(account_id: &str) -> Result<()> {
    if account_id.len() == 32 && account_id.chars().all(|c| c.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(ShimesuError::Config(
            "Cloudflare account ID must be 32 hexadecimal characters".into(),
        ))
    }
}

#[derive(Serialize)]
pub(crate) struct DnsRecordSpec<'a> {
    #[serde(rename = "type")]
    pub record_type: &'a str,
    pub name: &'a str,
    pub content: &'a str,
    pub proxied: bool,
    pub comment: &'a str,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_response_maps_not_found_success_auth_and_failure() {
        let ok: Found<Value> = parse_response(
            "x",
            StatusCode::OK,
            r#"{"success":true,"errors":[],"result":{"id":"1"}}"#,
        )
        .expect("success");
        assert!(matches!(ok, Found::Yes(value) if value["id"] == "1"));

        let missing: Found<Value> = parse_response("x", StatusCode::NOT_FOUND, "").expect("404");
        assert!(matches!(missing, Found::No));

        let auth = parse_response::<Value>(
            "x",
            StatusCode::FORBIDDEN,
            r#"{"success":false,"errors":[{"code":10000,"message":"Authentication error"}],"result":null}"#,
        );
        assert!(
            matches!(auth, Err(ShimesuError::CloudflareAuth(m)) if m.contains("Authentication error (10000)"))
        );

        let failure = parse_response::<Value>(
            "Failed",
            StatusCode::BAD_REQUEST,
            r#"{"success":false,"errors":[{"code":81053,"message":"record exists"}],"result":null}"#,
        );
        assert!(
            matches!(failure, Err(ShimesuError::Generic(m)) if m == "Failed: record exists (81053)")
        );
    }

    #[test]
    fn account_id_must_be_32_hex_characters() {
        assert!(validate_account_id("0123456789abcdef0123456789abcdef").is_ok());
        assert!(validate_account_id("not-an-account").is_err());
        assert!(validate_account_id("0123456789abcdef0123456789abcdeg").is_err());
    }
}
