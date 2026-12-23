use super::{publish, run_publish};
use crate::cli::{Output, OutputFormat};
use crate::commands::data_plane::testing::FakeDataPlane;
use crate::commands::publish::inputs::prepare_deployment;
use crate::commands::site::store::SiteStore;
use crate::config::{Config, Provider};

#[test]
fn publish_command_exports_run_handler() {
    let _ = run_publish;
}

fn test_config() -> Config {
    Config {
        stack_name: "shimesu".to_string(),
        region: None,
        profile: None,
        provider: Provider::Aws,
        account_id: None,
        json: true,
        yes: true,
    }
}

#[tokio::test]
async fn publish_uploads_records_and_invalidates_through_the_data_plane() {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("report.html");
    std::fs::write(&file, "<h1>hi</h1>").expect("write file");
    let prepared = prepare_deployment(&file, None).expect("prepare");
    let plane = FakeDataPlane::default();

    publish(
        &plane,
        &test_config(),
        &Output::new(OutputFormat::Json),
        prepared,
    )
    .await
    .expect("publish should succeed");

    assert!(plane
        .content
        .keys()
        .contains(&"report/index.html".to_string()));
    let record = plane
        .sites
        .fetch_site("report")
        .await
        .expect("fetch")
        .expect("record should exist");
    assert_eq!(record.file_count, Some(1));
    assert_eq!(*plane.invalidations.lock().expect("lock"), vec!["report"]);
}
