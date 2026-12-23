//! Cloudflare provider: R2 bucket + routing Worker + proxied DNS, managed through the REST API.
//!
//! There is no CloudFormation equivalent, so every step here is an idempotent check-then-create
//! call. Ownership is proven by `_meta/installation.json` in the bucket (R2 has no tags) and by a
//! `shimesu:<stack>` comment on the DNS records this provider creates.

mod api;
mod r2;

pub(crate) use r2::CloudflareDataPlane;

use crate::cli::{bool_text, Output};
use crate::commands::content_store::{ContentStore, S3ContentStore};
use crate::commands::control_plane::ControlPlane;
use crate::commands::doctor::{
    render_doctor_output, validate_doctor_output, DoctorCheck, DoctorCheckName, DoctorOutput,
};
use crate::commands::stack::assets::upload_landing_assets;
use crate::commands::stack::{StackDestroyInput, StackInitInput, StackTeardownInput};
use crate::config::Config;
use crate::error::{Result, ShimesuError};
use api::{Api, CertificatePack, DnsRecordSpec, Zone};
use aws_sdk_s3::Client as S3Client;
use chrono::Utc;
use r2::{
    bucket_name, new_installation_record, r2_client, read_installation, worker_name,
    write_installation, InstallationRecord,
};
use serde::Serialize;
use serde_json::json;

const WORKER_SOURCE: &str = include_str!("../../../infra/cloudflare/worker.js");
const WORKER_COMPATIBILITY_DATE: &str = "2025-01-01";
/// Proxied placeholder address: traffic is answered by the Worker route, never by an origin.
const WORKER_ONLY_ADDRESS: &str = "100::";
const PROVIDER: &str = "cloudflare";

pub(crate) struct Cloudflare;

#[derive(Debug, Serialize)]
pub struct CloudflareInstallOutput {
    pub provider: &'static str,
    pub stack_name: String,
    pub base_domain: String,
    pub zone_id: String,
    pub bucket_name: String,
    pub worker_name: String,
    pub routes: Vec<String>,
    pub dns_records: Vec<String>,
    /// Set when the edge certificate does not yet cover `*.<base domain>`.
    pub tls_warning: Option<String>,
}

#[derive(Debug, Default, Serialize)]
pub struct CloudflareRemovalOutput {
    pub provider: &'static str,
    pub stack_name: String,
    pub worker_deleted: bool,
    pub routes_deleted: usize,
    pub dns_records_deleted: usize,
    /// Teardown only: objects removed from the bucket before deleting it.
    pub objects_deleted: usize,
    pub bucket_deleted: bool,
    /// Destroy only: the bucket kept with all site content and records.
    pub bucket_retained: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct CloudflareStatusOutput {
    pub provider: &'static str,
    pub stack_name: String,
    pub account_id: String,
    pub base_domain: String,
    pub zone_id: String,
    pub bucket_name: String,
    pub worker_name: String,
    pub worker_deployed: bool,
}

/// Authenticated API plus R2 client for one installation.
struct Session {
    api: Api,
    r2: S3Client,
    bucket: String,
    worker: String,
}

impl Session {
    async fn open(config: &Config) -> Result<Self> {
        validate_stack_name(&config.stack_name)?;
        let api = Api::from_config(config)?;
        let token = api.verify_token().await?;
        if token.status != "active" {
            return Err(ShimesuError::CloudflareAuth(format!(
                "API token status is '{}'",
                token.status
            )));
        }
        Ok(Self {
            r2: r2_client(&api, &token.id),
            api,
            bucket: bucket_name(&config.stack_name),
            worker: worker_name(&config.stack_name),
        })
    }

    /// Installation record, if the bucket exists. Errors when it belongs to something else.
    async fn owned_installation(&self, stack_name: &str) -> Result<Option<InstallationRecord>> {
        if !self.api.r2_bucket_exists(&self.bucket).await? {
            return Ok(None);
        }
        match read_installation(&self.r2, &self.bucket).await? {
            Some(record) if record.owned_by(stack_name) => Ok(Some(record)),
            _ => Err(ShimesuError::Validation(format!(
                "R2 bucket '{}' exists but has no Shimesu installation record for '{stack_name}'. Refusing to modify it.",
                self.bucket
            ))),
        }
    }

