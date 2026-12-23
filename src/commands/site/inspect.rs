//! `site inspect` command: shows one site record.

use crate::cli::Output;
use crate::commands::cloudflare::CloudflareDataPlane;
use crate::commands::data_plane::{AwsDataPlane, DataPlane};
use crate::commands::site::record::{site_from_record, Site};
use crate::commands::site::store::{SiteRecord, SiteStore};
use crate::config::{Config, Provider};
use crate::core::{normalize_slug, validate_slug};
use crate::error::{Result, ShimesuError};

fn site_from_lookup(record: Option<SiteRecord>, base_domain: &str, slug: &str) -> Result<Site> {
    record
        .map(|record| site_from_record(record, base_domain))
        .ok_or_else(|| ShimesuError::NotFound(format!("Site '{slug}' not found")))
}

async fn inspect_site<P: DataPlane>(plane: &P, slug: &str) -> Result<Site> {
    let record = plane.sites().fetch_site(slug).await?;
    site_from_lookup(record, plane.base_domain(), slug)
}

pub async fn run_inspect(config: &Config, output: &Output, slug: &str) -> Result<()> {
    let slug = normalize_slug(slug);
    let slug = slug.as_str();
    validate_slug(slug)?;
    output.progress(&format!("Inspecting site '{slug}'..."));

    let site = match config.provider {
        Provider::Aws => inspect_site(&AwsDataPlane::load(config).await?, slug).await?,
        Provider::Cloudflare => {
            inspect_site(&CloudflareDataPlane::load(config).await?, slug).await?
        }
    };

    output.render(&site, |out, site| {
        out.header("Site");
        out.kv("Slug", &site.slug);
        out.kv("URL", &site.url);
        out.kv("Created", &site.created_at);
        out.kv("Updated", &site.updated_at);
        if let Some(deployment_id) = &site.deployment_id {
            out.kv("Deployment", deployment_id);
        }
        if let Some(file_count) = site.file_count {
            out.kv("File Count", &file_count.to_string());
        }
        if let Some(total_bytes) = site.total_bytes {
            out.kv("Total Bytes", &total_bytes.to_string());
        }
        out.ok(&format!("Loaded site '{}'", site.slug));
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn site_from_lookup_returns_not_found_when_record_is_missing() {
        let result = site_from_lookup(None, "example.com", "demo");

        assert!(matches!(result, Err(ShimesuError::NotFound(message)) if message.contains("demo")));
    }

    #[test]
    fn site_from_lookup_builds_url_for_present_record() {
        let record = SiteRecord {
            slug: "demo".to_string(),
            created_at: "2026-07-19T12:00:00Z".to_string(),
            updated_at: "2026-07-19T12:05:00Z".to_string(),
            deployment_id: None,
            file_count: None,
            total_bytes: None,
        };

        let site = site_from_lookup(Some(record), "example.com", "demo")
            .unwrap_or_else(|error| panic!("expected site lookup to parse: {error}"));

        assert_eq!(site.url, "https://demo.example.com");
        assert_eq!(site.slug, "demo");
    }
}
