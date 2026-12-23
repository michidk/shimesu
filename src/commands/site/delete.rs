//! `site delete` command: removes site files, metadata, and cached edge content.

use crate::cli::{confirm, confirmation_mode, ConfirmationMode, Output};
use crate::commands::cloudflare::CloudflareDataPlane;
use crate::commands::content_store::ContentStore;
use crate::commands::data_plane::{AwsDataPlane, DataPlane};
use crate::commands::site::store::SiteStore;
use crate::commands::support::marker_key;
use crate::config::{Config, Provider};
use crate::core::{normalize_slug, validate_slug};
use crate::error::Result;
use serde::Serialize;
use ulid::Ulid;

#[derive(Serialize)]
pub struct SiteDeleteOutput {
    pub slug: String,
    pub deleted_metadata: bool,
    pub deleted_files: bool,
    pub deleted_file_count: usize,
    pub kept_files: bool,
    pub invalidation_id: Option<String>,
}

fn site_prefix(slug: &str) -> String {
    marker_key(slug)
}

async fn delete_site_files<S: ContentStore>(store: &S, slug: &str) -> Result<usize> {
    let keys = store.list_keys(&site_prefix(slug)).await?;
    store.delete_keys(&keys).await?;
    Ok(keys.len())
}

pub async fn run_delete(
    config: &Config,
    output: &Output,
    slug: &str,
    keep_files: bool,
) -> Result<()> {
    let slug = normalize_slug(slug);
    let slug = slug.as_str();
    validate_slug(slug)?;

    match confirmation_mode(
        config.yes,
        output.allows_prompts(),
        "Cannot prompt for confirmation in JSON or non-interactive mode. Use --yes to skip prompts.",
    )? {
        ConfirmationMode::Skip => {}
        ConfirmationMode::Prompt => {
            let confirmed = confirm(
                &format!(
                    "Delete site '{slug}'{}?",
                    if keep_files {
                        " (metadata only, files kept)"
                    } else {
                        " and all files under its storage prefix"
                    }
                ),
                false,
            )?;
            if !confirmed {
                output.warn("Deletion cancelled");
                return Ok(());
            }
        }
    }

    output.progress(&format!("Deleting site '{slug}'..."));
    if !keep_files {
        output.warn(
            "Delete order: objects under the site prefix are removed first, then metadata. If the metadata delete fails, partial cleanup may require manual repair.",
        );
    }

    let delete_output = match config.provider {
        Provider::Aws => delete_site(&AwsDataPlane::load(config).await?, slug, keep_files).await?,
        Provider::Cloudflare => {
            delete_site(&CloudflareDataPlane::load(config).await?, slug, keep_files).await?
        }
    };

    output.render(&delete_output, |out, deleted| {
        if deleted.kept_files {
            out.ok(&format!("Deleted site '{}' metadata only", deleted.slug));
        } else {
            out.ok(&format!(
                "Deleted site '{}' and {} object(s)",
                deleted.slug, deleted.deleted_file_count
            ));
            if let Some(invalidation) = &deleted.invalidation_id {
                out.kv("Invalidation", invalidation);
            }
        }
    })
}

async fn delete_site<P: DataPlane>(
    plane: &P,
    slug: &str,
    keep_files: bool,
) -> Result<SiteDeleteOutput> {
    let deleted_file_count = if keep_files {
        0
    } else {
        delete_site_files(plane.content(), slug).await?
    };

    plane.sites().delete_site(slug).await?;

    let invalidation_id = if keep_files {
        None
    } else {
        plane
            .invalidate(slug, &Ulid::generate().to_string())
            .await?
    };

    Ok(SiteDeleteOutput {
        slug: slug.to_string(),
        deleted_metadata: true,
        deleted_files: !keep_files,
        deleted_file_count,
        kept_files: keep_files,
        invalidation_id,
    })
}
#[cfg(test)]
mod tests {
    use super::*;

    use crate::commands::content_store::testing::FakeContentStore;
    use crate::commands::data_plane::testing::FakeDataPlane;
    use crate::commands::site::store::{SiteRecord, SiteStore};

    #[tokio::test]
    async fn delete_site_removes_files_record_and_invalidates() {
        let plane = FakeDataPlane::default();
        plane
            .content
            .objects
            .lock()
            .expect("lock")
            .insert("docs/index.html".to_string(), "a".to_string());
        plane.sites.items.lock().expect("lock").insert(
            "docs".to_string(),
            SiteRecord {
                slug: "docs".to_string(),
                created_at: "t".to_string(),
                updated_at: "t".to_string(),
                deployment_id: None,
                file_count: None,
                total_bytes: None,
            },
        );

        let result = delete_site(&plane, "docs", false).await.expect("delete");

        assert_eq!(result.deleted_file_count, 1);
        assert_eq!(result.invalidation_id.as_deref(), Some("INV-docs"));
        assert!(plane.content.keys().is_empty());
        assert!(!plane.sites.site_exists("docs").await.expect("exists"));
    }

    #[test]
    fn site_prefix_scopes_to_slug_directory() {
        assert_eq!(site_prefix("demo"), "demo/");
    }

    #[tokio::test]
    async fn delete_site_files_is_bounded_to_the_exact_slug_prefix() {
        let store = FakeContentStore::with_objects(&[
            ("docs/", ""),
            ("docs/index.html", "a"),
            ("docs/assets/app.js", "b"),
            ("docs-old/index.html", "keep"),
            ("other/index.html", "keep"),
        ]);

        let deleted = delete_site_files(&store, "docs")
            .await
            .expect("delete should succeed");

        assert_eq!(deleted, 3);
        assert_eq!(
            store.keys(),
            vec![
                "docs-old/index.html".to_string(),
                "other/index.html".to_string()
            ]
        );
    }

    #[test]
    fn delete_output_reports_invalidation_when_files_are_removed() {
        let output = SiteDeleteOutput {
            slug: "docs".to_string(),
            deleted_metadata: true,
            deleted_files: true,
            deleted_file_count: 3,
            kept_files: false,
            invalidation_id: Some("I2J3K4L5M6N7O8".to_string()),
        };

        let json = serde_json::to_value(&output).expect("delete output should serialize");

        assert_eq!(json["invalidation_id"], "I2J3K4L5M6N7O8");
        assert_eq!(json["deleted_file_count"], 3);
    }
}
