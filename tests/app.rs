//! The provider, `disk()`, `fake()` and the in-memory disk, in a real Laravel Rust test app.

use std::collections::BTreeMap;
use std::time::Duration;

use futures_util::TryStreamExt;
use laravel::foundation::ApplicationBuilder;
use laravel::testing::prelude::*;
use laravel_azure_storage::{
    AzureDiskConfig, AzureStorageServiceProvider, NotFound, PutOptions, TemporaryUrlOptions,
    Visibility,
};

fn configure() -> ApplicationBuilder {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(|providers| {
            providers.add(
                AzureStorageServiceProvider::new().disk(
                    "cdn",
                    AzureDiskConfig::shared_key("acme", "a2V5")
                        .container("media")
                        .url("https://cdn.example.com")
                        .prefix("site"),
                ),
            );
        })
        .with_envs([
            (
                "AZURE_STORAGE_CONNECTION_STRING",
                "UseDevelopmentStorage=true",
            ),
            ("AZURE_STORAGE_CONTAINER", "uploads"),
        ])
}

fn create() -> Application {
    configure().create()
}

#[laravel::test(app = create)]
async fn env_disk_is_configured(_app: Application) {
    let disk = laravel_azure_storage::disk("azure").await.unwrap();
    let config = disk.config().unwrap();
    assert_eq!(config.container, "uploads");
    assert_eq!(config.account, "devstoreaccount1");
    assert_eq!(
        disk.url("a b.txt").unwrap(),
        "http://127.0.0.1:10000/devstoreaccount1/uploads/a%20b.txt"
    );
}

#[laravel::test(app = create)]
async fn named_disk_uses_cdn_and_prefix(_app: Application) {
    let disk = laravel_azure_storage::disk("cdn").await.unwrap();
    assert_eq!(
        disk.url("img/1.png").unwrap(),
        "https://cdn.example.com/site/img/1.png"
    );
    let signed = disk
        .temporary_url("img/1.png", Duration::from_secs(60))
        .await
        .unwrap();
    assert!(
        signed.starts_with("https://acme.blob.core.windows.net/media/site/img/1.png?sv="),
        "{signed}"
    );
    assert!(signed.contains("&sp=r&") && signed.contains("&sig="));
    let upload = disk
        .temporary_upload_url("img/2.png", Duration::from_secs(60))
        .await
        .unwrap();
    assert!(upload.url.contains("sp=cw"));
    assert_eq!(
        upload.headers[0],
        ("x-ms-blob-type".to_owned(), "BlockBlob".to_owned())
    );
    assert!(laravel_azure_storage::disk("nope").await.is_err());
}

fn create_unconfigured() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(|p| {
            p.add(AzureStorageServiceProvider::new());
        })
        .create()
}

#[laravel::test(app = create_unconfigured)]
async fn missing_config_explains_itself(_app: Application) {
    let error = laravel_azure_storage::disk("azure").await.unwrap_err();
    assert!(
        error
            .to_string()
            .contains("AZURE_STORAGE_CONNECTION_STRING"),
        "{error}"
    );
}

