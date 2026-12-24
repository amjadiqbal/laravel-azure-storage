//! [`AzureDisk`]: the same operations as `laravel::storage::Disk`, on Azure Blob Storage.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use bytes::{Bytes, BytesMut};
use futures_util::stream::{self, FuturesUnordered};
use futures_util::{Stream, StreamExt, TryStreamExt};
use laravel::storage::{ByteStream, Contents, EntryStream};
use md5::{Digest, Md5};
use reqwest::Method;

use crate::config::{Auth, AzureDiskConfig};
use crate::error::{AlreadyExists, InvalidPath, NotFound, TooLarge, Unsupported};
use crate::remote::{Call, Remote, read_error, wait_for_copy};
use crate::sign::{self, SasParams};

/// A blob's properties.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct BlobMetadata {
    /// Size in bytes.
    pub size: u64,
    /// MIME type.
    pub content_type: Option<String>,
    /// Last write.
    pub last_modified: Option<SystemTime>,
    /// ETag, quoted as Azure sends it.
    pub etag: Option<String>,
    /// Base64 MD5 of the whole blob, when Azure has one.
    pub content_md5: Option<String>,
    /// `Cache-Control`.
    pub cache_control: Option<String>,
    /// `Content-Disposition`.
    pub content_disposition: Option<String>,
    /// Access tier, such as `Hot`, `Cool`, `Cold` or `Archive`.
    pub access_tier: Option<String>,
    /// Custom metadata (`x-ms-meta-*`), names lowercase.
    pub metadata: BTreeMap<String, String>,
}

/// A file opened for streaming.
pub struct ReadBlob {
    /// Its properties.
    pub metadata: BlobMetadata,
    /// Its bytes.
    pub stream: ByteStream,
}

impl std::fmt::Debug for ReadBlob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReadBlob")
            .field("metadata", &self.metadata)
            .finish_non_exhaustive()
    }
}

/// Headers, metadata, tier and tags for a write.
///
/// ```
/// use laravel_azure_storage::PutOptions;
/// let options = PutOptions::new().content_type("application/pdf").cache_control("max-age=31536000").meta("owner", "42").tier("Cool");
/// # let _ = options;
/// ```
#[derive(Debug, Clone, Default)]
#[must_use]
pub struct PutOptions {
    content_type: Option<String>,
    cache_control: Option<String>,
    content_disposition: Option<String>,
    content_encoding: Option<String>,
    content_language: Option<String>,
    metadata: BTreeMap<String, String>,
    tier: Option<String>,
    tags: BTreeMap<String, String>,
    if_absent: bool,
}

impl PutOptions {
    /// No options: the MIME type is guessed from the path.
    pub fn new() -> Self {
        Self::default()
    }
    /// Sets the MIME type.
    pub fn content_type(mut self, v: &str) -> Self {
        self.content_type = Some(v.into());
        self
    }
    /// Sets `Cache-Control`.
    pub fn cache_control(mut self, v: &str) -> Self {
        self.cache_control = Some(v.into());
        self
    }
    /// Sets `Content-Disposition`.
    pub fn content_disposition(mut self, v: &str) -> Self {
        self.content_disposition = Some(v.into());
        self
    }
    /// Sets `Content-Encoding`.
    pub fn content_encoding(mut self, v: &str) -> Self {
        self.content_encoding = Some(v.into());
        self
    }
    /// Sets `Content-Language`.
    pub fn content_language(mut self, v: &str) -> Self {
        self.content_language = Some(v.into());
        self
    }
    /// Adds a custom metadata entry (name is lowercased).
    pub fn meta(mut self, name: &str, value: &str) -> Self {
        self.metadata
            .insert(name.to_ascii_lowercase(), value.into());
        self
    }
    /// Sets the access tier: `Hot`, `Cool`, `Cold` or `Archive`.
    pub fn tier(mut self, tier: &str) -> Self {
        self.tier = Some(tier.into());
        self
    }
    /// Adds a blob index tag.
    pub fn tag(mut self, key: &str, value: &str) -> Self {
        self.tags.insert(key.into(), value.into());
        self
    }
    /// Fails with [`AlreadyExists`] instead of replacing a file.
    pub fn if_absent(mut self) -> Self {
        self.if_absent = true;
        self
    }

    fn headers(&self, path: &str) -> Vec<(String, String)> {
        let mut h = vec![(
            "x-ms-blob-content-type".to_owned(),
            self.content_type.clone().unwrap_or_else(|| guess(path)),
        )];
        let mut add = |k: &str, v: &Option<String>| {
            if let Some(v) = v {
                h.push((k.to_owned(), v.clone()));
            }
        };
        add("x-ms-blob-cache-control", &self.cache_control);
        add("x-ms-blob-content-disposition", &self.content_disposition);
        add("x-ms-blob-content-encoding", &self.content_encoding);
        add("x-ms-blob-content-language", &self.content_language);
        add("x-ms-access-tier", &self.tier);
        for (k, v) in &self.metadata {
            h.push((format!("x-ms-meta-{k}"), v.clone()));
        }
        if !self.tags.is_empty() {
            h.push((
                "x-ms-tags".into(),
                self.tags
                    .iter()
                    .map(|(k, v)| format!("{}={}", sign::encode_query(k), sign::encode_query(v)))
                    .collect::<Vec<_>>()
                    .join("&"),
            ));
        }
        if self.if_absent {
            h.push(("if-none-match".into(), "*".into()));
        }
        h
    }
}

/// When a temporary URL stops working.
#[derive(Debug, Clone, Copy)]
pub struct Expiry(pub SystemTime);

impl From<Duration> for Expiry {
    fn from(d: Duration) -> Self {
        Self(SystemTime::now() + d)
    }
}
impl From<SystemTime> for Expiry {
    fn from(t: SystemTime) -> Self {
        Self(t)
    }
}

/// Response headers a temporary download URL makes Azure send.
#[derive(Debug, Clone, Default)]
#[must_use]
pub struct TemporaryUrlOptions {
    /// Download with this file name (`Content-Disposition: attachment`).
    pub download_as: Option<String>,
    /// Override `Content-Type`.
    pub content_type: Option<String>,
    /// Override `Cache-Control`.
    pub cache_control: Option<String>,
    /// Override `Content-Disposition` (wins over `download_as`).
    pub content_disposition: Option<String>,
}

