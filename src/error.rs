//! Errors. Every operation returns `laravel::Result`; check the kind with `error.is::<NotFound>()`.

/// The file doesn't exist (status 404).
#[derive(Debug, Clone, thiserror::Error)]
#[error("{path} doesn't exist on the Azure disk")]
pub struct NotFound {
    /// The path.
    pub path: String,
}

/// A conditional write found a file there already (status 409).
#[derive(Debug, Clone, thiserror::Error)]
#[error("{path} already exists on the Azure disk")]
pub struct AlreadyExists {
    /// The path.
    pub path: String,
}

/// The path is absolute, has `..` or a backslash (status 400).
#[derive(Debug, Clone, thiserror::Error)]
#[error("invalid path {path:?}: {reason}")]
pub struct InvalidPath {
    /// The path.
    pub path: String,
    /// Why.
    pub reason: &'static str,
}

/// The file is larger than the limit given to `get_with_limit` (status 413).
#[derive(Debug, Clone, thiserror::Error)]
#[error("{path} is larger than {limit} bytes")]
pub struct TooLarge {
    /// The path.
    pub path: String,
    /// The limit.
    pub limit: u64,
}

/// The Blob service answered with an error.
#[derive(Debug, Clone, thiserror::Error)]
#[error("Azure Blob Storage answered {status} {code}: {message}")]
pub struct AzureError {
    /// HTTP status from Azure.
    pub status: u16,
    /// `x-ms-error-code`, such as `AuthenticationFailed`.
    pub code: String,
    /// Azure's message.
    pub message: String,
}

/// The disk can't do this, such as signing a URL without a key or Entra ID (status 501).
#[derive(Debug, Clone, thiserror::Error)]
#[error("{0}")]
pub struct Unsupported(pub String);
