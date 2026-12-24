//! Disk configuration: from the environment, a connection string, or code.

use std::time::Duration;

use laravel::config::Section;

use crate::identity::TokenSource;

/// The account key Azurite and the old Storage Emulator use. It is public and only works locally.
pub const AZURITE_ACCOUNT_KEY: &str =
    "Eby8vdM02xNOcqFlqUwJPLlmEtlCDXJ1OUzFT50uSRZ6IFsuFq2UVErCz4I6tq/K1SZFPTOtr/KBHBeksoGMGw==";
/// The account name Azurite uses.
pub const AZURITE_ACCOUNT: &str = "devstoreaccount1";

/// The `azure` disk, read from the environment when [`AzureStorageServiceProvider`](crate::AzureStorageServiceProvider)
/// is registered. The variable names match matthewbdaly/laravel-azure-storage's config keys where
/// they overlap.
#[derive(Clone, Debug, Section)]
pub struct AzureStorageConfig {
    /// A connection string, such as `UseDevelopmentStorage=true` for Azurite. It wins over the
    /// account, key and endpoint variables. `AZURE_STORAGE_CONNECTION_STRING`.
    #[env("AZURE_STORAGE_CONNECTION_STRING")]
    pub connection_string: Option<String>,
    /// The storage account. `AZURE_STORAGE_ACCOUNT` or `AZURE_STORAGE_NAME`.
    #[env("AZURE_STORAGE_ACCOUNT", "AZURE_STORAGE_NAME")]
    pub account: Option<String>,
    /// The account key (Shared Key auth). `AZURE_STORAGE_KEY`.
    #[env("AZURE_STORAGE_KEY")]
    pub key: Option<String>,
    /// A SAS token that authorizes every request instead of a key. `AZURE_STORAGE_SAS_TOKEN`.
    #[env("AZURE_STORAGE_SAS_TOKEN")]
    pub sas_token: Option<String>,
    /// The container. `AZURE_STORAGE_CONTAINER`.
    #[env("AZURE_STORAGE_CONTAINER", default = "laravel")]
    pub container: String,
    /// The Blob endpoint, such as `http://127.0.0.1:10000/devstoreaccount1`. `AZURE_STORAGE_ENDPOINT`.
    #[env("AZURE_STORAGE_ENDPOINT")]
    pub endpoint: Option<String>,
    /// A custom domain or CDN for public URLs, such as `https://cdn.example.com`. `AZURE_STORAGE_URL`.
    #[env("AZURE_STORAGE_URL")]
    pub url: Option<String>,
    /// A host for temporary (SAS) URLs, such as an Azure Front Door that forwards query strings.
    /// `AZURE_STORAGE_SAS_URL`.
    #[env("AZURE_STORAGE_SAS_URL")]
    pub sas_url: Option<String>,
    /// A path prefix inside the container. `AZURE_STORAGE_PREFIX`.
    #[env("AZURE_STORAGE_PREFIX")]
    pub prefix: Option<String>,
    /// Retries for throttled or failed requests. `AZURE_STORAGE_RETRIES`.
    #[env("AZURE_STORAGE_RETRIES", default = 3)]
    pub retries: u32,
    /// Block size of streamed uploads in MiB. `AZURE_STORAGE_BLOCK_SIZE_MB`.
    #[env("AZURE_STORAGE_BLOCK_SIZE_MB", default = 8)]
    pub block_size_mb: u64,
    /// Blocks uploaded at once. `AZURE_STORAGE_CONCURRENCY`.
    #[env("AZURE_STORAGE_CONCURRENCY", default = 4)]
    pub concurrency: usize,
    /// Create the container on first use. `AZURE_STORAGE_CREATE_CONTAINER`.
    #[env("AZURE_STORAGE_CREATE_CONTAINER", default = false)]
    pub create_container: bool,
    /// Force an auth method: `key`, `sas`, `entra`, `managed-identity` or `anonymous`.
    /// Without it the first configured one wins. `AZURE_STORAGE_AUTH`.
    #[env("AZURE_STORAGE_AUTH")]
    pub auth: Option<String>,
    /// Entra ID tenant. `AZURE_TENANT_ID`.
    #[env("AZURE_TENANT_ID")]
    pub tenant_id: Option<String>,
    /// Entra ID client (or user-assigned managed identity) ID. `AZURE_CLIENT_ID`.
    #[env("AZURE_CLIENT_ID")]
    pub client_id: Option<String>,
    /// Service principal secret. `AZURE_CLIENT_SECRET`.
    #[env("AZURE_CLIENT_SECRET")]
    pub client_secret: Option<String>,
    /// Workload identity token file (AKS). `AZURE_FEDERATED_TOKEN_FILE`.
    #[env("AZURE_FEDERATED_TOKEN_FILE")]
    pub federated_token_file: Option<String>,
    /// Entra authority host. `AZURE_AUTHORITY_HOST`.
    #[env("AZURE_AUTHORITY_HOST", default = "https://login.microsoftonline.com")]
    pub authority_host: String,
    /// App Service / Container Apps managed identity endpoint. `IDENTITY_ENDPOINT`.
    #[env("IDENTITY_ENDPOINT")]
    pub identity_endpoint: Option<String>,
    /// App Service / Container Apps managed identity header. `IDENTITY_HEADER`.
    #[env("IDENTITY_HEADER")]
    pub identity_header: Option<String>,
}