/// A temporary upload URL: the browser sends `PUT` with these headers and the file as the body.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct UploadUrl {
    /// The signed URL.
    pub url: String,
    /// Always `PUT`.
    pub method: &'static str,
    /// Headers the client must send.
    pub headers: Vec<(String, String)>,
}

/// Public read access of the container.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Visibility {
    /// Anyone can read blobs by URL.
    Public,
    /// Requests need auth or a SAS.
    Private,
}

#[derive(Debug, Clone)]
struct MemBlob {
    data: Bytes,
    meta: BlobMetadata,
    tags: BTreeMap<String, String>,
}

#[derive(Debug, Default)]
pub(crate) struct Memory {
    name: String,
    blobs: Mutex<BTreeMap<String, MemBlob>>,
    public: AtomicBool,
    etag: AtomicU64,
}

#[derive(Debug)]
enum Backend {
    Remote(Arc<Remote>),
    Memory(Arc<Memory>),
}

/// An Azure Blob Storage disk.
///
/// Its methods match `laravel::storage::Disk` (put, get, read_stream, write_stream, exists, metadata,
/// delete, copy, move_to, files, directories, url, temporary_url, temporary_upload_url, download,
/// response), plus Azure extras: metadata, tiers, tags, conditional writes and checksums.
///
/// ```no_run
/// # async fn example() -> laravel::Result<()> {
/// let disk = laravel_azure_storage::disk("azure").await?;
/// disk.put("invoices/1042.pdf", "%PDF-…").await?;
/// let link = disk.temporary_url("invoices/1042.pdf", std::time::Duration::from_secs(600)).await?;
/// # let _ = link; Ok(()) }
/// ```
#[derive(Debug, Clone)]
pub struct AzureDisk(Arc<Backend>);

pub(crate) fn iso(t: SystemTime) -> String {
    jiff::Timestamp::try_from(t).map_or_else(
        |_| "1970-01-01T00:00:00Z".into(),
        |ts| ts.strftime("%Y-%m-%dT%H:%M:%SZ").to_string(),
    )
}

fn guess(path: &str) -> String {
    mime_guess::from_path(path)
        .first_or_octet_stream()
        .essence_str()
        .to_owned()
}

fn validate(path: &str) -> laravel::Result<String> {
    let bad = |reason| {
        Err(laravel::Error::new(
            400,
            InvalidPath {
                path: path.to_owned(),
                reason,
            },
        ))
    };
    if path.starts_with('/') {
        return bad("it is absolute");
    }
    if path.contains('\\') {
        return bad("it has a backslash");
    }
    if path.split('/').any(|s| s == ".." || s == ".") {
        return bad("it has a `.` or `..` segment");
    }
    Ok(path.trim_end_matches('/').to_owned())
}

fn not_found(path: &str) -> laravel::Error {
    laravel::Error::new(
        404,
        NotFound {
            path: path.to_owned(),
        },
    )
}

fn unsupported(message: &str) -> laravel::Error {
    laravel::Error::new(
        501,
        Unsupported(format!("laravel-azure-storage: {message}")),
    )
}

fn header(r: &reqwest::Response, name: &str) -> Option<String> {
    r.headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
}

fn metadata_from(r: &reqwest::Response) -> BlobMetadata {
    let size = header(r, "content-range")
        .and_then(|v| v.rsplit('/').next().and_then(|n| n.parse().ok()))
        .or_else(|| header(r, "content-length").and_then(|v| v.parse().ok()))
        .unwrap_or(0);
    let mut metadata = BTreeMap::new();
    for (k, v) in r.headers() {
        if let Some(name) = k.as_str().strip_prefix("x-ms-meta-") {
            metadata.insert(name.to_owned(), v.to_str().unwrap_or_default().to_owned());
        }
    }
    BlobMetadata {
        size,
        content_type: header(r, "content-type"),
        last_modified: header(r, "last-modified").and_then(|v| httpdate::parse_http_date(&v).ok()),
        etag: header(r, "etag"),
        content_md5: header(r, "x-ms-blob-content-md5").or_else(|| {
            if header(r, "content-range").is_none() {
                header(r, "content-md5")
            } else {
                None
            }
        }),
        cache_control: header(r, "cache-control"),
        content_disposition: header(r, "content-disposition"),
        access_tier: header(r, "x-ms-access-tier"),
        metadata,
    }
}

impl AzureDisk {
    /// A disk on Azure (or Azurite). No request is sent until the first operation.
    ///
    /// # Errors
    ///
    /// Fails when the account key isn't base64.
    pub fn new(config: AzureDiskConfig) -> laravel::Result<Self> {
        Ok(Self(Arc::new(Backend::Remote(Arc::new(Remote::new(
            config,
        )?)))))
    }

    /// An in-memory disk for tests: same API, no network. [`fake`](crate::fake) puts one in place of a named disk.
    pub fn memory(name: &str) -> Self {
        Self(Arc::new(Backend::Memory(Arc::new(Memory {
            name: name.into(),
            ..Memory::default()
        }))))
    }

    /// The disk's configuration, or `None` for an in-memory disk.
    pub fn config(&self) -> Option<&AzureDiskConfig> {
        match &*self.0 {
            Backend::Remote(r) => Some(&r.cfg),
            Backend::Memory(_) => None,
        }
    }

    /// Whether this is an in-memory (fake) disk.
    pub fn is_fake(&self) -> bool {
        matches!(&*self.0, Backend::Memory(_))
    }

    fn full(&self, path: &str) -> laravel::Result<String> {
        let path = validate(path)?;
        Ok(match &*self.0 {
            Backend::Remote(r) if !r.cfg.prefix.is_empty() => {
                if path.is_empty() {
                    r.cfg.prefix.clone()
                } else {
                    format!("{}/{path}", r.cfg.prefix)
                }
            }
            _ => path,
        })
    }

    fn relative(&self, name: &str) -> String {
        match &*self.0 {
            Backend::Remote(r) if !r.cfg.prefix.is_empty() => name
                .strip_prefix(&r.cfg.prefix)
                .map_or(name, |s| s.trim_start_matches('/'))
                .to_owned(),
            _ => name.to_owned(),
        }
    }