    async fn require_installation(&self, stack_name: &str) -> Result<InstallationRecord> {
        self.owned_installation(stack_name).await?.ok_or_else(|| {
            ShimesuError::NotFound(format!(
                "No Cloudflare installation '{stack_name}' found (R2 bucket '{}' does not exist)",
                self.bucket
            ))
        })
    }

    /// Idempotently creates or refreshes every resource; safe to rerun after a partial failure.
    async fn provision(
        &self,
        stack_name: &str,
        base_domain: &str,
        zone: &Zone,
        output: &Output,
    ) -> Result<CloudflareInstallOutput> {
        let existing = self.owned_installation(stack_name).await;
        let existing = match existing {
            Ok(record) => record,
            // A bucket without a record is our own interrupted first run only if it is empty.
            Err(error) => {
                let objects = S3ContentStore::new(self.r2.clone(), self.bucket.clone())
                    .list_keys("")
                    .await?;
                if !objects.is_empty() {
                    return Err(error);
                }
                None
            }
        };
        if let Some(record) = &existing {
            if record.base_domain != base_domain {
                return Err(ShimesuError::Validation(format!(
                    "Installation '{stack_name}' already serves '{}'. Use a different --stack for '{base_domain}'.",
                    record.base_domain
                )));
            }
        } else if !self.api.r2_bucket_exists(&self.bucket).await? {
            output.progress(&format!("Creating R2 bucket '{}'...", self.bucket));
            self.api.create_r2_bucket(&self.bucket).await?;
        }

        let created_at = existing
            .map(|record| record.created_at)
            .unwrap_or_else(|| Utc::now().to_rfc3339());
        let record = new_installation_record(stack_name, base_domain, &zone.id, created_at);
        write_installation(&self.r2, &self.bucket, &record).await?;
        upload_landing_assets(&self.r2, &self.bucket).await?;

        output.progress(&format!("Deploying Worker '{}'...", self.worker));
        self.api
            .put_worker(
                &self.worker,
                WORKER_SOURCE,
                worker_metadata(&self.bucket, base_domain),
            )
            .await?;

        let routes = route_patterns(base_domain);
        let existing_routes = self.api.list_routes(&zone.id).await?;
        for pattern in &routes {
            match existing_routes
                .iter()
                .find(|route| &route.pattern == pattern)
            {
                Some(route) if route.script.as_deref() == Some(self.worker.as_str()) => {}
                Some(route) => {
                    return Err(ShimesuError::Validation(format!(
                        "Worker route '{pattern}' already points to '{}'. Remove it first.",
                        route.script.as_deref().unwrap_or("no script")
                    )))
                }
                None => {
                    self.api
                        .create_route(&zone.id, pattern, &self.worker)
                        .await?
                }
            }
        }

        let comment = ownership_comment(stack_name);
        let names = dns_names(base_domain);
        for name in &names {
            let records = self.api.dns_records_named(&zone.id, name).await?;
            if records
                .iter()
                .any(|record| record.comment.as_deref() == Some(comment.as_str()))
            {
                continue;
            }
            if let Some(record) = records.first() {
                return Err(ShimesuError::Validation(format!(
                    "DNS record '{}' ({}) already exists and is not managed by Shimesu. Remove it or choose another domain.",
                    record.name, record.record_type
                )));
            }
            let spec = DnsRecordSpec {
                record_type: "AAAA",
                name,
                content: WORKER_ONLY_ADDRESS,
                proxied: true,
                comment: &comment,
            };
            self.api
                .create_dns_record(&zone.id, &serde_json::to_value(spec)?)
                .await?;
        }

        let packs = self.api.certificate_packs(&zone.id).await;
        Ok(CloudflareInstallOutput {
            provider: PROVIDER,
            stack_name: stack_name.to_string(),
            base_domain: base_domain.to_string(),
            zone_id: zone.id.clone(),
            bucket_name: self.bucket.clone(),
            worker_name: self.worker.clone(),
            routes,
            dns_records: names,
            tls_warning: tls_warning(base_domain, &zone.name, packs),
        })
    }