/// How requests are authorized.
#[derive(Clone, Debug)]
pub enum Auth {
    /// Shared Key with the account key (base64). Signs temporary URLs as service SAS.
    SharedKey {
        /// Base64 account key.
        key: String,
    },
    /// A SAS token added to every request.
    Sas(String),
    /// An Entra ID bearer token. Signs temporary URLs as user delegation SAS.
    Entra(TokenSource),
    /// No auth: a container with public read access.
    Anonymous,
}

/// One Azure Blob disk.
///
/// ```
/// use laravel_azure_storage::AzureDiskConfig;
///
/// let azurite = AzureDiskConfig::connection_string("UseDevelopmentStorage=true").unwrap().container("uploads");
/// let cdn = AzureDiskConfig::shared_key("myaccount", "a2V5").container("media").url("https://cdn.example.com");
/// # let _ = (azurite, cdn);
/// ```
#[derive(Clone, Debug)]
#[must_use]
pub struct AzureDiskConfig {
    /// Storage account name.
    pub account: String,
    /// Blob endpoint, without a trailing slash.
    pub endpoint: String,
    /// Container.
    pub container: String,
    /// Auth.
    pub auth: Auth,
    /// Public URL base (custom domain / CDN).
    pub url: Option<String>,
    /// Temporary URL base.
    pub sas_url: Option<String>,
    /// Path prefix inside the container.
    pub prefix: String,
    /// Retries.
    pub retries: u32,
    /// First retry delay; doubles each time.
    pub retry_delay: Duration,
    /// Block size of streamed uploads.
    pub block_size: usize,
    /// Blocks uploaded at once.
    pub concurrency: usize,
    /// Create the container on first write.
    pub create_container: bool,
    /// Request timeout.
    pub timeout: Duration,
}

impl AzureDiskConfig {
    fn base(account: &str, endpoint: String, auth: Auth) -> Self {
        Self {
            account: account.to_owned(),
            endpoint: endpoint.trim_end_matches('/').to_owned(),
            container: "laravel".into(),
            auth,
            url: None,
            sas_url: None,
            prefix: String::new(),
            retries: 3,
            retry_delay: Duration::from_millis(200),
            block_size: 8 * 1024 * 1024,
            concurrency: 4,
            create_container: false,
            timeout: Duration::from_secs(60),
        }
    }

    /// An account with its key, at `https://{account}.blob.core.windows.net`.
    pub fn shared_key(account: &str, key: &str) -> Self {
        Self::base(
            account,
            default_endpoint(account),
            Auth::SharedKey {
                key: key.to_owned(),
            },
        )
    }

    /// An account with a SAS token.
    pub fn sas(account: &str, token: &str) -> Self {
        Self::base(
            account,
            default_endpoint(account),
            Auth::Sas(token.trim_start_matches('?').to_owned()),
        )
    }

    /// An account with Entra ID (service principal, workload identity or managed identity).
    pub fn entra(account: &str, source: TokenSource) -> Self {
        Self::base(account, default_endpoint(account), Auth::Entra(source))
    }

    /// A public container, read without auth.
    pub fn anonymous(account: &str) -> Self {
        Self::base(account, default_endpoint(account), Auth::Anonymous)
    }