    // ---- writes ----

    /// Writes `contents` to `path`, replacing any file there.
    ///
    /// # Errors
    ///
    /// Fails for an invalid path or when Azure refuses the write.
    pub async fn put(&self, path: &str, contents: impl Contents) -> laravel::Result<()> {
        self.put_with(path, contents, &PutOptions::new()).await
    }

    /// Writes with headers, metadata, tier and tags.
    ///
    /// # Errors
    ///
    /// As [`put`](Self::put); with [`PutOptions::if_absent`], [`AlreadyExists`] when a file is there.
    pub async fn put_with(
        &self,
        path: &str,
        contents: impl Contents,
        options: &PutOptions,
    ) -> laravel::Result<()> {
        let bytes = contents.into_bytes();
        self.write_stream_with(
            path,
            stream::iter([Ok::<_, laravel::Error>(bytes)]),
            options,
        )
        .await
    }

    /// Writes only when no file is at `path`; returns `false` when one was.
    ///
    /// # Errors
    ///
    /// As [`put`](Self::put).
    pub async fn put_if_absent(
        &self,
        path: &str,
        contents: impl Contents,
    ) -> laravel::Result<bool> {
        match self
            .put_with(path, contents, &PutOptions::new().if_absent())
            .await
        {
            Ok(()) => Ok(true),
            Err(e) if e.is::<AlreadyExists>() => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Streams to `path`: one request for small files, parallel blocks for large ones, with an MD5
    /// of the whole file stored on the blob.
    ///
    /// # Errors
    ///
    /// Fails when the stream yields an error or Azure refuses a block.
    pub async fn write_stream<S, E>(&self, path: &str, stream: S) -> laravel::Result<()>
    where
        S: Stream<Item = Result<Bytes, E>> + Send + 'static,
        E: Into<laravel::Error> + 'static,
    {
        self.write_stream_with(path, stream, &PutOptions::new())
            .await
    }

    /// [`write_stream`](Self::write_stream) with options.
    ///
    /// # Errors
    ///
    /// As [`write_stream`](Self::write_stream).
    pub async fn write_stream_with<S, E>(
        &self,
        path: &str,
        stream: S,
        options: &PutOptions,
    ) -> laravel::Result<()>
    where
        S: Stream<Item = Result<Bytes, E>> + Send + 'static,
        E: Into<laravel::Error> + 'static,
    {
        let name = self.full(path)?;
        let mut stream: Pin<Box<dyn Stream<Item = laravel::Result<Bytes>> + Send>> =
            Box::pin(stream.map_err(Into::into));
        match &*self.0 {
            Backend::Memory(m) => {
                let mut data = BytesMut::new();
                while let Some(chunk) = stream.next().await {
                    data.extend_from_slice(&chunk?);
                }
                let data = data.freeze();
                let mut blobs = m.blobs.lock().unwrap_or_else(PoisonError::into_inner);
                if options.if_absent && blobs.contains_key(&name) {
                    return Err(laravel::Error::new(
                        409,
                        AlreadyExists { path: path.into() },
                    ));
                }
                let meta = BlobMetadata {
                    size: data.len() as u64,
                    content_type: Some(options.content_type.clone().unwrap_or_else(|| guess(path))),
                    last_modified: Some(SystemTime::now()),
                    etag: Some(format!(
                        "\"0x{:X}\"",
                        m.etag.fetch_add(1, Ordering::Relaxed) + 1
                    )),
                    content_md5: Some(STANDARD.encode(Md5::digest(&data))),
                    cache_control: options.cache_control.clone(),
                    content_disposition: options.content_disposition.clone(),
                    access_tier: Some(options.tier.clone().unwrap_or_else(|| "Hot".into())),
                    metadata: options.metadata.clone(),
                };
                blobs.insert(
                    name,
                    MemBlob {
                        data,
                        meta,
                        tags: options.tags.clone(),
                    },
                );
                Ok(())
            }
            Backend::Remote(r) => upload(r, &name, path, &mut stream, options).await,
        }
    }

    /// Streams the local file at `file` to `directory/<its file name>`; returns the stored path.
    ///
    /// # Errors
    ///
    /// Fails when the file can't be read or the upload fails.
    pub async fn put_file(
        &self,
        directory: &str,
        file: impl AsRef<Path>,
    ) -> laravel::Result<String> {
        let file = file.as_ref();
        let name = file
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| laravel::Error::msg("laravel-azure-storage: the file has no name"))?
            .to_owned();
        self.put_file_as(directory, file, &name).await
    }

    /// Streams the local file at `file` to `directory/name`; returns the stored path.
    ///
    /// # Errors
    ///
    /// As [`put_file`](Self::put_file).
    pub async fn put_file_as(
        &self,
        directory: &str,
        file: impl AsRef<Path>,
        name: &str,
    ) -> laravel::Result<String> {
        let directory = directory.trim_matches('/');
        let path = if directory.is_empty() {
            name.to_owned()
        } else {
            format!("{directory}/{name}")
        };
        let handle = tokio::fs::File::open(file.as_ref()).await.map_err(|e| {
            laravel::Error::msg(format!(
                "laravel-azure-storage: can't open {}: {e}",
                file.as_ref().display()
            ))
        })?;
        let stream = tokio_util::io::ReaderStream::new(handle).map_err(|e| {
            laravel::Error::msg(format!(
                "laravel-azure-storage: reading the file failed: {e}"
            ))
        });
        self.write_stream(&path, stream).await?;
        Ok(path)
    }

    // ---- reads ----

    /// Opens `path` for streaming.
    ///
    /// # Errors
    ///
    /// [`NotFound`] when it doesn't exist.
    pub async fn read_stream(&self, path: &str) -> laravel::Result<ReadBlob> {
        self.read(path, None).await
    }

    /// Opens bytes `start..start + length` (or to the end) of `path`.
    ///
    /// # Errors
    ///
    /// [`NotFound`] when it doesn't exist.
    pub async fn read_range(
        &self,
        path: &str,
        start: u64,
        length: Option<u64>,
    ) -> laravel::Result<ReadBlob> {
        self.read(path, Some((start, length))).await
    }

    async fn read(
        &self,
        path: &str,
        range: Option<(u64, Option<u64>)>,
    ) -> laravel::Result<ReadBlob> {
        let name = self.full(path)?;
        match &*self.0 {
            Backend::Memory(m) => {
                let blob = m
                    .blobs
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .get(&name)
                    .cloned()
                    .ok_or_else(|| not_found(path))?;
                let data = match range {
                    None => blob.data,
                    Some((start, len)) => {
                        let start = usize::try_from(start)
                            .unwrap_or(usize::MAX)
                            .min(blob.data.len());
                        let end = len.map_or(blob.data.len(), |l| {
                            start
                                .saturating_add(usize::try_from(l).unwrap_or(usize::MAX))
                                .min(blob.data.len())
                        });
                        blob.data.slice(start..end)
                    }
                };
                Ok(ReadBlob {
                    metadata: blob.meta,
                    stream: Box::pin(stream::iter([Ok(data)])),
                })
            }
            Backend::Remote(r) => {
                let mut call = Call::new(Method::GET, r.blob_path(&name), path);
                if let Some((start, len)) = range {
                    let end = len
                        .map(|l| (start + l).saturating_sub(1).to_string())
                        .unwrap_or_default();
                    call = call.header("x-ms-range", format!("bytes={start}-{end}"));
                }
                let response = r.send(call).await?;
                let metadata = metadata_from(&response);
                let stream: ByteStream = Box::pin(response.bytes_stream().map_err(read_error));
                Ok(ReadBlob { metadata, stream })
            }
        }
    }

    /// Reads the whole file.
    ///
    /// # Errors
    ///
    /// [`NotFound`] when it doesn't exist.
    pub async fn get(&self, path: &str) -> laravel::Result<Bytes> {
        self.get_with_limit(path, u64::MAX).await
    }

    /// Reads the whole file, failing with [`TooLarge`] past `limit` bytes.
    ///
    /// # Errors
    ///
    /// [`NotFound`] or [`TooLarge`].
    pub async fn get_with_limit(&self, path: &str, limit: u64) -> laravel::Result<Bytes> {
        let mut file = self.read_stream(path).await?;
        if file.metadata.size > limit {
            return Err(laravel::Error::new(
                413,
                TooLarge {
                    path: path.into(),
                    limit,
                },
            ));
        }
        let mut out = BytesMut::with_capacity(
            usize::try_from(file.metadata.size)
                .unwrap_or(0)
                .min(64 * 1024 * 1024),
        );
        while let Some(chunk) = file.stream.next().await {
            out.extend_from_slice(&chunk?);
            if out.len() as u64 > limit {
                return Err(laravel::Error::new(
                    413,
                    TooLarge {
                        path: path.into(),
                        limit,
                    },
                ));
            }
        }
        Ok(out.freeze())
    }

    /// Reads and parses a JSON file.
    ///
    /// # Errors
    ///
    /// [`NotFound`], or a 500 when it isn't valid JSON for `T`.
    pub async fn json<T: serde::de::DeserializeOwned>(&self, path: &str) -> laravel::Result<T> {
        let bytes = self.get(path).await?;
        serde_json::from_slice(&bytes).map_err(|e| {
            laravel::Error::msg(format!(
                "laravel-azure-storage: {path} isn't valid JSON: {e}"
            ))
        })
    }

    /// The file's properties and custom metadata.
    ///
    /// # Errors
    ///
    /// [`NotFound`] when it doesn't exist.
    pub async fn metadata(&self, path: &str) -> laravel::Result<BlobMetadata> {
        let name = self.full(path)?;
        match &*self.0 {
            Backend::Memory(m) => m
                .blobs
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&name)
                .map(|b| b.meta.clone())
                .ok_or_else(|| not_found(path)),
            Backend::Remote(r) => Ok(metadata_from(
                &r.send(Call::new(Method::HEAD, r.blob_path(&name), path))
                    .await?,
            )),
        }
    }

