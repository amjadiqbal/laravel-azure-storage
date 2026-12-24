// Routes added to a fresh laravel/rust app by ci/consumer/setup.sh: write, read and sign on the
// `azure` disk (Azurite in CI), and stream a file back as a download.
use laravel::prelude::*;
use serde_json::json;

pub fn routes(route: &mut Router) {
    route.get("/az/roundtrip", roundtrip);
    route.get("/az/download", download);
}

async fn roundtrip() -> laravel::Result<Json<serde_json::Value>> {
    let disk = laravel_azure_storage::disk("azure").await?;
    disk.put("consumer/hello.txt", "hello from a fresh app").await?;
    let body = disk.get("consumer/hello.txt").await?;
    let link = disk.temporary_url("consumer/hello.txt", std::time::Duration::from_secs(300)).await?;
    Ok(Json(json!({ "body": String::from_utf8_lossy(&body), "link": link })))
}

async fn download() -> laravel::Result<laravel::axum::response::Response> {
    laravel_azure_storage::disk("azure").await?.download("consumer/hello.txt", Some("hello.txt")).await
}
