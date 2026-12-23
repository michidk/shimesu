//! Provider-neutral data plane: where site files and records live, and how edge caches refresh.
//!
//! `publish` and the `site` commands are written once against `DataPlane`; each provider
//! supplies an implementation resolved from the installation it was provisioned with.

use crate::commands::content_store::{ContentStore, S3ContentStore};
use crate::commands::site::store::{DynamoSiteStore, SiteStore};
use crate::commands::support::{invalidate_site, load_aws_sdk_config, load_stack_outputs};
use crate::config::Config;
use crate::error::Result;
use aws_sdk_cloudfront::Client as CloudFrontClient;
use aws_sdk_dynamodb::Client as DynamoClient;
use aws_sdk_s3::Client as S3Client;

pub(crate) trait DataPlane: Sync {
    type Content: ContentStore;
    type Sites: SiteStore;

    fn base_domain(&self) -> &str;
    fn content(&self) -> &Self::Content;
    fn sites(&self) -> &Self::Sites;

    /// Refreshes edge caches below `/{slug}/`. Returns the invalidation ID, or `None` when the
    /// provider serves straight from storage and has nothing to invalidate.
    async fn invalidate(&self, slug: &str, caller_reference: &str) -> Result<Option<String>>;
}

/// S3 + DynamoDB + CloudFront, discovered from the regional CloudFormation stack outputs.
pub(crate) struct AwsDataPlane {
    base_domain: String,
    content: S3ContentStore,
    sites: DynamoSiteStore,
    cloudfront: CloudFrontClient,
    distribution_id: String,
}

impl AwsDataPlane {
    pub(crate) async fn load(config: &Config) -> Result<Self> {
        let aws_config = load_aws_sdk_config(config).await;
        let outputs = load_stack_outputs(&aws_config, &config.stack_name).await?;
        Ok(Self {
            base_domain: outputs.require_base_domain()?,
            content: S3ContentStore::new(
                S3Client::new(&aws_config),
                outputs.require_bucket_name()?,
            ),
            sites: DynamoSiteStore::new(
                DynamoClient::new(&aws_config),
                outputs.require_table_name()?,
            ),
            cloudfront: CloudFrontClient::new(&aws_config),
            distribution_id: outputs.require_distribution_id()?,
        })
    }
}

impl DataPlane for AwsDataPlane {
    type Content = S3ContentStore;
    type Sites = DynamoSiteStore;

    fn base_domain(&self) -> &str {
        &self.base_domain
    }

    fn content(&self) -> &S3ContentStore {
        &self.content
    }

    fn sites(&self) -> &DynamoSiteStore {
        &self.sites
    }

    async fn invalidate(&self, slug: &str, caller_reference: &str) -> Result<Option<String>> {
        invalidate_site(
            &self.cloudfront,
            &self.distribution_id,
            slug,
            caller_reference,
        )
        .await
        .map(Some)
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use crate::commands::content_store::testing::FakeContentStore;
    use crate::commands::site::store::testing::FakeSiteStore;
    use std::sync::Mutex;

    #[derive(Default)]
    pub(crate) struct FakeDataPlane {
        pub content: FakeContentStore,
        pub sites: FakeSiteStore,
        pub invalidations: Mutex<Vec<String>>,
    }

    impl DataPlane for FakeDataPlane {
        type Content = FakeContentStore;
        type Sites = FakeSiteStore;

        fn base_domain(&self) -> &str {
            "example.com"
        }

        fn content(&self) -> &FakeContentStore {
            &self.content
        }

        fn sites(&self) -> &FakeSiteStore {
            &self.sites
        }

        async fn invalidate(&self, slug: &str, _caller_reference: &str) -> Result<Option<String>> {
            self.invalidations
                .lock()
                .expect("fake lock")
                .push(slug.to_string());
            Ok(Some(format!("INV-{slug}")))
        }
    }
}