    /// Removes routes, owned DNS records, and the Worker. Never touches the bucket.
    async fn remove_edge(
        &self,
        stack_name: &str,
        record: &InstallationRecord,
        result: &mut CloudflareRemovalOutput,
    ) -> Result<()> {
        for route in self.api.list_routes(&record.zone_id).await? {
            if route.script.as_deref() == Some(self.worker.as_str()) {
                self.api.delete_route(&record.zone_id, &route.id).await?;
                result.routes_deleted += 1;
            }
        }
        let comment = ownership_comment(stack_name);
        for name in dns_names(&record.base_domain) {
            for dns in self.api.dns_records_named(&record.zone_id, &name).await? {
                if dns.comment.as_deref() == Some(comment.as_str()) {
                    self.api.delete_dns_record(&record.zone_id, &dns.id).await?;
                    result.dns_records_deleted += 1;
                }
            }
        }
        result.worker_deleted = self.api.delete_worker(&self.worker).await?;
        Ok(())
    }
}

impl ControlPlane for Cloudflare {
    async fn init(
        &self,
        config: &Config,
        output: &Output,
        input: StackInitInput<'_>,
    ) -> Result<()> {
        if input.certificate_arn().is_some() || input.hosted_zone_id().is_some() {
            return Err(ShimesuError::Usage(
                "--certificate-arn and --hosted-zone-id are AWS-only. Cloudflare manages TLS and DNS for the zone.".into(),
            ));
        }
        let session = Session::open(config).await?;
        let zone = session.api.find_zone(input.base_domain()).await?;
        output.progress(&format!(
            "Provisioning '{}' in Cloudflare zone '{}'...",
            input.base_domain(),
            zone.name
        ));
        let result = session
            .provision(&config.stack_name, input.base_domain(), &zone, output)
            .await?;
        render_install(output, &result, "Installation ready")
    }

    async fn update(&self, config: &Config, output: &Output) -> Result<()> {
        let session = Session::open(config).await?;
        let record = session.require_installation(&config.stack_name).await?;
        let zone = session.api.find_zone(&record.base_domain).await?;
        let result = session
            .provision(&config.stack_name, &record.base_domain, &zone, output)
            .await?;
        render_install(output, &result, "Installation updated")
    }

    async fn destroy(
        &self,
        config: &Config,
        output: &Output,
        _input: StackDestroyInput,
    ) -> Result<()> {
        let session = Session::open(config).await?;
        let record = session.require_installation(&config.stack_name).await?;
        let mut result = removal_output(config);
        session
            .remove_edge(&config.stack_name, &record, &mut result)
            .await?;
        result.bucket_retained = Some(session.bucket.clone());
        render_removal(output, &result)
    }

    async fn teardown(
        &self,
        config: &Config,
        output: &Output,
        _input: StackTeardownInput,
    ) -> Result<()> {
        let session = Session::open(config).await?;
        let mut result = removal_output(config);
        // Resumable: a missing bucket means an earlier teardown already finished.
        if let Some(record) = session.owned_installation(&config.stack_name).await? {
            session
                .remove_edge(&config.stack_name, &record, &mut result)
                .await?;
            let store = S3ContentStore::new(session.r2.clone(), session.bucket.clone());
            let keys = store.list_keys("").await?;
            store.delete_keys(&keys).await?;
            result.objects_deleted = keys.len();
            result.bucket_deleted = session.api.delete_r2_bucket(&session.bucket).await?;
        }
        render_removal(output, &result)
    }

    async fn status(&self, config: &Config, output: &Output) -> Result<()> {
        let session = Session::open(config).await?;
        let record = session.require_installation(&config.stack_name).await?;
        let status = CloudflareStatusOutput {
            provider: PROVIDER,
            stack_name: config.stack_name.clone(),
            account_id: session.api.account_id.clone(),
            base_domain: record.base_domain,
            zone_id: record.zone_id,
            bucket_name: session.bucket.clone(),
            worker_deployed: session.api.worker_exists(&session.worker).await?,
            worker_name: session.worker,
        };
        output.render(&status, |out, status| {
            out.header("Installation Status");
            out.kv("Provider", status.provider);
            out.kv("Name", &status.stack_name);
            out.kv("Account", &status.account_id);
            out.kv("Base Domain", &status.base_domain);
            out.kv("Bucket", &status.bucket_name);
            out.kv("Worker", &status.worker_name);
            if status.worker_deployed {
                out.ok("Installation is healthy");
            } else {
                out.warn("Worker is not deployed; run `shimesu stack update`");
            }
        })
    }