    /// Whether `path` exists.
    ///
    /// # Errors
    ///
    /// Fails when Azure can't be asked.
    pub async fn exists(&self, path: &str) -> laravel::Result<bool> {
        match self.metadata(path).await {
            Ok(_) => Ok(true),
            Err(e) if e.is::<NotFound>() => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Whether `path` doesn't exist.
    ///
    /// # Errors
    ///
    /// As [`exists`](Self::exists).
    pub async fn missing(&self, path: &str) -> laravel::Result<bool> {
        Ok(!self.exists(path).await?)
    }

    /// Size in bytes.
    ///
    /// # Errors
    ///
    /// [`NotFound`].
    pub async fn size(&self, path: &str) -> laravel::Result<u64> {
        Ok(self.metadata(path).await?.size)
    }

    /// Last write.
    ///
    /// # Errors
    ///
    /// [`NotFound`].
    pub async fn last_modified(&self, path: &str) -> laravel::Result<Option<SystemTime>> {
        Ok(self.metadata(path).await?.last_modified)
    }

    /// MIME type.
    ///
    /// # Errors
    ///
    /// [`NotFound`].
    pub async fn mime_type(&self, path: &str) -> laravel::Result<Option<String>> {
        Ok(self.metadata(path).await?.content_type)
    }

    /// Base64 MD5 of the file, as Azure stores it.
    ///
    /// # Errors
    ///
    /// [`NotFound`].
    pub async fn checksum(&self, path: &str) -> laravel::Result<Option<String>> {
        Ok(self.metadata(path).await?.content_md5)
    }

    // ---- Azure extras ----

    /// Replaces the file's custom metadata.
    ///
    /// # Errors
    ///
    /// [`NotFound`].
    pub async fn set_metadata(
        &self,
        path: &str,
        metadata: &BTreeMap<String, String>,
    ) -> laravel::Result<()> {
        let name = self.full(path)?;
        match &*self.0 {
            Backend::Memory(m) => {
                let mut blobs = m.blobs.lock().unwrap_or_else(PoisonError::into_inner);
                let blob = blobs.get_mut(&name).ok_or_else(|| not_found(path))?;
                blob.meta.metadata = metadata
                    .iter()
                    .map(|(k, v)| (k.to_ascii_lowercase(), v.clone()))
                    .collect();
                Ok(())
            }
            Backend::Remote(r) => {
                let mut call =
                    Call::new(Method::PUT, r.blob_path(&name), path).query("comp", "metadata");
                for (k, v) in metadata {
                    call = call.header(&format!("x-ms-meta-{}", k.to_ascii_lowercase()), v.clone());
                }
                r.send(call).await.map(drop)
            }
        }
    }

    /// Moves the file to an access tier: `Hot`, `Cool`, `Cold` or `Archive`.
    ///
    /// # Errors
    ///
    /// [`NotFound`], or when the account doesn't allow the tier.
    pub async fn set_tier(&self, path: &str, tier: &str) -> laravel::Result<()> {
        let name = self.full(path)?;
        match &*self.0 {
            Backend::Memory(m) => {
                let mut blobs = m.blobs.lock().unwrap_or_else(PoisonError::into_inner);
                blobs
                    .get_mut(&name)
                    .ok_or_else(|| not_found(path))?
                    .meta
                    .access_tier = Some(tier.into());
                Ok(())
            }
            Backend::Remote(r) => r
                .send(
                    Call::new(Method::PUT, r.blob_path(&name), path)
                        .query("comp", "tier")
                        .header("x-ms-access-tier", tier),
                )
                .await
                .map(drop),
        }
    }

    /// The file's blob index tags.
    ///
    /// # Errors
    ///
    /// [`NotFound`].
    pub async fn tags(&self, path: &str) -> laravel::Result<BTreeMap<String, String>> {
        let name = self.full(path)?;
        match &*self.0 {
            Backend::Memory(m) => m
                .blobs
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&name)
                .map(|b| b.tags.clone())
                .ok_or_else(|| not_found(path)),
            Backend::Remote(r) => {
                let xml = r
                    .send(Call::new(Method::GET, r.blob_path(&name), path).query("comp", "tags"))
                    .await?
                    .text()
                    .await
                    .map_err(read_error)?;
                Ok(crate::xml::sections(&xml, "Tag")
                    .into_iter()
                    .map(|t| {
                        (
                            crate::xml::value(t, "Key").unwrap_or_default(),
                            crate::xml::value(t, "Value").unwrap_or_default(),
                        )
                    })
                    .collect())
            }
        }
    }

    /// Replaces the file's blob index tags.
    ///
    /// # Errors
    ///
    /// [`NotFound`].
    pub async fn set_tags(
        &self,
        path: &str,
        tags: &BTreeMap<String, String>,
    ) -> laravel::Result<()> {
        let name = self.full(path)?;
        match &*self.0 {
            Backend::Memory(m) => {
                let mut blobs = m.blobs.lock().unwrap_or_else(PoisonError::into_inner);
                blobs
                    .get_mut(&name)
                    .ok_or_else(|| not_found(path))?
                    .tags
                    .clone_from(tags);
                Ok(())
            }
            Backend::Remote(r) => {
                let set: String = tags
                    .iter()
                    .map(|(k, v)| {
                        format!(
                            "<Tag><Key>{}</Key><Value>{}</Value></Tag>",
                            crate::xml::escape(k),
                            crate::xml::escape(v)
                        )
                    })
                    .collect();
                let body = format!(
                    "<?xml version=\"1.0\" encoding=\"utf-8\"?><Tags><TagSet>{set}</TagSet></Tags>"
                );
                let call = Call::new(Method::PUT, r.blob_path(&name), path)
                    .query("comp", "tags")
                    .header("content-type", "application/xml")
                    .body(Bytes::from(body));
                r.send(call).await.map(drop)
            }
        }
    }

    // ---- delete, copy, move ----

    /// Deletes `path`. A missing file is fine.
    ///
    /// # Errors
    ///
    /// Fails when Azure refuses.
    pub async fn delete(&self, path: &str) -> laravel::Result<()> {
        let name = self.full(path)?;
        match &*self.0 {
            Backend::Memory(m) => {
                m.blobs
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&name);
                Ok(())
            }
            Backend::Remote(r) => match r
                .send(
                    Call::new(Method::DELETE, r.blob_path(&name), path)
                        .header("x-ms-delete-snapshots", "include"),
                )
                .await
            {
                Ok(_) => Ok(()),
                Err(e) if e.is::<NotFound>() => Ok(()),
                Err(e) => Err(e),
            },
        }
    }

