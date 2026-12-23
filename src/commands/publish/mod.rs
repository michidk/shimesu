//! `publish` command: uploads a file, directory, or zip archive to a site prefix.

use crate::cli::{confirm, confirmation_mode, ConfirmationMode, Output};
use crate::commands::cloudflare::CloudflareDataPlane;
use crate::commands::data_plane::{AwsDataPlane, DataPlane};
use crate::commands::publish::inputs::{prepare_deployment, PreparedDeployment};
use crate::commands::publish::sync::{sync_site_files, SyncSummary};
use crate::commands::site::store::{SiteStore, SiteUpsert};
use crate::config::{Config, Provider};
use crate::error::Result;
use chrono::Utc;
use serde::Serialize;
use std::path::Path;
use ulid::Ulid;

pub struct PublishRequest<'a> {
    path: &'a Path,
    site: Option<&'a str>,
}

impl<'a> PublishRequest<'a> {
    pub const fn new(path: &'a Path, site: Option<&'a str>) -> Self {
        Self { path, site }
    }
}

#[derive(Serialize)]
pub struct PublishOutput {
    pub slug: String,
    pub url: String,
    pub deployment_id: String,
    pub file_count: usize,
    pub total_bytes: u64,
    pub uploaded: usize,
    pub skipped: usize,
    pub deleted: usize,
    pub updated_at: String,
    /// `null` on providers without an edge cache to invalidate (Cloudflare).
    pub invalidation_id: Option<String>,
}

pub async fn run_publish(
    config: &Config,
    output: &Output,
    request: PublishRequest<'_>,
) -> Result<()> {
    let prepared = prepare_deployment(request.path, request.site)?;
    output.progress(&format!(
        "Preparing {} file(s) for site '{}'...",
        prepared.file_count(),
        prepared.slug
    ));

    match config.provider {
        Provider::Aws => {
            publish(&AwsDataPlane::load(config).await?, config, output, prepared).await
        }
        Provider::Cloudflare => {
            publish(
                &CloudflareDataPlane::load(config).await?,
                config,
                output,
                prepared,
            )
            .await
        }
    }
}

async fn publish<P: DataPlane>(
    plane: &P,
    config: &Config,
    output: &Output,
    prepared: PreparedDeployment,
) -> Result<()> {
    let site_store = plane.sites();
    if site_store.site_exists(&prepared.slug).await? {
        match confirmation_mode(
            config.yes,
            output.allows_prompts(),
            "Cannot prompt before replacing an existing site in JSON or non-interactive mode. Use --yes to continue.",
        )? {
            ConfirmationMode::Skip => {}
            ConfirmationMode::Prompt => {
                if !confirm(
                    &format!("Replace the current contents of site '{}'?", prepared.slug),
                    false,
                )? {
                    output.warn("Publish cancelled");
                    return Ok(());
                }
            }
        }
    }
    let sync = sync_site_files(plane.content(), &prepared.slug, &prepared.files, output).await?;
    let deployment_id = Ulid::generate().to_string();
    let updated_at = Utc::now().to_rfc3339();
    let url = format!("https://{}.{}", prepared.slug, plane.base_domain());
    site_store
        .record_deployment(&SiteUpsert {
            slug: &prepared.slug,
            deployment_id: &deployment_id,
            updated_at: &updated_at,
            url: &url,
            file_count: prepared.file_count(),
            total_bytes: prepared.total_bytes,
        })
        .await?;

    let invalidation_id = plane.invalidate(&prepared.slug, &deployment_id).await?;
    emit_result(
        output,
        prepared,
        sync,
        url,
        deployment_id,
        updated_at,
        invalidation_id,
    )
}

fn emit_result(
    output: &Output,
    prepared: PreparedDeployment,
    sync: SyncSummary,
    url: String,
    deployment_id: String,
    updated_at: String,
    invalidation_id: Option<String>,
) -> Result<()> {
    let file_count = prepared.file_count();
    let result = PublishOutput {
        slug: prepared.slug,
        url,
        deployment_id,
        file_count,
        total_bytes: prepared.total_bytes,
        uploaded: sync.uploaded,
        skipped: sync.skipped,
        deleted: sync.deleted,
        updated_at,
        invalidation_id,
    };
    output.render(&result, |out, published| {
        out.ok(&format!("Published site '{}'", published.slug));
        out.kv("URL", &published.url);
        out.kv("Deployment", &published.deployment_id);
        out.kv("Files", &published.file_count.to_string());
        out.kv("Uploaded", &published.uploaded.to_string());
        out.kv("Skipped", &published.skipped.to_string());
        out.kv("Deleted", &published.deleted.to_string());
    })
}

pub(crate) mod inputs;
mod sync;

#[cfg(test)]
mod tests;
