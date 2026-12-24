// Run inside a fresh laravel/rust skeleton app with the packaged crate installed and Azurite up.
use laravel::testing::prelude::*;

fn create() -> Application {
    app::testing::configure()
        .with_envs([
            ("AZURE_STORAGE_CONNECTION_STRING", "UseDevelopmentStorage=true"),
            ("AZURE_STORAGE_CONTAINER", "consumer"),
            ("AZURE_STORAGE_CREATE_CONTAINER", "true"),
        ])
        .create()
}

#[laravel::test(app = create)]
async fn the_azure_disk_works_in_a_fresh_app(app: Application) {
    let response = app.get("/api/az/roundtrip").await;
    response.assert_ok();
    let body: serde_json::Value = response.json();
    assert_eq!(body["body"], "hello from a fresh app");
    let link = body["link"].as_str().unwrap();
    assert!(link.starts_with("http://127.0.0.1:10000/devstoreaccount1/consumer/consumer/hello.txt?sv="), "{link}");

    let download = app.get("/api/az/download").await;
    download.assert_ok().assert_see("hello from a fresh app");
    assert_eq!(download.header("content-disposition"), Some("attachment; filename=\"hello.txt\""));
}
