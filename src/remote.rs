//! The Blob REST API: signing, retries and error mapping.

use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use bytes::Bytes;
use reqwest::{Method, StatusCode};
use tokio::sync::{Mutex, OnceCell};

use crate::config::{Auth, AzureDiskConfig};
use crate::error::{AlreadyExists, AzureError, NotFound};
use crate::identity::Tokens;
use crate::sign::{self, DelegationKey, VERSION};

pub(crate) struct Remote {
    pub cfg: AzureDiskConfig,
    pub http: reqwest::Client,
    key: Option<Vec<u8>>,
    tokens: Option<Tokens>,
    container_ready: OnceCell<()>,
    delegation: Mutex<Option<(DelegationKey, SystemTime)>>,
}

impl std::fmt::Debug for Remote {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Remote")
            .field("account", &self.cfg.account)
            .field("endpoint", &self.cfg.endpoint)
            .field("container", &self.cfg.container)
            .finish_non_exhaustive()
    }
}

pub(crate) fn install_crypto_provider() {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    }
}

/// One request: what to send, built again for each attempt.
pub(crate) struct Call<'a> {
    pub method: Method,
    /// Path after the endpoint, already encoded, starting with `/`.
    pub path: String,
    pub query: Vec<(&'a str, String)>,
    pub headers: Vec<(String, String)>,
    pub body: Bytes,
    /// The disk path, for NotFound errors.
    pub subject: &'a str,
}

impl<'a> Call<'a> {
    pub fn new(method: Method, path: String, subject: &'a str) -> Self {
        Self {
            method,
            path,
            query: Vec::new(),
            headers: Vec::new(),
            body: Bytes::new(),
            subject,
        }
    }
    pub fn query(mut self, k: &'a str, v: impl Into<String>) -> Self {
        self.query.push((k, v.into()));
        self
    }
    pub fn header(mut self, k: &str, v: impl Into<String>) -> Self {
        self.headers.push((k.to_ascii_lowercase(), v.into()));
        self
    }
    pub fn body(mut self, body: Bytes) -> Self {
        self.body = body;
        self
    }
}

impl Remote {
    pub fn new(cfg: AzureDiskConfig) -> laravel::Result<Self> {
        install_crypto_provider();
        let key = match &cfg.auth {
            Auth::SharedKey { key } => Some(sign::decode_key(key)?),
            _ => None,
        };
        let tokens = match &cfg.auth {
            Auth::Entra(source) => Some(Tokens::new(source.clone())),
            _ => None,
        };
        let http = reqwest::Client::builder()
            .timeout(cfg.timeout)
            .build()
            .map_err(|e| laravel::Error::msg(format!("laravel-azure-storage: HTTP client: {e}")))?;
        Ok(Self {
            cfg,
            http,
            key,
            tokens,
            container_ready: OnceCell::new(),
            delegation: Mutex::new(None),
        })
    }

    pub fn container_path(&self) -> String {
        format!("/{}", sign::encode_path(&self.cfg.container))
    }

    pub fn blob_path(&self, name: &str) -> String {
        format!(
            "/{}/{}",
            sign::encode_path(&self.cfg.container),
            sign::encode_path(name)
        )
    }

    pub fn url_for(&self, path: &str, query: &[(&str, String)]) -> String {
        let mut url = format!("{}{}", self.cfg.endpoint, path);
        let mut parts: Vec<String> = query
            .iter()
            .map(|(k, v)| format!("{k}={}", sign::encode_query(v)))
            .collect();
        if let Auth::Sas(sas) = &self.cfg.auth {
            parts.push(sas.clone());
        }
        if !parts.is_empty() {
            url.push('?');
            url.push_str(&parts.join("&"));
        }
        url
    }

    /// Sends a call with retries; maps 404 and failures to errors.
    pub async fn send(&self, call: Call<'_>) -> laravel::Result<reqwest::Response> {
        let mut attempt = 0;
        loop {
            let result = match self.send_once(&call).await {
                Ok(r) => r,
                Err(token_error) => return Err(token_error),
            };
            let retry_after = match &result {
                Ok(r) if is_retryable(r.status()) => Some(retry_after(r)),
                Ok(_) => None,
                Err(e) if e.is_timeout() || e.is_connect() || e.is_request() => Some(None),
                Err(_) => None,
            };
            if let Some(wait) = retry_after
                && attempt < self.cfg.retries
            {
                let backoff = self
                    .cfg
                    .retry_delay
                    .saturating_mul(2u32.saturating_pow(attempt));
                tokio::time::sleep(wait.unwrap_or(backoff).min(Duration::from_secs(30))).await;
                attempt += 1;
                continue;
            }
            let response = result.map_err(|e| {
                laravel::Error::msg(format!("laravel-azure-storage: request failed: {e}"))
            })?;
            return check(response, call.subject).await;
        }
    }