    /// Deletes every file under `directory`.
    ///
    /// # Errors
    ///
    /// Fails when listing or a delete fails.
    pub async fn delete_directory(&self, directory: &str) -> laravel::Result<()> {
        let files: Vec<String> = self.all_files(directory).try_collect().await?;
        let mut deletes = stream::iter(
            files
                .into_iter()
                .map(|f| async move { self.delete(&f).await }),
        )
        .buffer_unordered(8);
        while let Some(result) = deletes.next().await {
            result?;
        }
        Ok(())
    }

    /// Copies `path` to `destination` on this disk (server-side).
    ///
    /// # Errors
    ///
    /// [`NotFound`] when the source doesn't exist.
    pub async fn copy(&self, path: &str, destination: &str) -> laravel::Result<()> {
        let from = self.full(path)?;
        let to = self.full(destination)?;
        match &*self.0 {
            Backend::Memory(m) => {
                let mut blobs = m.blobs.lock().unwrap_or_else(PoisonError::into_inner);
                let blob = blobs.get(&from).cloned().ok_or_else(|| not_found(path))?;
                blobs.insert(to, blob);
                Ok(())
            }
            Backend::Remote(r) => {
                r.ensure_container().await?;
                if !self.exists(path).await? {
                    return Err(not_found(path));
                }
                let source = r.url_for(&r.blob_path(&from), &[]);
                r.send(
                    Call::new(Method::PUT, r.blob_path(&to), destination)
                        .header("x-ms-copy-source", source),
                )
                .await?;
                wait_for_copy(r, &to, destination).await
            }
        }
    }

    /// Moves `path` to `destination` on this disk.
    ///
    /// # Errors
    ///
    /// As [`copy`](Self::copy).
    pub async fn move_to(&self, path: &str, destination: &str) -> laravel::Result<()> {
        self.copy(path, destination).await?;
        self.delete(path).await
    }