    async fn doctor(&self, config: &Config, output: &Output) -> Result<()> {
        let doctor_output = run_checks(config).await;
        render_doctor_output(output, &doctor_output)?;
        validate_doctor_output(&doctor_output)
    }
}

async fn run_checks(config: &Config) -> DoctorOutput {
    let mut checks = Vec::new();
    let skipped = |checks: &mut Vec<DoctorCheck>, reason: &str, names: &[DoctorCheckName]| {
        checks.extend(
            names
                .iter()
                .map(|name| DoctorCheck::not_checked(*name, reason)),
        );
    };

    let session = match Session::open(config).await {
        Ok(session) => {
            checks.push(DoctorCheck::passed(DoctorCheckName::Credentials));
            session
        }
        Err(error) => {
            checks.push(DoctorCheck::failed(
                DoctorCheckName::Credentials,
                error.to_string(),
            ));
            skipped(
                &mut checks,
                "credentials unavailable",
                &[
                    DoctorCheckName::S3Bucket,
                    DoctorCheckName::Installation,
                    DoctorCheckName::Worker,
                ],
            );
            return DoctorOutput::new(checks);
        }
    };

    match session
        .r2
        .head_bucket()
        .bucket(&session.bucket)
        .send()
        .await
    {
        Ok(_) => checks.push(DoctorCheck::passed(DoctorCheckName::S3Bucket)),
        Err(error) => {
            checks.push(DoctorCheck::failed(
                DoctorCheckName::S3Bucket,
                format!("R2 bucket '{}' is not reachable: {error}", session.bucket),
            ));
            skipped(
                &mut checks,
                "bucket unavailable",
                &[DoctorCheckName::Installation, DoctorCheckName::Worker],
            );
            return DoctorOutput::new(checks);
        }
    }

    match session.owned_installation(&config.stack_name).await {
        Ok(Some(_)) => checks.push(DoctorCheck::passed(DoctorCheckName::Installation)),
        Ok(None) => checks.push(DoctorCheck::failed(
            DoctorCheckName::Installation,
            "bucket not found",
        )),
        Err(error) => checks.push(DoctorCheck::failed(
            DoctorCheckName::Installation,
            error.to_string(),
        )),
    }

    match session.api.worker_exists(&session.worker).await {
        Ok(true) => checks.push(DoctorCheck::passed(DoctorCheckName::Worker)),
        Ok(false) => checks.push(DoctorCheck::failed(
            DoctorCheckName::Worker,
            format!("Worker '{}' is not deployed", session.worker),
        )),
        Err(error) => checks.push(DoctorCheck::failed(
            DoctorCheckName::Worker,
            error.to_string(),
        )),
    }

    DoctorOutput::new(checks)
}

fn removal_output(config: &Config) -> CloudflareRemovalOutput {
    CloudflareRemovalOutput {
        provider: PROVIDER,
        stack_name: config.stack_name.clone(),
        ..Default::default()
    }
}

fn render_install(output: &Output, result: &CloudflareInstallOutput, message: &str) -> Result<()> {
    output.render(result, |out, result| {
        out.header("Cloudflare Installation");
        out.kv("Base Domain", &result.base_domain);
        out.kv("Bucket", &result.bucket_name);
        out.kv("Worker", &result.worker_name);
        out.kv("Routes", &result.routes.join(", "));
        out.kv("DNS", &result.dns_records.join(", "));
        if let Some(warning) = &result.tls_warning {
            out.warn(warning);
        }
        out.ok(message);
    })
}

fn render_removal(output: &Output, result: &CloudflareRemovalOutput) -> Result<()> {
    output.render(result, |out, result| {
        out.header("Cloudflare Removal");
        out.kv("Worker deleted", bool_text(result.worker_deleted));
        out.kv("Routes deleted", &result.routes_deleted.to_string());
        out.kv("DNS records deleted", &result.dns_records_deleted.to_string());
        if let Some(bucket) = &result.bucket_retained {
            out.warn(&format!(
                "R2 bucket '{bucket}' and all site content were retained. Use `stack teardown --confirm-data-loss` to delete them."
            ));
        } else {
            out.kv("Objects deleted", &result.objects_deleted.to_string());
            out.kv("Bucket deleted", bool_text(result.bucket_deleted));
        }
        out.ok("Done");
    })
}

fn worker_metadata(bucket: &str, base_domain: &str) -> serde_json::Value {
    json!({
        "main_module": "worker.js",
        "compatibility_date": WORKER_COMPATIBILITY_DATE,
        "bindings": [
            { "type": "r2_bucket", "name": "BUCKET", "bucket_name": bucket },
            { "type": "plain_text", "name": "BASE_DOMAIN", "text": base_domain },
        ],
    })
}

fn route_patterns(base_domain: &str) -> Vec<String> {
    vec![format!("{base_domain}/*"), format!("*.{base_domain}/*")]
}

fn dns_names(base_domain: &str) -> Vec<String> {
    vec![base_domain.to_string(), format!("*.{base_domain}")]
}

fn ownership_comment(stack_name: &str) -> String {
    format!("shimesu:{stack_name}")
}

/// Universal SSL covers only `zone` and `*.zone`; a deeper base domain needs its own certificate.
fn tls_warning(
    base_domain: &str,
    zone_name: &str,
    packs: Result<Vec<CertificatePack>>,
) -> Option<String> {
    if base_domain == zone_name {
        return None;
    }
    let wildcard = format!("*.{base_domain}");
    match packs {
        Ok(packs)
            if packs
                .iter()
                .any(|pack| pack.status != "deleted" && pack.hosts.contains(&wildcard)) =>
        {
            None
        }
        Ok(_) => Some(format!(
            "No edge certificate covers '{wildcard}'. Free Universal SSL only covers '{zone_name}' and '*.{zone_name}'. Order an advanced certificate for '{base_domain}' and '{wildcard}' (Advanced Certificate Manager), or use the zone apex as the base domain."
        )),
        Err(error) => Some(format!(
            "Could not verify that an edge certificate covers '{wildcard}': {error}"
        )),
    }
}

/// R2 bucket names allow 3-63 lowercase letters, digits, and hyphens; `-content` is appended.
fn validate_stack_name(stack_name: &str) -> Result<()> {
    let valid = (1..=55).contains(&stack_name.len())
        && stack_name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !stack_name.starts_with('-');
    if valid {
        Ok(())
    } else {
        Err(ShimesuError::Validation(
            "Cloudflare installation names (--stack) must be 1-55 lowercase letters, digits, or hyphens".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pack(hosts: &[&str]) -> CertificatePack {
        CertificatePack {
            hosts: hosts.iter().map(|host| host.to_string()).collect(),
            status: "active".to_string(),
        }
    }

    #[test]
    fn zone_apex_needs_no_extra_certificate() {
        assert_eq!(tls_warning("example.com", "example.com", Ok(vec![])), None);
    }

    #[test]
    fn subdomain_base_requires_matching_wildcard_certificate() {
        let universal = vec![pack(&["example.com", "*.example.com"])];
        let warning = tls_warning("static.example.com", "example.com", Ok(universal));
        assert!(warning.is_some_and(|w| w.contains("*.static.example.com")));

        let advanced = vec![pack(&["static.example.com", "*.static.example.com"])];
        assert_eq!(
            tls_warning("static.example.com", "example.com", Ok(advanced)),
            None
        );

        let unknown = tls_warning(
            "static.example.com",
            "example.com",
            Err(ShimesuError::Generic("denied".into())),
        );
        assert!(unknown.is_some_and(|w| w.contains("Could not verify")));
    }

    #[test]
    fn routes_and_dns_cover_base_and_wildcard() {
        assert_eq!(
            route_patterns("static.example.com"),
            vec!["static.example.com/*", "*.static.example.com/*"]
        );
        assert_eq!(
            dns_names("static.example.com"),
            vec!["static.example.com", "*.static.example.com"]
        );
        assert_eq!(ownership_comment("shimesu"), "shimesu:shimesu");
    }

    #[test]
    fn worker_metadata_binds_bucket_and_base_domain() {
        let metadata = worker_metadata("shimesu-content", "static.example.com");
        assert_eq!(metadata["main_module"], "worker.js");
        assert_eq!(metadata["bindings"][0]["bucket_name"], "shimesu-content");
        assert_eq!(metadata["bindings"][1]["text"], "static.example.com");
        assert!(WORKER_SOURCE.contains("env.BUCKET"));
        assert!(WORKER_SOURCE.contains("env.BASE_DOMAIN"));
    }

    #[test]
    fn stack_name_must_fit_r2_bucket_rules() {
        assert!(validate_stack_name("shimesu").is_ok());
        assert!(validate_stack_name("Shimesu").is_err());
        assert!(validate_stack_name("-x").is_err());
        assert!(validate_stack_name(&"a".repeat(56)).is_err());
    }
}
