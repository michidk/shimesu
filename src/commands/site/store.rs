//! Site metadata store boundary (`SiteStore`) and its DynamoDB implementation.

use crate::commands::aws_error::{map_sdk_error, map_site_delete_sdk_error};
use crate::commands::support::parse_optional_i64;
use crate::error::{Result, ShimesuError};
use aws_sdk_dynamodb::types::AttributeValue;
use aws_sdk_dynamodb::Client as DynamoClient;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

type DynamoItem = HashMap<String, AttributeValue>;

/// Provider-neutral stored site record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SiteRecord {
    pub slug: String,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub deployment_id: Option<String>,
    #[serde(default)]
    pub file_count: Option<i64>,
    #[serde(default)]
    pub total_bytes: Option<i64>,
}

impl SiteRecord {
    /// Applies a deployment, keeping `created_at` from an existing record.
    pub(crate) fn upserted(existing: Option<Self>, upsert: &SiteUpsert<'_>) -> Self {
        Self {
            slug: upsert.slug.to_string(),
            created_at: existing
                .map(|record| record.created_at)
                .unwrap_or_else(|| upsert.updated_at.to_string()),
            updated_at: upsert.updated_at.to_string(),
            deployment_id: Some(upsert.deployment_id.to_string()),
            file_count: i64::try_from(upsert.file_count).ok(),
            total_bytes: i64::try_from(upsert.total_bytes).ok(),
        }
    }
}

/// Parses a DynamoDB item; `None` when required attributes are missing.
pub(crate) fn record_from_item(item: &DynamoItem) -> Option<SiteRecord> {
    let string = |key: &str| item.get(key).and_then(|value| value.as_s().ok()).cloned();
    Some(SiteRecord {
        slug: string("slug")?,
        created_at: string("created_at")?,
        updated_at: string("updated_at")?,
        deployment_id: string("deployment_id"),
        file_count: parse_optional_i64(item, "file_count"),
        total_bytes: parse_optional_i64(item, "total_bytes"),
    })
}

pub(crate) struct SiteUpsert<'a> {
    pub slug: &'a str,
    pub deployment_id: &'a str,
    pub updated_at: &'a str,
    pub url: &'a str,
    pub file_count: usize,
    pub total_bytes: u64,
}

pub(crate) trait SiteStore: Sync {
    async fn site_exists(&self, slug: &str) -> Result<bool>;
    async fn record_deployment(&self, upsert: &SiteUpsert<'_>) -> Result<()>;
    /// Errors when the stored record exists but is malformed.
    async fn fetch_site(&self, slug: &str) -> Result<Option<SiteRecord>>;
    /// Malformed records are skipped.
    async fn scan_sites(&self) -> Result<Vec<SiteRecord>>;
    async fn delete_site(&self, slug: &str) -> Result<()>;
}

pub(crate) struct DynamoSiteStore {
    client: DynamoClient,
    table_name: String,
}

impl DynamoSiteStore {
    pub(crate) fn new(client: DynamoClient, table_name: String) -> Self {
        Self { client, table_name }
    }
}

impl SiteStore for DynamoSiteStore {
    async fn site_exists(&self, slug: &str) -> Result<bool> {
        let response = self
            .client
            .get_item()
            .table_name(&self.table_name)
            .key("slug", AttributeValue::S(slug.to_string()))
            .projection_expression("slug")
            .send()
            .await
            .map_err(|error| map_sdk_error("Failed to inspect site before publish", &error))?;
        Ok(response.item().is_some())
    }

    async fn record_deployment(&self, upsert: &SiteUpsert<'_>) -> Result<()> {
        self.client
            .update_item()
            .table_name(&self.table_name)
            .key("slug", AttributeValue::S(upsert.slug.to_string()))
            .update_expression(
                "SET created_at = if_not_exists(created_at, :now), updated_at = :now, deployment_id = :deployment_id, #url = :url, file_count = :file_count, total_bytes = :total_bytes",
            )
            .expression_attribute_names("#url", "url")
            .expression_attribute_values(":now", AttributeValue::S(upsert.updated_at.to_string()))
            .expression_attribute_values(
                ":deployment_id",
                AttributeValue::S(upsert.deployment_id.to_string()),
            )
            .expression_attribute_values(":url", AttributeValue::S(upsert.url.to_string()))
            .expression_attribute_values(
                ":file_count",
                AttributeValue::N(upsert.file_count.to_string()),
            )
            .expression_attribute_values(
                ":total_bytes",
                AttributeValue::N(upsert.total_bytes.to_string()),
            )
            .send()
            .await
            .map_err(|error| map_sdk_error("Failed to update site metadata", &error))?;
        Ok(())
    }

