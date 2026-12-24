# laravel-azure-storage

An Azure Blob Storage disk for [Laravel Rust](https://github.com/laravel/rust-framework) (`laravel-rust` 0.5). It's a community port of [matthewbdaly/laravel-azure-storage](https://github.com/matthewbdaly/laravel-azure-storage) and the [Flysystem Azure adapter](https://github.com/thephpleague/flysystem-azure-blob-storage), and it adds everything Laravel's S3 disk does, plus a few things neither PHP package has.

[![crates.io](https://img.shields.io/crates/v/laravel-azure-storage.svg)](https://crates.io/crates/laravel-azure-storage) [![docs.rs](https://docs.rs/laravel-azure-storage/badge.svg)](https://docs.rs/laravel-azure-storage)

```rust
// .env: AZURE_STORAGE_CONNECTION_STRING=...  AZURE_STORAGE_CONTAINER=uploads
let disk = laravel_azure_storage::disk("azure").await?;
disk.put("invoices/1042.pdf", pdf).await?;
let link = disk.temporary_url("invoices/1042.pdf", Duration::from_secs(600)).await?;
let upload = disk.temporary_upload_url("avatars/7.png", Duration::from_secs(300)).await?; // browser PUTs straight to Azure
```

## Install

```bash
cargo add laravel-azure-storage
```

Register the provider in `src/app.rs`:

```rust
.with_providers(|providers| {
    providers.add(laravel_azure_storage::AzureStorageServiceProvider::new());
})
```

Rust 1.99 or newer.

## Configuration

The `azure` disk is read from the environment. Any one way of signing in is enough:

| Variable | What it does |
|---|---|
| `AZURE_STORAGE_CONNECTION_STRING` | A full connection string, or `UseDevelopmentStorage=true` for Azurite. It wins over the variables below. |
| `AZURE_STORAGE_ACCOUNT` (or `AZURE_STORAGE_NAME`) | Account name |
| `AZURE_STORAGE_KEY` | Account key (Shared Key) |
| `AZURE_STORAGE_SAS_TOKEN` | A SAS token that authorizes every request |
| `AZURE_TENANT_ID`, `AZURE_CLIENT_ID`, `AZURE_CLIENT_SECRET` | A service principal (Entra ID) |
| `AZURE_FEDERATED_TOKEN_FILE` | Workload identity on AKS |
| *(nothing else set)* | Managed identity: IMDS, or App Service / Container Apps through `IDENTITY_ENDPOINT` and `IDENTITY_HEADER` |
| `AZURE_STORAGE_AUTH` | Forces one method: `key`, `sas`, `entra`, `managed-identity` or `anonymous` |
| `AZURE_STORAGE_CONTAINER` | Container (default `laravel`) |
| `AZURE_STORAGE_ENDPOINT` | Blob endpoint, for sovereign clouds or Azurite |
| `AZURE_STORAGE_URL` | Custom domain or CDN that maps to the container root, used for public URLs |
| `AZURE_STORAGE_SAS_URL` | Host for temporary URLs, such as a Front Door that forwards query strings |
| `AZURE_STORAGE_PREFIX` | Path prefix inside the container |
| `AZURE_STORAGE_RETRIES` | Retries on 408/429/5xx and connection errors (default 3; uses exponential backoff and honours `Retry-After`) |
| `AZURE_STORAGE_BLOCK_SIZE_MB`, `AZURE_STORAGE_CONCURRENCY` | Block size (default 8 MiB) and parallel blocks (default 4) for streamed uploads |
| `AZURE_STORAGE_CREATE_CONTAINER` | Creates the container on first use |

You can add more disks in code:

```rust
AzureStorageServiceProvider::new()
    .disk("backups", AzureDiskConfig::shared_key("acme", &key).container("backups"))
    .disk("media", AzureDiskConfig::entra("acme", TokenSource::ManagedIdentity { client_id: None, endpoint: None }).url("https://cdn.example.com"))
```

`AzureDisk::new(config)` also works outside an application, in plain Rust.

## API

`AzureDisk` uses the same method names as `laravel::storage::Disk`: `put`, `get`, `get_with_limit`, `json`, `read_stream`, `write_stream`, `put_file`, `put_file_as`, `exists`, `missing`, `metadata`, `size`, `last_modified`, `mime_type`, `delete`, `delete_directory`, `copy`, `move_to`, `files`, `all_files`, `directories`, `all_directories`, `make_directory`, `directory_exists`, `url`, `temporary_url`, `temporary_upload_url`, `download` and `response`.

It also has methods that are specific to Azure:

- **`put_with(path, body, PutOptions)`** sets the content type, cache control, disposition, encoding, language, custom metadata, access tier and index tags. `.if_absent()` turns it into a conditional write.
- **`put_if_absent`** writes only when no file is there and returns `false` when one was (`If-None-Match: *`).
- **`read_range(path, start, len)`** reads a byte range.
- **`checksum`** returns the blob's MD5. Streamed uploads compute it for the whole file and store it, and every block is verified as it's sent.
- **`set_metadata`**, **`set_tier`** (Hot, Cool, Cold, Archive), **`tags`** and **`set_tags`**.
- **`temporary_url_with`** overrides response headers, for example to download under another file name.
- **`visibility` and `set_visibility`** read and set the container's public read access. Azure sets this per container, not per file. `set_visibility` replaces the container's stored access policies.
- **`copy_to_disk` and `copy_from_disk`** stream to and from any Laravel disk: local, S3 or Laravel Cloud.
- **`create_container`** and **`delete_container`**.

Temporary URLs are signed as service SAS with an account key, or as **user-delegation SAS with Entra ID**, so no key is needed. A SAS-token disk returns its own token.

## Tests

```rust
let disk = laravel_azure_storage::fake("azure").await?;   // in-memory, no network
// ... run the code under test ...
disk.assert_exists("avatars/7.png").await;
```

For tests against real storage, run [Azurite](https://github.com/Azure/Azurite):

```bash
docker run -p 10000:10000 mcr.microsoft.com/azure-storage/azurite azurite-blob --blobHost 0.0.0.0 --skipApiVersionCheck
```

`testing::Azurite::disk()` gives each test a fresh container, and `Azurite::connection_string()` gives you the connection string for `.env.testing`.

## Why it's a separate type

Laravel Rust 0.5 builds in three disk drivers (local, S3 and Laravel Cloud) and has no way for another crate to add one. So `laravel_azure_storage::disk("azure")` returns an `AzureDisk` with the same API, rather than a `laravel::storage::Disk`. If Laravel Rust adds a driver API, this crate will plug into it.

## Compared with the PHP packages and the S3 disk

| | matthewbdaly (PHP) | Flysystem Azure (PHP) | Laravel S3 disk | **laravel-azure-storage** |
|---|---|---|---|---|
| Read, write, stream | ✓ | ✓ | ✓ | ✓ |
| Connection string, key, SAS token | ✓ | through the client | n/a | ✓ |
| Entra ID / managed identity / workload identity | – | – | IAM | ✓ |
| Public URL with a custom domain or CDN | ✓ | ✓ | ✓ | ✓, plus a separate SAS host |
| Temporary download URL | ✓ | ✓ | ✓ | ✓, with header overrides and user-delegation SAS |
| Temporary upload URL | – | – | ✓ | ✓ |
| Large uploads | single put | single put | 8 MiB multipart | parallel blocks with MD5 |
| Metadata, tiers, index tags | – | – | storage class | ✓ |
| Conditional write | – | – | – | ✓ |
| Visibility | throws | throws | per object | per container (Azure's model) |
| Retries | ✓ | client default | SDK | ✓, honours Retry-After |
| Test fake | Storage::fake | – | ✓ | in memory, plus an Azurite helper |

## Requirements

- Rust 1.99+
- `laravel-rust` 0.5

## Support

### Custom Development
[Hire me on Upwork](https://www.upwork.com/freelancers/amjadkhatri) for:
- Package integration
- Custom feature development
- Technical consultation
- Project implementation

### Community Support
- [Discord Community](https://discord.com/channels/1352854772859932702/1352854916690874388)
- [GitHub Issues](https://github.com/amjadiqbal/laravel-azure-storage/issues)

For priority support and enterprise solutions, please reach out via Upwork for direct assistance.

## Credits

- [Matthew Daly](https://github.com/matthewbdaly) for [laravel-azure-storage](https://github.com/matthewbdaly/laravel-azure-storage) (MIT), and [The PHP League](https://github.com/thephpleague) for [flysystem-azure-blob-storage](https://github.com/thephpleague/flysystem-azure-blob-storage) (MIT). This crate is a separate Rust implementation of the same features, written against the Azure Blob REST API. No PHP code was copied.
- [Amjad Iqbal](https://github.com/amjadiqbal)

Not affiliated with Laravel, Microsoft or the authors above.

## License

MIT. See [LICENSE](LICENSE).
