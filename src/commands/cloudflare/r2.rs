//! R2 access through its S3-compatible API: client setup, installation record, site records.

use super::api::Api;
use crate::commands::aws_error::map_sdk_error;
use crate::commands::content_store::S3ContentStore;
use crate::commands::data_plane::DataPlane;
use crate::commands::site::store::{SiteRecord, SiteStore, SiteUpsert};
use crate::config::Config;
use crate::error::{Result, ShimesuError};
use aws_sdk_s3::config::{
    BehaviorVersion, Credentials, Region, RequestChecksumCalculation, ResponseChecksumValidation,
};
use aws_sdk_s3::primitives::ByteStream;
use aws_sdk_s3::Client as S3Client;
use serde::{Deserialize, Serialize};

/// Bucket prefix for installation metadata. The Worker never serves it: it only maps hosts to
/// `_shimesu/` or to a validated slug, and slugs cannot start with `_`.
const META_PREFIX: &str = "_meta/";
const INSTALLATION_KEY: &str = "_meta/installation.json";
const SCHEMA_VERSION: u32 = 1;
pub(crate) const APPLICATION: &str = "shimesu";

pub(crate) fn bucket_name(stack_name: &str) -> String {
    format!("{stack_name}-content")
}

pub(crate) fn worker_name(stack_name: &str) -> String {
    format!("{stack_name}-router")
}

fn site_key(slug: &str) -> String {
    format!("{META_PREFIX}sites/{slug}.json")
}

/// Replaces CloudFormation outputs and ownership tags: proves which installation owns the bucket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct InstallationRecord {
    pub schema_version: u32,
    pub application: String,
    pub stack_name: String,
    pub base_domain: String,
    pub zone_id: String,
    pub created_at: String,
}

impl InstallationRecord {
    pub(crate) fn owned_by(&self, stack_name: &str) -> bool {
        self.application == APPLICATION && self.stack_name == stack_name
    }
}

#[derive(Serialize, Deserialize)]
struct StoredSiteRecord {
    schema_version: u32,
    #[serde(flatten)]
    record: SiteRecord,
}

pub(crate) fn r2_client(api: &Api, token_id: &str) -> S3Client {
    let credentials = Credentials::new(
        token_id,
        api.r2_secret_access_key(),
        None,
        None,
        "cloudflare-api-token",
    );
    let config = aws_sdk_s3::Config::builder()
        .behavior_version(BehaviorVersion::latest())
        .region(Region::new("auto"))
        .endpoint_url(format!(
            "https://{}.r2.cloudflarestorage.com",
            api.account_id
        ))
        .credentials_provider(credentials)
        // R2 rejects some of the SDK's default flexible-checksum headers.
        .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
        .response_checksum_validation(ResponseChecksumValidation::WhenRequired)
        .build();
    S3Client::from_conf(config)
}

pub(crate) async fn get_json<T: for<'de> Deserialize<'de>>(
    client: &S3Client,
    bucket: &str,
    key: &str,
) -> Result<Option<T>> {
    let response = match client.get_object().bucket(bucket).key(key).send().await {
        Ok(response) => response,
        Err(error) if error.as_service_error().is_some_and(|e| e.is_no_such_key()) => {
            return Ok(None)
        }
        Err(error) => return Err(map_sdk_error(&format!("Failed to read '{key}'"), &error)),
    };
    let bytes = response
        .body
        .collect()
        .await
        .map_err(|error| ShimesuError::Generic(format!("Failed to read '{key}': {error}")))?
        .into_bytes();
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|error| ShimesuError::Generic(format!("'{key}' is malformed: {error}")))
}

pub(crate) async fn put_json<T: Serialize>(
    client: &S3Client,
    bucket: &str,
    key: &str,
    value: &T,
) -> Result<()> {
    client
        .put_object()
        .bucket(bucket)
        .key(key)
        .content_type("application/json")
        .body(ByteStream::from(serde_json::to_vec_pretty(value)?))
        .send()
        .await
        .map_err(|error| map_sdk_error(&format!("Failed to write '{key}'"), &error))?;
    Ok(())
}

pub(crate) async fn read_installation(
    client: &S3Client,
    bucket: &str,
) -> Result<Option<InstallationRecord>> {
    get_json(client, bucket, INSTALLATION_KEY).await
}

pub(crate) async fn write_installation(
    client: &S3Client,
    bucket: &str,
    record: &InstallationRecord,
) -> Result<()> {
    put_json(client, bucket, INSTALLATION_KEY, record).await
}

pub(crate) fn new_installation_record(
    stack_name: &str,
    base_domain: &str,
    zone_id: &str,
    created_at: String,
) -> InstallationRecord {
    InstallationRecord {
        schema_version: SCHEMA_VERSION,
        application: APPLICATION.to_string(),
        stack_name: stack_name.to_string(),
        base_domain: base_domain.to_string(),
        zone_id: zone_id.to_string(),
        created_at,
    }
}

/// Site records stored as one JSON object per site in the content bucket.
pub(crate) struct R2SiteStore {
    client: S3Client,
    bucket: String,
}

impl SiteStore for R2SiteStore {
    async fn site_exists(&self, slug: &str) -> Result<bool> {
        match self
            .client
            .head_object()
            .bucket(&self.bucket)
            .key(site_key(slug))
            .send()
            .await
        {
            Ok(_) => Ok(true),
            Err(error) if error.as_service_error().is_some_and(|e| e.is_not_found()) => Ok(false),
            Err(error) => Err(map_sdk_error(
                "Failed to inspect site before publish",
                &error,
            )),
        }
    }