    async fn send_once(
        &self,
        call: &Call<'_>,
    ) -> laravel::Result<Result<reqwest::Response, reqwest::Error>> {
        let url = self.url_for(&call.path, &call.query);
        let mut headers = call.headers.clone();
        headers.push((
            "x-ms-date".into(),
            httpdate::fmt_http_date(SystemTime::now()),
        ));
        headers.push(("x-ms-version".into(), VERSION.into()));
        if call.method != Method::GET && call.method != Method::HEAD {
            headers.push(("content-length".into(), call.body.len().to_string()));
        }
        match &self.cfg.auth {
            Auth::SharedKey { .. } => {
                let parsed = url::Url::parse(&url).expect("endpoint is a URL");
                let to_sign = sign::shared_key_string(
                    call.method.as_str(),
                    &parsed,
                    &self.cfg.account,
                    &headers,
                );
                let signature =
                    sign::hmac_base64(self.key.as_deref().unwrap_or_default(), &to_sign);
                headers.push((
                    "authorization".into(),
                    format!("SharedKey {}:{signature}", self.cfg.account),
                ));
            }
            Auth::Entra(_) => {
                let token = self
                    .tokens
                    .as_ref()
                    .expect("entra auth has tokens")
                    .token(&self.http)
                    .await?;
                headers.push(("authorization".into(), format!("Bearer {token}")));
            }
            Auth::Sas(_) | Auth::Anonymous => {}
        }
        let mut request = self.http.request(call.method.clone(), &url);
        for (k, v) in &headers {
            if k != "content-length" {
                request = request.header(k.as_str(), v.as_str());
            }
        }
        if call.method != Method::GET && call.method != Method::HEAD {
            request = request.body(call.body.clone());
        }
        Ok(request.send().await)
    }

    /// Creates the container once when `create_container` is on.
    pub async fn ensure_container(&self) -> laravel::Result<()> {
        if !self.cfg.create_container {
            return Ok(());
        }
        self.container_ready
            .get_or_try_init(|| async {
                self.create_container().await?;
                Ok::<_, laravel::Error>(())
            })
            .await?;
        Ok(())
    }

    /// Creates the container; an existing one is fine.
    pub async fn create_container(&self) -> laravel::Result<()> {
        let call = Call::new(Method::PUT, self.container_path(), "").query("restype", "container");
        match self.send(call).await {
            Ok(_) => Ok(()),
            Err(e) if e.is::<AlreadyExists>() => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// A user delegation key valid until at least `until`.
    pub async fn delegation_key(&self, until: SystemTime) -> laravel::Result<DelegationKey> {
        let mut cached = self.delegation.lock().await;
        if let Some((key, expiry)) = cached.as_ref()
            && *expiry >= until
        {
            return Ok(key.clone());
        }
        let now = SystemTime::now();
        let expiry = until
            .max(now + Duration::from_secs(3600))
            .min(now + Duration::from_secs(7 * 24 * 3600 - 60));
        let body = format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?><KeyInfo><Start>{}</Start><Expiry>{}</Expiry></KeyInfo>",
            crate::disk::iso(now - Duration::from_secs(300)),
            crate::disk::iso(expiry)
        );
        let call = Call::new(Method::POST, "/".into(), "")
            .query("restype", "service")
            .query("comp", "userdelegationkey")
            .header("content-type", "application/xml")
            .body(Bytes::from(body));
        let xml = self.send(call).await?.text().await.map_err(read_error)?;
        let get = |tag| crate::xml::value(&xml, tag).unwrap_or_default();
        let key = DelegationKey {
            oid: get("SignedOid"),
            tid: get("SignedTid"),
            start: get("SignedStart"),
            expiry: get("SignedExpiry"),
            service: get("SignedService"),
            version: get("SignedVersion"),
            value: get("Value"),
        };
        *cached = Some((key.clone(), expiry));
        Ok(key)
    }

    pub fn key(&self) -> Option<&[u8]> {
        self.key.as_deref()
    }
}

fn is_retryable(status: StatusCode) -> bool {
    matches!(status.as_u16(), 408 | 429 | 500 | 502 | 503 | 504)
}

fn retry_after(r: &reqwest::Response) -> Option<Duration> {
    r.headers()
        .get("retry-after")?
        .to_str()
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()
        .map(Duration::from_secs)
}

pub(crate) fn read_error(e: reqwest::Error) -> laravel::Error {
    laravel::Error::msg(format!(
        "laravel-azure-storage: reading the response failed: {e}"
    ))
}

async fn check(response: reqwest::Response, subject: &str) -> laravel::Result<reqwest::Response> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let code = response
        .headers()
        .get("x-ms-error-code")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let body = response.text().await.unwrap_or_default();
    let message = crate::xml::value(&body, "Message").unwrap_or(body);
    match (status.as_u16(), code.as_str()) {
        (404, "BlobNotFound" | "ResourceNotFound" | "") => Err(laravel::Error::new(
            404,
            NotFound {
                path: subject.to_owned(),
            },
        )),
        (409 | 412, "BlobAlreadyExists" | "ContainerAlreadyExists" | "ConditionNotMet") => {
            Err(laravel::Error::new(
                409,
                AlreadyExists {
                    path: subject.to_owned(),
                },
            ))
        }
        _ => Err(laravel::Error::new(
            if status.is_server_error() {
                502
            } else {
                status.as_u16()
            },
            AzureError {
                status: status.as_u16(),
                code,
                message: message.lines().next().unwrap_or_default().to_owned(),
            },
        )),
    }
}

/// Polls an async server-side copy until it leaves `pending`.
pub(crate) async fn wait_for_copy(
    remote: &Arc<Remote>,
    name: &str,
    subject: &str,
) -> laravel::Result<()> {
    let started = Instant::now();
    loop {
        let r = remote
            .send(Call::new(Method::HEAD, remote.blob_path(name), subject))
            .await?;
        let status = r
            .headers()
            .get("x-ms-copy-status")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("success")
            .to_owned();
        match status.as_str() {
            "pending" if started.elapsed() < Duration::from_secs(300) => {
                tokio::time::sleep(Duration::from_millis(250)).await
            }
            "success" => return Ok(()),
            other => {
                return Err(laravel::Error::msg(format!(
                    "laravel-azure-storage: copy to {subject} ended as {other}"
                )));
            }
        }
    }
}
