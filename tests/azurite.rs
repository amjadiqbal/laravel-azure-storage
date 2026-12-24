//! Every operation against a real Azurite. Skipped when Azurite isn't running, unless
//! `AZURITE_REQUIRED=1` (CI), which makes a missing Azurite fail.

use std::collections::BTreeMap;
use std::time::Duration;

use bytes::Bytes;
use futures_util::{TryStreamExt, stream};
use laravel_azure_storage::testing::Azurite;
use laravel_azure_storage::{
    AzureDisk, AzureDiskConfig, NotFound, PutOptions, TemporaryUrlOptions, Visibility,
};

async fn disk() -> Option<AzureDisk> {
    if !Azurite::is_running().await {
        assert!(
            std::env::var("AZURITE_REQUIRED").is_err(),
            "AZURITE_REQUIRED is set but Azurite isn't running at {}",
            Azurite::host()
        );
        eprintln!("Azurite isn't running; skipping");
        return None;
    }
    Some(Azurite::disk().await.unwrap())
}

#[tokio::test]
async fn read_write_metadata_listing() {
    let Some(disk) = disk().await else { return };
    disk.put("a b/ü.txt", "hello").await.unwrap();
    assert_eq!(disk.get("a b/ü.txt").await.unwrap(), "hello");
    assert!(disk.exists("a b/ü.txt").await.unwrap());
    assert!(disk.missing("nope.txt").await.unwrap());
    assert!(disk.get("nope.txt").await.unwrap_err().is::<NotFound>());

    disk.put_with(
        "docs/r.pdf",
        "%PDF",
        &PutOptions::new()
            .meta("owner", "42")
            .cache_control("max-age=60")
            .content_disposition("inline"),
    )
    .await
    .unwrap();
    let meta = disk.metadata("docs/r.pdf").await.unwrap();
    assert_eq!(meta.size, 4);
    assert_eq!(meta.content_type.as_deref(), Some("application/pdf"));
    assert_eq!(meta.metadata.get("owner").map(String::as_str), Some("42"));
    assert_eq!(meta.cache_control.as_deref(), Some("max-age=60"));
    assert!(meta.etag.is_some() && meta.last_modified.is_some());
    assert!(disk.checksum("docs/r.pdf").await.unwrap().is_some());

    let mut m = BTreeMap::new();
    m.insert("stage".to_owned(), "final".to_owned());
    disk.set_metadata("docs/r.pdf", &m).await.unwrap();
    assert_eq!(
        disk.metadata("docs/r.pdf")
            .await
            .unwrap()
            .metadata
            .get("stage")
            .map(String::as_str),
        Some("final")
    );

    disk.put("docs/sub/x.txt", "x").await.unwrap();
    let files: Vec<String> = disk.files("docs").try_collect().await.unwrap();
    assert_eq!(files, ["docs/r.pdf"]);
    let dirs: Vec<String> = disk.directories("docs").try_collect().await.unwrap();
    assert_eq!(dirs, ["docs/sub"]);
    let all: Vec<String> = disk.all_files("").try_collect().await.unwrap();
    assert_eq!(all.len(), 3);
    assert!(disk.directory_exists("docs/sub").await.unwrap());

    let mut range = disk.read_range("a b/ü.txt", 1, Some(3)).await.unwrap();
    assert_eq!(range.metadata.size, 5);
    let mut got = Vec::new();
    while let Some(chunk) = range.stream.try_next().await.unwrap() {
        got.extend_from_slice(&chunk);
    }
    assert_eq!(got, b"ell");

    disk.copy("docs/r.pdf", "copy/r.pdf").await.unwrap();
    disk.move_to("docs/sub/x.txt", "moved/x.txt").await.unwrap();
    assert!(disk.missing("docs/sub/x.txt").await.unwrap());
    assert_eq!(disk.get("copy/r.pdf").await.unwrap(), "%PDF");

    assert!(!disk.put_if_absent("copy/r.pdf", "again").await.unwrap());
    assert!(disk.put_if_absent("fresh.txt", "new").await.unwrap());

    disk.delete_directory("docs").await.unwrap();
    assert!(!disk.directory_exists("docs").await.unwrap());
    disk.delete("never.txt").await.unwrap();
    disk.delete_container().await.unwrap();
}

