//! Entra ID tokens for `https://storage.azure.com/`: service principal, workload identity,
//! managed identity (IMDS and App Service / Container Apps), or a fixed token.

use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::Mutex;

use crate::config::AzureStorageConfig;

const SCOPE: &str = "https://storage.azure.com/.default";
const RESOURCE: &str = "https://storage.azure.com/";

/// Where Entra ID tokens come from.
#[derive(Clone, Debug)]
pub enum TokenSource {
    /// A service principal with a client secret.
    ClientSecret {
        /// Tenant ID.
        tenant: String,
        /// Client ID.
        client_id: String,
        /// Client secret.
        secret: String,
        /// Authority host, such as `https://login.microsoftonline.com`.
        authority: String,
    },
    /// Workload identity (AKS): a federated token file exchanged for an Entra token.
    WorkloadIdentity {
        /// Tenant ID.
        tenant: String,
        /// Client ID.
        client_id: String,
        /// The federated token file.
        token_file: String,
        /// Authority host.
        authority: String,
    },
    /// Managed identity: App Service / Container Apps when `endpoint` is set, else IMDS.
    ManagedIdentity {
        /// User-assigned identity client ID.
        client_id: Option<String>,
        /// `IDENTITY_ENDPOINT` and `IDENTITY_HEADER`.
        endpoint: Option<(String, String)>,
    },
    /// A fixed bearer token, such as one from `az account get-access-token`, or for tests.
    Static(String),
}

impl TokenSource {
    /// Picks a source from the environment: client secret, then workload identity, then managed identity.
    pub(crate) fn from_env_config(c: &AzureStorageConfig, managed_only: bool) -> Self {
        let authority = c.authority_host.trim_end_matches('/').to_owned();
        if !managed_only && let (Some(tenant), Some(client_id)) = (&c.tenant_id, &c.client_id) {
            if let Some(secret) = &c.client_secret {
                return Self::ClientSecret {
                    tenant: tenant.clone(),
                    client_id: client_id.clone(),
                    secret: secret.clone(),
                    authority,
                };
            }
            if let Some(file) = &c.federated_token_file {
                return Self::WorkloadIdentity {
                    tenant: tenant.clone(),
                    client_id: client_id.clone(),
                    token_file: file.clone(),
                    authority,
                };
            }
        }
        Self::ManagedIdentity {
            client_id: c.client_id.clone(),
            endpoint: c.identity_endpoint.clone().zip(c.identity_header.clone()),
        }
    }
}

/// Caches a source's token until five minutes before it expires.
#[derive(Clone, Debug)]
pub(crate) struct Tokens {
    source: TokenSource,
    cached: Arc<Mutex<Option<(String, Instant)>>>,
}

impl Tokens {
    pub(crate) fn new(source: TokenSource) -> Self {
        Self {
            source,
            cached: Arc::new(Mutex::new(None)),
        }
    }

    pub(crate) async fn token(&self, http: &reqwest::Client) -> laravel::Result<String> {
        let mut cached = self.cached.lock().await;
        if let Some((token, until)) = cached.as_ref()
            && Instant::now() < *until
        {
            return Ok(token.clone());
        }
        let (token, lifetime) = self.fetch(http).await?;
        let until = Instant::now() + lifetime.saturating_sub(Duration::from_secs(300));
        *cached = Some((token.clone(), until));
        Ok(token)
    }

    async fn fetch(&self, http: &reqwest::Client) -> laravel::Result<(String, Duration)> {
        let response = match &self.source {
            TokenSource::Static(token) => return Ok((token.clone(), Duration::from_secs(3600))),
            TokenSource::ClientSecret {
                tenant,
                client_id,
                secret,
                authority,
            } => {
                let body = form(&[
                    ("grant_type", "client_credentials"),
                    ("client_id", client_id),
                    ("client_secret", secret),
                    ("scope", SCOPE),
                ]);
                post_form(
                    http,
                    &format!("{authority}/{tenant}/oauth2/v2.0/token"),
                    body,
                )
                .await?
            }
            TokenSource::WorkloadIdentity {
                tenant,
                client_id,
                token_file,
                authority,
            } => {
                let assertion = tokio::fs::read_to_string(token_file).await.map_err(|e| {
                    laravel::Error::msg(format!(
                        "laravel-azure-storage: can't read {token_file}: {e}"
                    ))
                })?;
                let body = form(&[
                    ("grant_type", "client_credentials"),
                    ("client_id", client_id),
                    (
                        "client_assertion_type",
                        "urn:ietf:params:oauth:client-assertion-type:jwt-bearer",
                    ),
                    ("client_assertion", assertion.trim()),
                    ("scope", SCOPE),
                ]);
                post_form(
                    http,
                    &format!("{authority}/{tenant}/oauth2/v2.0/token"),
                    body,
                )
                .await?
            }
            TokenSource::ManagedIdentity {
                client_id,
                endpoint,
            } => {
                let id = client_id
                    .as_deref()
                    .map(|id| format!("&client_id={}", crate::sign::encode_query(id)))
                    .unwrap_or_default();
                let resource = crate::sign::encode_query(RESOURCE);
                let request = if let Some((url, header)) = endpoint {
                    http.get(format!(
                        "{url}?api-version=2019-08-01&resource={resource}{id}"
                    ))
                    .header("X-IDENTITY-HEADER", header)
                } else {
                    http.get(format!("http://169.254.169.254/metadata/identity/oauth2/token?api-version=2018-02-01&resource={resource}{id}"))
                        .header("Metadata", "true")
                };
                request
                    .timeout(Duration::from_secs(10))
                    .send()
                    .await
                    .map_err(token_error)?
            }
        };
        let status = response.status();
        let bytes = response.bytes().await.map_err(token_error)?;
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
        if !status.is_success() {
            let reason = body
                .get("error_description")
                .or_else(|| body.get("error"))
                .cloned()
                .unwrap_or_default();
            return Err(laravel::Error::msg(format!(
                "laravel-azure-storage: Entra ID refused the token request ({status}): {reason}"
            )));
        }
        let token = body["access_token"].as_str().ok_or_else(|| {
            laravel::Error::msg("laravel-azure-storage: the token response has no access_token")
        })?;
        // IMDS sends expires_in as a string, Entra as a number.
        let seconds = match &body["expires_in"] {
            serde_json::Value::Number(n) => n.as_u64().unwrap_or(3600),
            serde_json::Value::String(s) => s.parse().unwrap_or(3600),
            _ => 3600,
        };
        Ok((token.to_owned(), Duration::from_secs(seconds)))
    }
}

fn form(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format!("{k}={}", crate::sign::encode_query(v)))
        .collect::<Vec<_>>()
        .join("&")
}

async fn post_form(
    http: &reqwest::Client,
    url: &str,
    body: String,
) -> laravel::Result<reqwest::Response> {
    http.post(url)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(body)
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(token_error)
}

fn token_error(e: reqwest::Error) -> laravel::Error {
    laravel::Error::msg(format!("laravel-azure-storage: token request failed: {e}"))
}
