//! `site list` command: lists all site records.

use crate::cli::Output;
use crate::commands::cloudflare::CloudflareDataPlane;
use crate::commands::data_plane::{AwsDataPlane, DataPlane};
use crate::commands::site::record::{site_from_record, Site};
use crate::commands::site::store::SiteStore;
use crate::config::{Config, Provider};
use crate::error::Result;
use serde::Serialize;

#[derive(Serialize)]
pub struct SiteListOutput {
    pub sites: Vec<Site>,
    pub count: usize,
}

async fn collect_sites<S: SiteStore>(store: &S, base_domain: &str) -> Result<Vec<Site>> {
    let mut sites: Vec<Site> = store
        .scan_sites()
        .await?
        .into_iter()
        .map(|record| site_from_record(record, base_domain))
        .collect();
    sites.sort_by(|left, right| left.slug.cmp(&right.slug));
    Ok(sites)
}

async fn list_sites<P: DataPlane>(plane: &P) -> Result<Vec<Site>> {
    collect_sites(plane.sites(), plane.base_domain()).await
}

fn site_summary(site: &Site) -> String {
    let file_count = site
        .file_count
        .map_or_else(|| "?".to_string(), |count| count.to_string());
    format!(
        "{}  ({} file(s), updated {})",
        site.url, file_count, site.updated_at
    )
}

pub async fn run_list(config: &Config, output: &Output) -> Result<()> {
    output.progress("Fetching sites...");

    let sites = match config.provider {
        Provider::Aws => list_sites(&AwsDataPlane::load(config).await?).await?,
        Provider::Cloudflare => list_sites(&CloudflareDataPlane::load(config).await?).await?,
    };

    let list_output = SiteListOutput {
        count: sites.len(),
        sites,
    };

    output.render(&list_output, |out, list| {
        out.header("Sites");
        if list.sites.is_empty() {
            out.warn("No sites found");
        } else {
            for site in &list.sites {
                out.kv(&site.slug, &site_summary(site));
            }
            out.ok(&format!("{} site(s) found", list.count));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::{collect_sites, site_summary};
    use crate::commands::site::store::testing::FakeSiteStore;
    use crate::commands::site::store::SiteRecord;

    fn record(slug: &str) -> SiteRecord {
        SiteRecord {
            slug: slug.to_string(),
            created_at: "2026-07-19T12:00:00Z".to_string(),
            updated_at: "2026-07-19T12:05:00Z".to_string(),
            deployment_id: None,
            file_count: Some(3),
            total_bytes: None,
        }
    }

    #[tokio::test]
    async fn collect_sites_sorts_by_slug() {
        let store = FakeSiteStore::with_records(vec![record("zeta"), record("alpha")]);

        let sites = collect_sites(&store, "example.com")
            .await
            .expect("collect should succeed");

        let slugs: Vec<&str> = sites.iter().map(|site| site.slug.as_str()).collect();
        assert_eq!(slugs, vec!["alpha", "zeta"]);
        assert_eq!(sites[0].url, "https://alpha.example.com");
    }

    #[tokio::test]
    async fn site_summary_surfaces_file_count_and_updated_at() {
        let store = FakeSiteStore::with_records(vec![record("demo")]);
        let sites = collect_sites(&store, "example.com")
            .await
            .expect("collect should succeed");

        let summary = site_summary(&sites[0]);

        assert!(summary.contains("3 file(s)"));
        assert!(summary.contains("updated 2026-07-19T12:05:00Z"));
        assert!(summary.contains("https://demo.example.com"));
    }
}