    /// Streams `path` to the same path on any Laravel disk (local, S3, Laravel Cloud).
    ///
    /// # Errors
    ///
    /// [`NotFound`], or when the destination write fails.
    pub async fn copy_to_disk(
        &self,
        destination: &laravel::storage::Disk,
        path: &str,
    ) -> laravel::Result<()> {
        let file = self.read_stream(path).await?;
        destination.write_stream(path, file.stream).await
    }

    /// Streams `path` from any Laravel disk to the same path here.
    ///
    /// # Errors
    ///
    /// When the source can't be read or the upload fails.
    pub async fn copy_from_disk(
        &self,
        source: &laravel::storage::Disk,
        path: &str,
    ) -> laravel::Result<()> {
        let file = source.read_stream(path).await?;
        let options = file
            .metadata
            .content_type
            .as_deref()
            .map_or_else(PutOptions::new, |t| PutOptions::new().content_type(t));
        self.write_stream_with(path, file.stream, &options).await
    }

    // ---- listing ----

    /// Files directly in `directory`.
    pub fn files(&self, directory: &str) -> EntryStream {
        self.list(directory, false, false)
    }
    /// Files in `directory` and below.
    pub fn all_files(&self, directory: &str) -> EntryStream {
        self.list(directory, true, false)
    }
    /// Directories directly in `directory`.
    pub fn directories(&self, directory: &str) -> EntryStream {
        self.list(directory, false, true)
    }
    /// Directories in `directory` and below.
    pub fn all_directories(&self, directory: &str) -> EntryStream {
        let this = self.clone();
        let directory = directory.to_owned();
        Box::pin(
            stream::once(async move {
                let files: Vec<String> = this.all_files(&directory).try_collect().await?;
                let base = directory.trim_matches('/').to_owned();
                let mut dirs = BTreeSet::new();
                for f in files {
                    let mut parent = f.as_str();
                    while let Some((p, _)) = parent.rsplit_once('/') {
                        if p.len() <= base.len() {
                            break;
                        }
                        dirs.insert(p.to_owned());
                        parent = p;
                    }
                }
                Ok::<_, laravel::Error>(stream::iter(dirs.into_iter().map(Ok)))
            })
            .try_flatten(),
        )
    }

    fn list(&self, directory: &str, recursive: bool, directories: bool) -> EntryStream {
        let prefix = match self.full(directory) {
            Ok(p) if p.is_empty() => String::new(),
            Ok(p) => format!("{p}/"),
            Err(e) => return Box::pin(stream::once(async { Err(e) })),
        };
        let this = self.clone();
        match &*self.0 {
            Backend::Memory(m) => {
                let names: Vec<String> = m
                    .blobs
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .keys()
                    .filter(|k| k.starts_with(&prefix))
                    .cloned()
                    .collect();
                let mut out = BTreeSet::new();
                for name in names {
                    let rest = &name[prefix.len()..];
                    match (rest.split_once('/'), directories, recursive) {
                        (None, false, _) | (Some(_), false, true) => {
                            out.insert(name.clone());
                        }
                        (Some((dir, _)), true, false) => {
                            out.insert(format!("{prefix}{dir}"));
                        }
                        _ => {}
                    }
                }
                Box::pin(stream::iter(out.into_iter().map(Ok)))
            }
            Backend::Remote(r) => {
                let r = Arc::clone(r);
                Box::pin(
                    stream::try_unfold(Some(String::new()), move |marker| {
                        let r = Arc::clone(&r);
                        let prefix = prefix.clone();
                        let this = this.clone();
                        async move {
                            let Some(marker) = marker else {
                                return Ok(None);
                            };
                            let mut call = Call::new(Method::GET, r.container_path(), "")
                                .query("restype", "container")
                                .query("comp", "list")
                                .query("maxresults", "5000");
                            if !prefix.is_empty() {
                                call = call.query("prefix", prefix.clone());
                            }
                            if !recursive {
                                call = call.query("delimiter", "/");
                            }
                            if !marker.is_empty() {
                                call = call.query("marker", marker);
                            }
                            let xml = match r.send(call).await {
                                Ok(resp) => resp.text().await.map_err(read_error)?,
                                Err(e) if e.is::<NotFound>() => return Ok(None),
                                Err(e) => return Err(e),
                            };
                            let names: Vec<String> = if directories {
                                crate::xml::sections(&xml, "BlobPrefix")
                                    .into_iter()
                                    .filter_map(|s| crate::xml::value(s, "Name"))
                                    .map(|n| this.relative(n.trim_end_matches('/')))
                                    .collect()
                            } else {
                                crate::xml::sections(&xml, "Blob")
                                    .into_iter()
                                    .filter_map(|s| crate::xml::value(s, "Name"))
                                    .map(|n| this.relative(&n))
                                    .collect()
                            };
                            let next =
                                crate::xml::value(&xml, "NextMarker").filter(|m| !m.is_empty());
                            Ok(Some((
                                stream::iter(names.into_iter().map(Ok::<_, laravel::Error>)),
                                next,
                            )))
                        }
                    })
                    .try_flatten(),
                )
            }
        }
    }

    /// Azure has no directories, so this does nothing (as the Flysystem adapter does).
    ///
    /// # Errors
    ///
    /// [`InvalidPath`] for an invalid path.
    pub async fn make_directory(&self, path: &str) -> laravel::Result<()> {
        self.full(path).map(drop)
    }

    /// Whether any file is under `directory`.
    ///
    /// # Errors
    ///
    /// When listing fails.
    pub async fn directory_exists(&self, directory: &str) -> laravel::Result<bool> {
        Ok(self
            .all_files(directory)
            .next()
            .await
            .transpose()?
            .is_some())
    }

    // ---- visibility and container ----