    async fn fetch_site(&self, slug: &str) -> Result<Option<SiteRecord>> {
        let response = self
            .client
            .get_item()
            .table_name(&self.table_name)
            .key("slug", AttributeValue::S(slug.to_string()))
            .send()
            .await
            .map_err(|error| map_sdk_error("Failed to inspect site", &error))?;
        response
            .item()
            .map(|item| {
                record_from_item(item).ok_or_else(|| {
                    ShimesuError::Generic(format!("Site '{slug}' record is malformed"))
                })
            })
            .transpose()
    }

    async fn scan_sites(&self) -> Result<Vec<SiteRecord>> {
        let mut items = Vec::new();
        let mut exclusive_start_key: Option<DynamoItem> = None;
        loop {
            let response = self
                .client
                .scan()
                .table_name(&self.table_name)
                .set_exclusive_start_key(exclusive_start_key)
                .send()
                .await
                .map_err(|error| map_sdk_error("Failed to scan sites", &error))?;
            items.extend(response.items().iter().filter_map(record_from_item));
            exclusive_start_key = response.last_evaluated_key().cloned();
            if exclusive_start_key.is_none() {
                return Ok(items);
            }
        }
    }

    async fn delete_site(&self, slug: &str) -> Result<()> {
        self.client
            .delete_item()
            .table_name(&self.table_name)
            .key("slug", AttributeValue::S(slug.to_string()))
            .condition_expression("attribute_exists(slug)")
            .send()
            .await
            .map_err(|error| map_site_delete_sdk_error(slug, &error))?;
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    #[derive(Default)]
    pub(crate) struct FakeSiteStore {
        pub items: Mutex<BTreeMap<String, SiteRecord>>,
    }

    impl FakeSiteStore {
        pub(crate) fn with_records(records: Vec<SiteRecord>) -> Self {
            let store = Self::default();
            store.items.lock().expect("fake lock").extend(
                records
                    .into_iter()
                    .map(|record| (record.slug.clone(), record)),
            );
            store
        }
    }

    impl SiteStore for FakeSiteStore {
        async fn site_exists(&self, slug: &str) -> Result<bool> {
            Ok(self.items.lock().expect("fake lock").contains_key(slug))
        }

        async fn record_deployment(&self, upsert: &SiteUpsert<'_>) -> Result<()> {
            let mut items = self.items.lock().expect("fake lock");
            let record = SiteRecord::upserted(items.get(upsert.slug).cloned(), upsert);
            items.insert(record.slug.clone(), record);
            Ok(())
        }

        async fn fetch_site(&self, slug: &str) -> Result<Option<SiteRecord>> {
            Ok(self.items.lock().expect("fake lock").get(slug).cloned())
        }

        async fn scan_sites(&self) -> Result<Vec<SiteRecord>> {
            Ok(self
                .items
                .lock()
                .expect("fake lock")
                .values()
                .cloned()
                .collect())
        }

        async fn delete_site(&self, slug: &str) -> Result<()> {
            match self.items.lock().expect("fake lock").remove(slug) {
                Some(_) => Ok(()),
                None => Err(ShimesuError::NotFound(format!("Site '{slug}' not found"))),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn upsert<'a>(updated_at: &'a str) -> SiteUpsert<'a> {
        SiteUpsert {
            slug: "demo",
            deployment_id: "01DEPLOY",
            updated_at,
            url: "https://demo.example.com",
            file_count: 3,
            total_bytes: 42,
        }
    }

    #[test]
    fn record_from_item_parses_attributes_and_rejects_missing_fields() {
        let item = DynamoItem::from([
            ("slug".to_string(), AttributeValue::S("demo".into())),
            ("created_at".to_string(), AttributeValue::S("t1".into())),
            ("updated_at".to_string(), AttributeValue::S("t2".into())),
            ("file_count".to_string(), AttributeValue::N("42".into())),
        ]);

        let record = record_from_item(&item).expect("record should parse");
        assert_eq!(record.slug, "demo");
        assert_eq!(record.file_count, Some(42));
        assert_eq!(record.deployment_id, None);

        let malformed = DynamoItem::from([("slug".to_string(), AttributeValue::S("x".into()))]);
        assert!(record_from_item(&malformed).is_none());
    }

    #[test]
    fn upserted_keeps_original_created_at() {
        let first = SiteRecord::upserted(None, &upsert("t1"));
        assert_eq!(first.created_at, "t1");

        let second = SiteRecord::upserted(Some(first), &upsert("t2"));
        assert_eq!(second.created_at, "t1");
        assert_eq!(second.updated_at, "t2");
        assert_eq!(second.file_count, Some(3));
    }
}