    /// Azurite on `http://127.0.0.1:10000`, or `endpoint` when given.
    pub fn azurite(endpoint: Option<&str>) -> Self {
        let endpoint = endpoint.map_or_else(
            || format!("http://127.0.0.1:10000/{AZURITE_ACCOUNT}"),
            |e| {
                let e = e.trim_end_matches('/');
                if e.ends_with(AZURITE_ACCOUNT) {
                    e.to_owned()
                } else {
                    format!("{e}/{AZURITE_ACCOUNT}")
                }
            },
        );
        Self::base(
            AZURITE_ACCOUNT,
            endpoint,
            Auth::SharedKey {
                key: AZURITE_ACCOUNT_KEY.into(),
            },
        )
    }

    /// Parses an Azure Storage connection string.
    ///
    /// # Errors
    ///
    /// Fails when it names no account, or no key, SAS or blob endpoint.
    pub fn connection_string(value: &str) -> laravel::Result<Self> {
        let mut parts = std::collections::HashMap::new();
        for part in value.split(';').map(str::trim).filter(|p| !p.is_empty()) {
            let (k, v) = part
                .split_once('=')
                .ok_or_else(|| config_error("a connection string part has no `=`"))?;
            parts.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
        if parts
            .get("usedevelopmentstorage")
            .is_some_and(|v| v.eq_ignore_ascii_case("true"))
        {
            let proxy = parts
                .get("developmentstorageproxyuri")
                .map(|p| format!("{}:10000", p.trim_end_matches('/')));
            return Ok(Self::azurite(proxy.as_deref()));
        }
        let account = parts.get("accountname").cloned();
        let endpoint = parts.get("blobendpoint").cloned().or_else(|| {
            let account = account.as_ref()?;
            let protocol = parts
                .get("defaultendpointsprotocol")
                .map_or("https", String::as_str);
            let suffix = parts
                .get("endpointsuffix")
                .map_or("core.windows.net", String::as_str);
            Some(format!("{protocol}://{account}.blob.{suffix}"))
        });
        let endpoint = endpoint.ok_or_else(|| {
            config_error("the connection string names no AccountName or BlobEndpoint")
        })?;
        let account = match account {
            Some(a) => a,
            None => account_from_endpoint(&endpoint)
                .ok_or_else(|| config_error("the connection string names no AccountName"))?,
        };
        let auth = if let Some(key) = parts.get("accountkey") {
            Auth::SharedKey { key: key.clone() }
        } else if let Some(sas) = parts.get("sharedaccesssignature") {
            Auth::Sas(sas.trim_start_matches('?').to_owned())
        } else {
            Auth::Anonymous
        };
        Ok(Self::base(&account, endpoint, auth))
    }

    /// Builds the disk config from [`AzureStorageConfig`] (the environment).
    ///
    /// # Errors
    ///
    /// Fails when nothing names an account.
    pub fn from_env_config(c: &AzureStorageConfig) -> laravel::Result<Self> {
        let mut disk = if let Some(cs) = c.connection_string.as_deref().filter(|s| !s.is_empty()) {
            Self::connection_string(cs)?
        } else {
            let account = c
                .account
                .clone()
                .or_else(|| c.endpoint.as_deref().and_then(account_from_endpoint))
                .ok_or_else(|| {
                    config_error("set AZURE_STORAGE_CONNECTION_STRING or AZURE_STORAGE_ACCOUNT")
                })?;
            let forced = c.auth.as_deref().map(str::to_ascii_lowercase);
            let auth = match forced.as_deref() {
                Some("key") => Auth::SharedKey {
                    key: c.key.clone().ok_or_else(|| {
                        config_error("AZURE_STORAGE_AUTH=key needs AZURE_STORAGE_KEY")
                    })?,
                },
                Some("sas") => Auth::Sas(c.sas_token.clone().ok_or_else(|| {
                    config_error("AZURE_STORAGE_AUTH=sas needs AZURE_STORAGE_SAS_TOKEN")
                })?),
                Some("entra" | "managed-identity") => Auth::Entra(TokenSource::from_env_config(
                    c,
                    forced.as_deref() == Some("managed-identity"),
                )),
                Some("anonymous") => Auth::Anonymous,
                Some(other) => {
                    return Err(config_error(&format!(
                        "unknown AZURE_STORAGE_AUTH `{other}`"
                    )));
                }
                None => {
                    if let Some(key) = &c.key {
                        Auth::SharedKey { key: key.clone() }
                    } else if let Some(sas) = &c.sas_token {
                        Auth::Sas(sas.trim_start_matches('?').to_owned())
                    } else {
                        Auth::Entra(TokenSource::from_env_config(c, false))
                    }
                }
            };
            let endpoint = c
                .endpoint
                .clone()
                .unwrap_or_else(|| default_endpoint(&account));
            Self::base(&account, endpoint, auth)
        };
        disk.container.clone_from(&c.container);
        disk.url.clone_from(&c.url);
        disk.sas_url.clone_from(&c.sas_url);
        disk.prefix = c
            .prefix
            .clone()
            .unwrap_or_default()
            .trim_matches('/')
            .to_owned();
        disk.retries = c.retries;
        disk.block_size =
            usize::try_from(c.block_size_mb.clamp(1, 4000)).unwrap_or(8) * 1024 * 1024;
        disk.concurrency = c.concurrency.max(1);
        disk.create_container = c.create_container;
        Ok(disk)
    }

    /// Sets the container.
    pub fn container(mut self, container: &str) -> Self {
        container.clone_into(&mut self.container);
        self
    }
    /// Sets the endpoint.
    pub fn endpoint(mut self, endpoint: &str) -> Self {
        self.endpoint = endpoint.trim_end_matches('/').to_owned();
        self
    }
    /// Sets a custom domain / CDN for public URLs.
    pub fn url(mut self, url: &str) -> Self {
        self.url = Some(url.trim_end_matches('/').to_owned());
        self
    }
    /// Sets the host of temporary URLs.
    pub fn sas_url(mut self, url: &str) -> Self {
        self.sas_url = Some(url.trim_end_matches('/').to_owned());
        self
    }
    /// Sets a path prefix.
    pub fn prefix(mut self, prefix: &str) -> Self {
        prefix.trim_matches('/').clone_into(&mut self.prefix);
        self
    }
    /// Sets retries and the first delay.
    pub fn retries(mut self, retries: u32, first_delay: Duration) -> Self {
        self.retries = retries;
        self.retry_delay = first_delay;
        self
    }
    /// Sets the block size of streamed uploads (at least 64 KiB).
    pub fn block_size(mut self, bytes: usize) -> Self {
        self.block_size = bytes.max(64 * 1024);
        self
    }
    /// Sets how many blocks upload at once.
    pub fn concurrency(mut self, n: usize) -> Self {
        self.concurrency = n.max(1);
        self
    }
    /// Creates the container on first write.
    pub fn create_container(mut self, yes: bool) -> Self {
        self.create_container = yes;
        self
    }
    /// Sets the request timeout.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

fn default_endpoint(account: &str) -> String {
    format!("https://{account}.blob.core.windows.net")
}

fn account_from_endpoint(endpoint: &str) -> Option<String> {
    let url = url::Url::parse(endpoint).ok()?;
    let host = url.host_str()?;
    if let Some((account, rest)) = host.split_once('.')
        && rest.starts_with("blob.")
    {
        return Some(account.to_owned());
    }
    url.path_segments()?
        .find(|s| !s.is_empty())
        .map(str::to_owned)
}

pub(crate) fn config_error(message: &str) -> laravel::Error {
    laravel::Error::msg(format!("laravel-azure-storage: {message}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_connection_strings() {
        let c = AzureDiskConfig::connection_string("UseDevelopmentStorage=true").unwrap();
        assert_eq!(c.account, AZURITE_ACCOUNT);
        assert_eq!(c.endpoint, "http://127.0.0.1:10000/devstoreaccount1");

        let c = AzureDiskConfig::connection_string(
            "DefaultEndpointsProtocol=https;AccountName=acme;AccountKey=a2V5;EndpointSuffix=core.chinacloudapi.cn",
        )
        .unwrap();
        assert_eq!(c.endpoint, "https://acme.blob.core.chinacloudapi.cn");
        assert!(matches!(c.auth, Auth::SharedKey { .. }));

        let c = AzureDiskConfig::connection_string(
            "DefaultEndpointsProtocol=http;AccountName=devstoreaccount1;AccountKey=a2V5;BlobEndpoint=http://azurite:10000/devstoreaccount1;",
        )
        .unwrap();
        assert_eq!(c.endpoint, "http://azurite:10000/devstoreaccount1");

        let c = AzureDiskConfig::connection_string(
            "BlobEndpoint=https://acme.blob.core.windows.net/;SharedAccessSignature=sv=2022&sig=x",
        )
        .unwrap();
        assert_eq!(c.account, "acme");
        assert!(matches!(c.auth, Auth::Sas(ref s) if s == "sv=2022&sig=x"));
        assert!(AzureDiskConfig::connection_string("nonsense").is_err());
    }
}