#[tokio::test]
async fn block_upload_with_parallel_blocks() {
    let Some(disk) = disk().await else { return };
    let name = disk.config().unwrap().container.clone();
    let blocks =
        AzureDisk::new(Azurite::config(&name).block_size(64 * 1024).concurrency(3)).unwrap();
    let chunk = Bytes::from(vec![7_u8; 50_000]);
    let chunks = (0..9).map(move |_| Ok::<_, laravel::Error>(chunk.clone()));
    blocks
        .write_stream("big.bin", stream::iter(chunks))
        .await
        .unwrap();
    let meta = blocks.metadata("big.bin").await.unwrap();
    assert_eq!(meta.size, 450_000);
    assert!(meta.content_md5.is_some(), "whole-file MD5 is stored");
    assert_eq!(blocks.get("big.bin").await.unwrap().len(), 450_000);
    disk.delete_container().await.unwrap();
}

#[tokio::test]
async fn sas_download_and_upload_urls_work() {
    let Some(disk) = disk().await else { return };
    disk.put("s.txt", "secret").await.unwrap();
    let http = reqwest::Client::new();

    let link = disk
        .temporary_url("s.txt", Duration::from_secs(120))
        .await
        .unwrap();
    let body = http.get(&link).send().await.unwrap();
    assert_eq!(body.status(), 200, "{link}");
    assert_eq!(body.text().await.unwrap(), "secret");

    let named = disk
        .temporary_url_with(
            "s.txt",
            Duration::from_secs(120),
            &TemporaryUrlOptions {
                download_as: Some("x.txt".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let r = http.get(&named).send().await.unwrap();
    assert_eq!(
        r.headers()["content-disposition"],
        "attachment; filename=\"x.txt\""
    );

    let upload = disk
        .temporary_upload_url("up/u.txt", Duration::from_secs(120))
        .await
        .unwrap();
    let mut req = http.put(&upload.url).body("uploaded");
    for (k, v) in &upload.headers {
        req = req.header(k, v);
    }
    assert!(req.send().await.unwrap().status().is_success());
    assert_eq!(disk.get("up/u.txt").await.unwrap(), "uploaded");

    // An unsigned plain URL is refused on a private container.
    assert!(
        http.get(disk.url("s.txt").unwrap())
            .send()
            .await
            .unwrap()
            .status()
            .is_client_error()
    );
    disk.delete_container().await.unwrap();
}

#[tokio::test]
async fn visibility_tags_tiers_and_sas_auth() {
    let Some(disk) = disk().await else { return };
    disk.put("p.txt", "public").await.unwrap();
    assert_eq!(disk.visibility().await.unwrap(), Visibility::Private);
    disk.set_visibility(Visibility::Public).await.unwrap();
    assert_eq!(disk.visibility().await.unwrap(), Visibility::Public);
    let anonymous = reqwest::get(disk.url("p.txt").unwrap()).await.unwrap();
    assert_eq!(anonymous.text().await.unwrap(), "public");

    let mut tags = BTreeMap::new();
    tags.insert("team".to_owned(), "billing".to_owned());
    disk.set_tags("p.txt", &tags).await.unwrap();
    assert_eq!(disk.tags("p.txt").await.unwrap(), tags);
    disk.set_tier("p.txt", "Cool").await.unwrap();

    // A disk that authorizes every request with a SAS token.
    let container = disk.config().unwrap().container.clone();
    let link = disk
        .temporary_url("p.txt", Duration::from_secs(120))
        .await
        .unwrap();
    let token = link.split_once('?').unwrap().1.to_owned();
    let sas = AzureDisk::new(
        AzureDiskConfig::sas(laravel_azure_storage::AZURITE_ACCOUNT, &token)
            .endpoint(&disk.config().unwrap().endpoint)
            .container(&container),
    )
    .unwrap();
    assert_eq!(sas.get("p.txt").await.unwrap(), "public");
    disk.delete_container().await.unwrap();
}

#[tokio::test]
async fn connection_string_and_create_container() {
    let Some(_d) = disk().await else { return };
    let config = AzureDiskConfig::connection_string(&Azurite::connection_string())
        .unwrap()
        .container("auto-created")
        .create_container(true);
    let disk = AzureDisk::new(config).unwrap();
    disk.put("hello.txt", "hi").await.unwrap();
    assert_eq!(disk.get("hello.txt").await.unwrap(), "hi");
    disk.delete_container().await.unwrap();
}
