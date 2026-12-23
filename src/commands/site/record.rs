//! Site output model built from a stored `SiteRecord`.

use crate::commands::site::store::SiteRecord;
use serde::Serialize;

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct Site {
    pub slug: String,
    pub url: String,
    pub created_at: String,
    pub updated_at: String,
    pub deployment_id: Option<String>,
    pub file_count: Option<i64>,
    pub total_bytes: Option<i64>,
}

pub(crate) fn site_from_record(record: SiteRecord, base_domain: &str) -> Site {
    Site {
        url: format!("https://{}.{base_domain}", record.slug),
        slug: record.slug,
        created_at: record.created_at,
        updated_at: record.updated_at,
        deployment_id: record.deployment_id,
        file_count: record.file_count,
        total_bytes: record.total_bytes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn site_from_record_builds_site_url_and_stats() {
        let record = SiteRecord {
            slug: "demo".to_string(),
            created_at: "2026-07-19T12:00:00Z".to_string(),
            updated_at: "2026-07-19T12:05:00Z".to_string(),
            deployment_id: Some("01J0123456789ABCDEFGHJKMNP".to_string()),
            file_count: Some(42),
            total_bytes: Some(1024),
        };

        let site = site_from_record(record, "example.com");

        assert_eq!(site.slug, "demo");
        assert_eq!(site.url, "https://demo.example.com");
        assert_eq!(site.file_count, Some(42));
        assert_eq!(site.total_bytes, Some(1024));
    }
}
