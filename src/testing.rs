//! Test helpers for a running [Azurite](https://github.com/Azure/Azurite).
//!
//! ```no_run
//! # async fn example() -> laravel::Result<()> {
//! use laravel_azure_storage::testing::Azurite;
//!
//! if !Azurite::is_running().await { return Ok(()); } // or fail, in CI
//! let disk = Azurite::disk().await?; // a fresh, uniquely named container
//! disk.put("a.txt", "hi").await?;
//! disk.delete_container().await?;
//! # Ok(()) }
//! ```
//!
//! Start Azurite with `docker run -p 10000:10000 mcr.microsoft.com/azure-storage/azurite azurite-blob --blobHost 0.0.0.0 --skipApiVersionCheck`
//! or `npx azurite-blob`. Set `AZURITE_BLOB_ENDPOINT` when it isn't on `http://127.0.0.1:10000`.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::{AzureDisk, AzureDiskConfig};

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Azurite on `AZURITE_BLOB_ENDPOINT`, or `http://127.0.0.1:10000`.
#[derive(Debug, Clone, Copy)]
pub struct Azurite;

impl Azurite {
    /// The host, such as `http://127.0.0.1:10000`.
    #[must_use]
    pub fn host() -> String {
        std::env::var("AZURITE_BLOB_ENDPOINT").unwrap_or_else(|_| "http://127.0.0.1:10000".into())
    }

    /// The connection string tests can put in `AZURE_STORAGE_CONNECTION_STRING`.
    #[must_use]
    pub fn connection_string() -> String {
        format!(
            "DefaultEndpointsProtocol=http;AccountName={a};AccountKey={k};BlobEndpoint={h}/{a};",
            a = crate::AZURITE_ACCOUNT,
            k = crate::AZURITE_ACCOUNT_KEY,
            h = Self::host().trim_end_matches('/')
        )
    }

    /// The config of a disk on Azurite, container `container`.
    pub fn config(container: &str) -> AzureDiskConfig {
        AzureDiskConfig::azurite(Some(&Self::host()))
            .container(container)
            .retries(1, Duration::from_millis(50))
    }

    /// Whether Azurite answers.
    pub async fn is_running() -> bool {
        crate::remote::install_crypto_provider();
        let Ok(client) = reqwest::Client::builder()
            .timeout(Duration::from_secs(2))
            .build()
        else {
            return false;
        };
        client
            .get(format!(
                "{}/{}?comp=list",
                Self::host(),
                crate::AZURITE_ACCOUNT
            ))
            .send()
            .await
            .is_ok()
    }

    /// A disk on a new, uniquely named container, created.
    ///
    /// # Errors
    ///
    /// When Azurite isn't running.
    pub async fn disk() -> laravel::Result<AzureDisk> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let name = format!(
            "test-{}-{}",
            nanos % 1_000_000_000_000,
            COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let disk = AzureDisk::new(Self::config(&name))?;
        disk.create_container().await?;
        Ok(disk)
    }
}