    // shortcut: read-modify-write is not atomic (DynamoDB's update is); fine for one operator.
    async fn record_deployment(&self, upsert: &SiteUpsert<'_>) -> Result<()> {
        let existing = self.fetch_site(upsert.slug).await?;
        let stored = StoredSiteRecord {
            schema_version: SCHEMA_VERSION,
            record: SiteRecord::upserted(existing, upsert),
        };
        put_json(&self.client, &self.bucket, &site_key(upsert.slug), &stored).await
    }

    async fn fetch_site(&self, slug: &str) -> Result<Option<SiteRecord>> {
        let stored: Option<StoredSiteRecord> =
            get_json(&self.client, &self.bucket, &site_key(slug)).await?;
        Ok(stored.map(|stored| stored.record))
    }

    async fn scan_sites(&self) -> Result<Vec<SiteRecord>> {
        let mut records = Vec::new();
        let mut continuation_token = None;
        loop {
            let response = self
                .client
                .list_objects_v2()
                .bucket(&self.bucket)
                .prefix(format!("{META_PREFIX}sites/"))
                .set_continuation_token(continuation_token)
                .send()
                .await
                .map_err(|error| map_sdk_error("Failed to list sites", &error))?;
            for key in response.contents().iter().filter_map(|object| object.key()) {
                // Malformed records are skipped, matching the DynamoDB scan.
                if let Ok(Some(stored)) =
                    get_json::<StoredSiteRecord>(&self.client, &self.bucket, key).await
                {
                    records.push(stored.record);
                }
            }
            continuation_token = response.next_continuation_token().map(ToOwned::to_owned);
            if continuation_token.is_none() {
                return Ok(records);
            }
        }
    }

    async fn delete_site(&self, slug: &str) -> Result<()> {
        if !self.site_exists(slug).await? {
            return Err(ShimesuError::NotFound(format!("Site '{slug}' not found")));
        }
        self.client
            .delete_object()
            .bucket(&self.bucket)
            .key(site_key(slug))
            .send()
            .await
            .map_err(|error| map_sdk_error("Failed to delete site metadata", &error))?;
        Ok(())
    }
}

/// R2 for files and records; the Worker reads R2 directly, so there is no edge cache to purge.
pub(crate) struct CloudflareDataPlane {
    base_domain: String,
    content: S3ContentStore,
    sites: R2SiteStore,
}

impl CloudflareDataPlane {
    pub(crate) async fn load(config: &Config) -> Result<Self> {
        let api = Api::from_config(config)?;
        let token = api.verify_token().await?;
        let client = r2_client(&api, &token.id);
        let bucket = bucket_name(&config.stack_name);
        let installation = read_installation(&client, &bucket)
            .await?
            .filter(|record| record.owned_by(&config.stack_name))
            .ok_or_else(|| {
                ShimesuError::NotFound(format!(
                    "No Cloudflare installation '{}' found. Run `shimesu --provider cloudflare stack init --domain <domain>` first.",
                    config.stack_name
                ))
            })?;
        Ok(Self {
            base_domain: installation.base_domain,
            content: S3ContentStore::new(client.clone(), bucket.clone()),
            sites: R2SiteStore { client, bucket },
        })
    }
}

impl DataPlane for CloudflareDataPlane {
    type Content = S3ContentStore;
    type Sites = R2SiteStore;

    fn base_domain(&self) -> &str {
        &self.base_domain
    }

    fn content(&self) -> &S3ContentStore {
        &self.content
    }

    fn sites(&self) -> &R2SiteStore {
        &self.sites
    }

    async fn invalidate(&self, _slug: &str, _caller_reference: &str) -> Result<Option<String>> {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resource_names_derive_from_stack_name() {
        assert_eq!(bucket_name("shimesu"), "shimesu-content");
        assert_eq!(worker_name("shimesu"), "shimesu-router");
        assert_eq!(site_key("docs"), "_meta/sites/docs.json");
    }

    #[test]
    fn meta_prefix_cannot_collide_with_site_or_landing_prefixes() {
        assert!(crate::core::validate_slug("_meta").is_err());
        assert!(!META_PREFIX.starts_with("_shimesu"));
    }

    #[test]
    fn installation_ownership_requires_application_and_stack() {
        let record = new_installation_record("shimesu", "static.example.com", "zone", "t".into());
        assert!(record.owned_by("shimesu"));
        assert!(!record.owned_by("other"));

        let foreign = InstallationRecord {
            application: "something-else".into(),
            ..record
        };
        assert!(!foreign.owned_by("shimesu"));
    }

    #[test]
    fn stored_site_record_is_versioned_flat_json() {
        let stored = StoredSiteRecord {
            schema_version: SCHEMA_VERSION,
            record: SiteRecord {
                slug: "docs".into(),
                created_at: "t1".into(),
                updated_at: "t2".into(),
                deployment_id: Some("01D".into()),
                file_count: Some(2),
                total_bytes: Some(10),
            },
        };
        let json = serde_json::to_value(&stored).expect("serialize");
        assert_eq!(json["schema_version"], 1);
        assert_eq!(json["slug"], "docs");

        let back: StoredSiteRecord = serde_json::from_value(json).expect("deserialize");
        assert_eq!(back.record.file_count, Some(2));
    }
}
