#![cfg_attr(docsrs, feature(doc_cfg))]
//! # laravel-azure-storage
//!
//! An Azure Blob Storage disk for [Laravel Rust](https://github.com/laravel/rust-framework).
//! Community port of [matthewbdaly/laravel-azure-storage](https://github.com/matthewbdaly/laravel-azure-storage)
//! and the [Flysystem Azure adapter](https://github.com/thephpleague/flysystem-azure-blob-storage),
//! with the S3 disk's features on top.
//!
//! ```no_run
//! # async fn example() -> laravel::Result<()> {
//! // .env: AZURE_STORAGE_CONNECTION_STRING=UseDevelopmentStorage=true  AZURE_STORAGE_CONTAINER=uploads
//! let disk = laravel_azure_storage::disk("azure").await?;
//! disk.put("avatars/1.png", vec![0_u8; 4]).await?;
//! let url = disk.temporary_url("avatars/1.png", std::time::Duration::from_secs(300)).await?;
//! # let _ = url; Ok(()) }
//! ```
//!
//! Laravel Rust 0.5's `storage::Disk` has no driver API for other crates, so the disk is its own
//! type, [`AzureDisk`], with the same method names, plus [`AzureDisk::copy_to_disk`] and
//! [`AzureDisk::copy_from_disk`] to stream between it and any `laravel::storage::Disk`.

mod config;
mod disk;
mod error;
mod identity;
mod remote;
mod sign;
pub mod testing;
mod xml;

use std::collections::HashMap;
use std::sync::{PoisonError, RwLock};

use laravel::config::{Config, Env};
use laravel::container::{Container, Registrar};
use laravel::foundation::ServiceProvider;

pub use config::{AZURITE_ACCOUNT, AZURITE_ACCOUNT_KEY, Auth, AzureDiskConfig, AzureStorageConfig};
pub use disk::{
    AzureDisk, BlobMetadata, Expiry, PutOptions, ReadBlob, TemporaryUrlOptions, UploadUrl,
    Visibility,
};
pub use error::{AlreadyExists, AzureError, InvalidPath, NotFound, TooLarge, Unsupported};
pub use identity::TokenSource;
pub use sign::VERSION as SERVICE_VERSION;

/// The application's Azure disks, by name.
#[derive(Debug, Default)]
pub struct AzureStorage {
    disks: RwLock<HashMap<String, AzureDisk>>,
    problems: HashMap<String, String>,
}

impl AzureStorage {
    /// The disk named `name`.
    ///
    /// # Errors
    ///
    /// When no disk has that name, with the configuration problem when there was one.
    pub fn disk(&self, name: &str) -> laravel::Result<AzureDisk> {
        if let Some(disk) = self
            .disks
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(name)
        {
            return Ok(disk.clone());
        }
        Err(laravel::Error::msg(match self.problems.get(name) {
            Some(problem) => {
                format!("laravel-azure-storage: the `{name}` disk isn't configured: {problem}")
            }
            None => format!("laravel-azure-storage: no Azure disk is named `{name}`"),
        }))
    }

    /// Adds or replaces a disk.
    pub fn insert(&self, name: &str, disk: AzureDisk) {
        self.disks
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(name.to_owned(), disk);
    }

    /// Replaces `name` with an in-memory disk and returns it.
    pub fn fake(&self, name: &str) -> AzureDisk {
        let disk = AzureDisk::memory(name);
        self.insert(name, disk.clone());
        disk
    }
}

/// Registers [`AzureStorage`]: the `azure` disk from the environment ([`AzureStorageConfig`])
/// and any disks added with [`disk`](Self::disk).
///
/// ```no_run
/// use laravel::Application;
/// use laravel_azure_storage::{AzureDiskConfig, AzureStorageServiceProvider};
///
/// let app = Application::configure().with_providers(|providers| {
///     providers.add(AzureStorageServiceProvider::new().disk(
///         "backups",
///         AzureDiskConfig::connection_string("UseDevelopmentStorage=true").unwrap().container("backups"),
///     ));
/// });
/// # let _ = app;
/// ```
#[derive(Debug, Clone, Default)]
pub struct AzureStorageServiceProvider {
    disks: Vec<(String, AzureDiskConfig)>,
}

impl AzureStorageServiceProvider {
    /// Only the `azure` disk from the environment.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a named disk.
    #[must_use]
    pub fn disk(mut self, name: &str, config: AzureDiskConfig) -> Self {
        self.disks.push((name.to_owned(), config));
        self
    }
}

impl ServiceProvider for AzureStorageServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        config.discover(env!("CARGO_CRATE_NAME"), env);
    }

    fn register(&self, app: &mut Registrar) {
        let section = app.config().section::<AzureStorageConfig>().clone();
        let mut storage = AzureStorage::default();
        let mut add = |name: &str, built: laravel::Result<AzureDisk>| match built {
            Ok(disk) => storage.insert(name, disk),
            Err(e) => {
                storage.problems.insert(name.to_owned(), e.to_string());
            }
        };
        add(
            "azure",
            AzureDiskConfig::from_env_config(&section).and_then(AzureDisk::new),
        );
        for (name, config) in &self.disks {
            add(name, AzureDisk::new(config.clone()));
        }
        app.singleton(move |_app: Container| {
            let disks = storage
                .disks
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            let problems = storage.problems.clone();
            async move {
                Ok(AzureStorage {
                    disks: RwLock::new(disks),
                    problems,
                })
            }
        });
    }
}

/// The Azure disk named `name`, from the application.
///
/// # Errors
///
/// When the provider isn't registered or no disk has the name.
///
/// # Panics
///
/// Outside the application, as `laravel::resolve` does.
pub async fn disk(name: &str) -> laravel::Result<AzureDisk> {
    laravel::resolve::<AzureStorage>().await?.disk(name)
}

/// Replaces the disk named `name` with an in-memory one for this application and returns it, as
/// `laravel::storage::fake` does for Laravel disks.
///
/// # Errors
///
/// When the provider isn't registered.
///
/// # Panics
///
/// Outside the application.
pub async fn fake(name: &str) -> laravel::Result<AzureDisk> {
    Ok(laravel::resolve::<AzureStorage>().await?.fake(name))
}