    /// The container's public read access. Azure sets visibility per container, not per file.
    ///
    /// # Errors
    ///
    /// When Azure refuses.
    pub async fn visibility(&self) -> laravel::Result<Visibility> {
        match &*self.0 {
            Backend::Memory(m) => Ok(if m.public.load(Ordering::Relaxed) {
                Visibility::Public
            } else {
                Visibility::Private
            }),
            Backend::Remote(r) => {
                let resp = r
                    .send(
                        Call::new(Method::GET, r.container_path(), "")
                            .query("restype", "container")
                            .query("comp", "acl"),
                    )
                    .await?;
                Ok(if header(&resp, "x-ms-blob-public-access").is_some() {
                    Visibility::Public
                } else {
                    Visibility::Private
                })
            }
        }
    }

    /// Sets the container's public read access (`blob` level for public). It replaces the
    /// container's stored access policies, as Set Container ACL does.
    ///
    /// # Errors
    ///
    /// When the account forbids public access.
    pub async fn set_visibility(&self, visibility: Visibility) -> laravel::Result<()> {
        match &*self.0 {
            Backend::Memory(m) => {
                m.public
                    .store(visibility == Visibility::Public, Ordering::Relaxed);
                Ok(())
            }
            Backend::Remote(r) => {
                let mut call = Call::new(Method::PUT, r.container_path(), "")
                    .query("restype", "container")
                    .query("comp", "acl");
                if visibility == Visibility::Public {
                    call = call.header("x-ms-blob-public-access", "blob");
                }
                r.send(call).await.map(drop)
            }
        }
    }

    /// Creates the container; an existing one is fine.
    ///
    /// # Errors
    ///
    /// When Azure refuses.
    pub async fn create_container(&self) -> laravel::Result<()> {
        match &*self.0 {
            Backend::Memory(_) => Ok(()),
            Backend::Remote(r) => r.create_container().await,
        }
    }

    /// Deletes the container and everything in it.
    ///
    /// # Errors
    ///
    /// When Azure refuses.
    pub async fn delete_container(&self) -> laravel::Result<()> {
        match &*self.0 {
            Backend::Memory(m) => {
                m.blobs
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clear();
                Ok(())
            }
            Backend::Remote(r) => match r
                .send(
                    Call::new(Method::DELETE, r.container_path(), "").query("restype", "container"),
                )
                .await
            {
                Ok(_) => Ok(()),
                Err(e) if e.is::<NotFound>() => Ok(()),
                Err(e) => Err(e),
            },
        }
    }

    // ---- URLs ----

    /// The public URL of `path`: the custom domain / CDN when `url` is set, else the container URL.
    ///
    /// # Errors
    ///
    /// [`InvalidPath`].
    pub fn url(&self, path: &str) -> laravel::Result<String> {
        let name = self.full(path)?;
        Ok(match &*self.0 {
            Backend::Memory(m) => format!(
                "https://fake.blob.core.windows.net/{}/{}",
                sign::encode_path(&m.name),
                sign::encode_path(&name)
            ),
            Backend::Remote(r) => {
                let base = r
                    .cfg
                    .url
                    .clone()
                    .unwrap_or_else(|| format!("{}{}", r.cfg.endpoint, r.container_path()));
                format!("{base}/{}", sign::encode_path(&name))
            }
        })
    }

    /// A SAS download URL for `path` until `expiry`.
    ///
    /// # Errors
    ///
    /// [`Unsupported`] on an anonymous disk.
    pub async fn temporary_url(
        &self,
        path: &str,
        expiry: impl Into<Expiry>,
    ) -> laravel::Result<String> {
        self.temporary_url_with(path, expiry, &TemporaryUrlOptions::default())
            .await
    }

    /// A SAS download URL with response header overrides, such as a download file name.
    ///
    /// # Errors
    ///
    /// As [`temporary_url`](Self::temporary_url).
    pub async fn temporary_url_with(
        &self,
        path: &str,
        expiry: impl Into<Expiry>,
        options: &TemporaryUrlOptions,
    ) -> laravel::Result<String> {
        let disposition = options.content_disposition.clone().or_else(|| {
            options
                .download_as
                .as_ref()
                .map(|n| format!("attachment; filename=\"{}\"", n.replace('"', "")))
        });
        let params = SasParams {
            permissions: "r".into(),
            cache_control: options.cache_control.clone(),
            content_disposition: disposition,
            content_type: options.content_type.clone(),
            ..SasParams::default()
        };
        self.sign(path, expiry.into(), params).await
    }

    /// A SAS upload URL: the client sends `PUT` with [`UploadUrl::headers`] and the file as body.
    ///
    /// # Errors
    ///
    /// As [`temporary_url`](Self::temporary_url).
    pub async fn temporary_upload_url(
        &self,
        path: &str,
        expiry: impl Into<Expiry>,
    ) -> laravel::Result<UploadUrl> {
        let url = self
            .sign(
                path,
                expiry.into(),
                SasParams {
                    permissions: "cw".into(),
                    ..SasParams::default()
                },
            )
            .await?;
        Ok(UploadUrl {
            url,
            method: "PUT",
            headers: vec![
                ("x-ms-blob-type".into(), "BlockBlob".into()),
                ("x-ms-blob-content-type".into(), guess(path)),
            ],
        })
    }

    async fn sign(
        &self,
        path: &str,
        expiry: Expiry,
        mut params: SasParams,
    ) -> laravel::Result<String> {
        let name = self.full(path)?;
        params.expiry = iso(expiry.0);
        params.start = Some(iso(SystemTime::now() - Duration::from_secs(300)));
        match &*self.0 {
            Backend::Memory(_) => Ok(format!(
                "{}?se={}&sp={}&fake=1",
                self.url(path)?,
                sign::encode_query(&params.expiry),
                params.permissions
            )),
            Backend::Remote(r) => {
                let base = r
                    .cfg
                    .sas_url
                    .clone()
                    .unwrap_or_else(|| format!("{}{}", r.cfg.endpoint, r.container_path()));
                let url = format!("{base}/{}", sign::encode_path(&name));
                let query = match &r.cfg.auth {
                    Auth::SharedKey { .. } => sign::service_sas(
                        r.key().unwrap_or_default(),
                        &r.cfg.account,
                        &r.cfg.container,
                        &name,
                        &params,
                    ),
                    Auth::Entra(_) => {
                        let key = r.delegation_key(expiry.0).await?;
                        sign::user_delegation_sas(
                            &key,
                            &r.cfg.account,
                            &r.cfg.container,
                            &name,
                            &params,
                        )?
                    }
                    Auth::Sas(token) => token.clone(),
                    Auth::Anonymous => {
                        return Err(unsupported(
                            "an anonymous disk can't sign temporary URLs; use a key, SAS or Entra ID",
                        ));
                    }
                };
                Ok(format!("{url}?{query}"))
            }
        }
    }

