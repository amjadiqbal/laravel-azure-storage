# Changelog

## 0.1.0 (2026-12-24)

First release.

- `AzureDisk` with the same methods as `laravel::storage::Disk`, and `AzureStorageServiceProvider` with an `azure` disk read from the environment plus named disks added in code.
- Sign-in by connection string (including Azurite), account key, SAS token or Entra ID. Entra ID covers client secret, workload identity, and managed identity through IMDS or App Service.
- Streamed uploads in parallel blocks. Each block is MD5-checked, and the MD5 of the whole file is stored on the blob.
- Temporary download URLs (service SAS or user-delegation SAS, with header overrides) and temporary upload URLs.
- Public URLs through a CDN or custom domain, a separate host for SAS URLs, and a path prefix.
- Metadata, access tiers, index tags, conditional writes, byte ranges, server-side copy and move, listing, container visibility.
- Streaming copy to and from any Laravel disk, plus download and inline responses.
- Retries with backoff that honour `Retry-After`.
- An in-memory fake, an Azurite test helper and assertions.