#[laravel::test(app = create)]
async fn fake_disk_does_everything(_app: Application) {
    let disk = laravel_azure_storage::fake("azure").await.unwrap();
    assert!(
        laravel_azure_storage::disk("azure")
            .await
            .unwrap()
            .is_fake()
    );

    disk.put("docs/a.txt", "hello").await.unwrap();
    disk.put_with(
        "docs/sub/b.json",
        r#"{"n":1}"#,
        &PutOptions::new()
            .meta("Owner", "42")
            .tag("kind", "json")
            .cache_control("no-cache"),
    )
    .await
    .unwrap();
    disk.assert_exists("docs/a.txt").await;
    disk.assert_missing("docs/zzz").await;
    assert_eq!(disk.get("docs/a.txt").await.unwrap(), "hello");
    assert_eq!(
        disk.json::<serde_json::Value>("docs/sub/b.json")
            .await
            .unwrap()["n"],
        1
    );
    assert_eq!(disk.size("docs/a.txt").await.unwrap(), 5);
    assert_eq!(
        disk.mime_type("docs/a.txt").await.unwrap().as_deref(),
        Some("text/plain")
    );
    let meta = disk.metadata("docs/sub/b.json").await.unwrap();
    assert_eq!(meta.metadata.get("owner").map(String::as_str), Some("42"));
    assert_eq!(meta.cache_control.as_deref(), Some("no-cache"));
    assert!(disk.checksum("docs/a.txt").await.unwrap().is_some());
    assert_eq!(
        disk.tags("docs/sub/b.json")
            .await
            .unwrap()
            .get("kind")
            .map(String::as_str),
        Some("json")
    );

    assert!(!disk.put_if_absent("docs/a.txt", "other").await.unwrap());
    assert!(disk.put_if_absent("docs/c.txt", "new").await.unwrap());

    let mut range = disk.read_range("docs/a.txt", 1, Some(3)).await.unwrap();
    assert_eq!(range.stream.try_next().await.unwrap().unwrap(), "ell");

    let files: Vec<String> = disk.files("docs").try_collect().await.unwrap();
    assert_eq!(files, ["docs/a.txt", "docs/c.txt"]);
    let all: Vec<String> = disk.all_files("docs").try_collect().await.unwrap();
    assert_eq!(all.len(), 3);
    let dirs: Vec<String> = disk.directories("docs").try_collect().await.unwrap();
    assert_eq!(dirs, ["docs/sub"]);
    let all_dirs: Vec<String> = disk.all_directories("").try_collect().await.unwrap();
    assert_eq!(all_dirs, ["docs", "docs/sub"]);
    assert!(disk.directory_exists("docs/sub").await.unwrap());

    disk.copy("docs/a.txt", "copy/a.txt").await.unwrap();
    disk.move_to("docs/c.txt", "moved/c.txt").await.unwrap();
    disk.assert_missing("docs/c.txt").await;
    assert_eq!(disk.get("moved/c.txt").await.unwrap(), "new");

    let mut m = BTreeMap::new();
    m.insert("x".to_owned(), "y".to_owned());
    disk.set_metadata("copy/a.txt", &m).await.unwrap();
    disk.set_tier("copy/a.txt", "Cool").await.unwrap();
    assert_eq!(
        disk.metadata("copy/a.txt")
            .await
            .unwrap()
            .access_tier
            .as_deref(),
        Some("Cool")
    );

    assert_eq!(disk.visibility().await.unwrap(), Visibility::Private);
    disk.set_visibility(Visibility::Public).await.unwrap();
    assert_eq!(disk.visibility().await.unwrap(), Visibility::Public);

    let link = disk
        .temporary_url_with(
            "copy/a.txt",
            Duration::from_secs(60),
            &TemporaryUrlOptions {
                download_as: Some("a.txt".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(link.contains("fake=1"));

    let response = disk
        .download("copy/a.txt", Some("report.txt"))
        .await
        .unwrap();
    assert_eq!(
        response.headers()["content-disposition"],
        "attachment; filename=\"report.txt\""
    );

    disk.delete_directory("docs").await.unwrap();
    assert!(!disk.directory_exists("docs").await.unwrap());
    disk.delete("never/there").await.unwrap();
    assert!(disk.get("never/there").await.unwrap_err().is::<NotFound>());
    assert!(disk.put("../x", "x").await.is_err());
    assert!(disk.get_with_limit("copy/a.txt", 2).await.is_err());
}

#[laravel::test(app = create)]
async fn streams_to_and_from_laravel_disks(_app: Application) {
    let azure = laravel_azure_storage::fake("azure").await.unwrap();
    let local = laravel::storage::fake("local").unwrap();
    local.put("in.txt", "from local").await.unwrap();
    azure.copy_from_disk(&local, "in.txt").await.unwrap();
    assert_eq!(azure.get("in.txt").await.unwrap(), "from local");
    azure.put("out.txt", "from azure").await.unwrap();
    azure.copy_to_disk(&local, "out.txt").await.unwrap();
    assert_eq!(local.get("out.txt").await.unwrap(), "from azure");
}