    // ---- responses ----

    /// A streaming response that shows the file inline.
    ///
    /// # Errors
    ///
    /// [`NotFound`].
    pub async fn response(&self, path: &str) -> laravel::Result<laravel::axum::response::Response> {
        self.respond(path, None, "inline").await
    }

    /// A streaming response that downloads the file, as `name` when given.
    ///
    /// # Errors
    ///
    /// [`NotFound`].
    pub async fn download(
        &self,
        path: &str,
        name: Option<&str>,
    ) -> laravel::Result<laravel::axum::response::Response> {
        self.respond(path, name, "attachment").await
    }

    async fn respond(
        &self,
        path: &str,
        name: Option<&str>,
        kind: &str,
    ) -> laravel::Result<laravel::axum::response::Response> {
        use laravel::axum::http::header;
        let file = self.read_stream(path).await?;
        let filename = name
            .map_or_else(
                || path.rsplit('/').next().unwrap_or(path).to_owned(),
                str::to_owned,
            )
            .replace('"', "");
        let body: Pin<Box<dyn Stream<Item = Result<Bytes, std::io::Error>> + Send>> = Box::pin(
            file.stream
                .map_err(|e| std::io::Error::other(e.to_string())),
        );
        let mut builder = laravel::axum::response::Response::builder()
            .header(
                header::CONTENT_TYPE,
                file.metadata
                    .content_type
                    .clone()
                    .unwrap_or_else(|| guess(path)),
            )
            .header(header::CONTENT_LENGTH, file.metadata.size)
            .header(
                header::CONTENT_DISPOSITION,
                format!("{kind}; filename=\"{filename}\""),
            );
        if let Some(etag) = &file.metadata.etag {
            builder = builder.header(header::ETAG, etag);
        }
        if let Some(modified) = file.metadata.last_modified {
            builder = builder.header(header::LAST_MODIFIED, httpdate::fmt_http_date(modified));
        }
        builder
            .body(laravel::axum::body::Body::from_stream(body))
            .map_err(|e| {
                laravel::Error::msg(format!(
                    "laravel-azure-storage: building the response failed: {e}"
                ))
            })
    }

    // ---- test assertions ----

    /// Panics unless `path` exists.
    ///
    /// # Panics
    ///
    /// When it doesn't, or the check fails.
    pub async fn assert_exists(&self, path: &str) {
        assert!(
            self.exists(path).await.expect("the existence check failed"),
            "expected {path} to exist on the Azure disk"
        );
    }

    /// Panics if `path` exists.
    ///
    /// # Panics
    ///
    /// When it does, or the check fails.
    pub async fn assert_missing(&self, path: &str) {
        assert!(
            self.missing(path)
                .await
                .expect("the existence check failed"),
            "expected {path} to be missing from the Azure disk"
        );
    }
}

type Upload<'a> = Pin<Box<dyn futures_util::Future<Output = laravel::Result<()>> + Send + 'a>>;

async fn upload(
    r: &Arc<Remote>,
    name: &str,
    subject: &str,
    stream: &mut Pin<Box<dyn Stream<Item = laravel::Result<Bytes>> + Send>>,
    options: &PutOptions,
) -> laravel::Result<()> {
    r.ensure_container().await?;
    let block_size = r.cfg.block_size;
    let mut buffer = BytesMut::new();
    let mut md5 = Md5::new();
    let mut ids: Vec<String> = Vec::new();
    let mut inflight: FuturesUnordered<Upload<'_>> = FuturesUnordered::new();
    let put_block = |id: String, block: Bytes| -> Upload<'_> {
        let r = Arc::clone(r);
        let path = r.blob_path(name);
        let subject = subject.to_owned();
        Box::pin(async move {
            let digest = STANDARD.encode(Md5::digest(&block));
            let call = Call::new(Method::PUT, path, &subject)
                .query("comp", "block")
                .query("blockid", id)
                .header("content-md5", digest)
                .body(block);
            r.send(call).await.map(drop)
        })
    };
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        md5.update(&chunk);
        buffer.extend_from_slice(&chunk);
        while buffer.len() >= block_size {
            if ids.len() >= 50_000 {
                return Err(laravel::Error::new(
                    413,
                    TooLarge {
                        path: subject.into(),
                        limit: (block_size as u64) * 50_000,
                    },
                ));
            }
            let id = STANDARD.encode(format!("{:06}", ids.len()));
            ids.push(id.clone());
            inflight.push(put_block(id, buffer.split_to(block_size).freeze()));
            if inflight.len() >= r.cfg.concurrency
                && let Some(done) = inflight.next().await
            {
                done?;
            }
        }
    }
    let digest = STANDARD.encode(md5.finalize());
    let mut headers = options.headers(subject);
    if ids.is_empty() {
        let mut call = Call::new(Method::PUT, r.blob_path(name), subject)
            .header("x-ms-blob-type", "BlockBlob")
            .header("content-md5", digest)
            .body(buffer.freeze());
        call.headers.append(&mut headers);
        return r.send(call).await.map(drop);
    }
    if !buffer.is_empty() {
        let id = STANDARD.encode(format!("{:06}", ids.len()));
        ids.push(id.clone());
        inflight.push(put_block(id, buffer.freeze()));
    }
    while let Some(done) = inflight.next().await {
        done?;
    }
    let list: String = ids
        .iter()
        .map(|id| format!("<Latest>{id}</Latest>"))
        .collect();
    let body = format!("<?xml version=\"1.0\" encoding=\"utf-8\"?><BlockList>{list}</BlockList>");
    let mut call = Call::new(Method::PUT, r.blob_path(name), subject)
        .query("comp", "blocklist")
        .header("x-ms-blob-content-md5", digest)
        .header("content-type", "application/xml")
        .body(Bytes::from(body));
    call.headers.append(&mut headers);
    r.send(call).await.map(drop)
}
