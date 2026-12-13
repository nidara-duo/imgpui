//! Structured domain errors carrying stable i18n error codes (`REQ-ARCH-013`).
//!
//! `Display` implementations are strictly for developer `tracing` logs; every
//! user-facing message in `crates/imgpui` MUST resolve `error_code()` and
//! `params()` through `locales/en.yml`.

use thiserror::Error;

/// Trait implemented by every user-surfaceable error in `imgpui-core`.
pub trait LocalizedError {
    /// Key inside `locales/*.yml` (e.g. `"error.decode_unsupported"`).
    fn error_code(&self) -> &'static str;

    /// Stable numeric ID displayed in the viewport error overlay.
    fn numeric_code(&self) -> u16;

    /// Named interpolation parameters matching `%{param}` placeholders in `locales/en.yml`.
    fn params(&self) -> Vec<(&'static str, String)> {
        Vec::new()
    }
}

/// Complete compile-time registry of every `error_code()` emitted by `imgpui-core`.
/// Verified by `AC-I18N-002` inside `crates/imgpui`.
pub const ALL_ERROR_CODES: &[&str] = &[
    "error.decode_io",
    "error.decode_unsupported",
    "error.decode_pdf_unsupported",
    "error.decode_corrupt",
    "error.decode_allocation_limit",
    "error.config_io",
    "error.config_parse",
    "error.file_read_only",
    "error.file_invalid_name",
    "error.file_already_exists",
    "error.file_not_found",
    "error.file_trash_failed",
    "error.file_trash_item_missing",
    "error.file_delete_failed",
    "error.file_rename_failed",
    "error.net_invalid_url",
    "error.net_http_status",
    "error.net_request_failed",
    "error.net_payload_too_large",
    "error.net_rate_limited",
    "error.net_cancelled",
    "error.platform_unavailable",
];

#[derive(Debug, Error)]
pub enum DecodeError {
    #[error("I/O error while reading image: {detail}")]
    Io { detail: String },

    #[error("unsupported image format")]
    UnsupportedFormat,

    #[error("PDF files are not supported")]
    PdfUnsupported,

    #[error("corrupt or invalid image data: {detail}")]
    Corrupt { detail: String },

    #[error("decoded image exceeds allocation limit ({limit_mib} MiB)")]
    AllocationLimitExceeded { limit_mib: u64 },
}

impl LocalizedError for DecodeError {
    fn error_code(&self) -> &'static str {
        match self {
            Self::Io { .. } => "error.decode_io",
            Self::UnsupportedFormat => "error.decode_unsupported",
            Self::PdfUnsupported => "error.decode_pdf_unsupported",
            Self::Corrupt { .. } => "error.decode_corrupt",
            Self::AllocationLimitExceeded { .. } => "error.decode_allocation_limit",
        }
    }

    fn numeric_code(&self) -> u16 {
        match self {
            Self::Io { .. } => 101,
            Self::UnsupportedFormat => 102,
            Self::PdfUnsupported => 103,
            Self::Corrupt { .. } => 104,
            Self::AllocationLimitExceeded { .. } => 105,
        }
    }

    fn params(&self) -> Vec<(&'static str, String)> {
        match self {
            Self::Io { detail } | Self::Corrupt { detail } => vec![("detail", detail.clone())],
            Self::AllocationLimitExceeded { limit_mib } => {
                vec![("limit_mib", limit_mib.to_string())]
            }
            Self::UnsupportedFormat | Self::PdfUnsupported => Vec::new(),
        }
    }
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("config I/O error: {detail}")]
    Io { detail: String },

    #[error("config JSON syntax error at line {line}, column {col}")]
    Parse { line: usize, col: usize },
}

impl LocalizedError for ConfigError {
    fn error_code(&self) -> &'static str {
        match self {
            Self::Io { .. } => "error.config_io",
            Self::Parse { .. } => "error.config_parse",
        }
    }

    fn numeric_code(&self) -> u16 {
        match self {
            Self::Io { .. } => 201,
            Self::Parse { .. } => 202,
        }
    }

    fn params(&self) -> Vec<(&'static str, String)> {
        match self {
            Self::Io { detail } => vec![("detail", detail.clone())],
            Self::Parse { line, col } => {
                vec![("line", line.to_string()), ("col", col.to_string())]
            }
        }
    }
}

#[derive(Debug, Error)]
pub enum FileOpError {
    #[error("no write permission or file is read-only: {name}")]
    ReadOnly { name: String },

    #[error("invalid file name: {detail}")]
    InvalidName { detail: String },

    #[error("target file already exists: {name}")]
    TargetAlreadyExists { name: String },

    #[error("file not found: {name}")]
    NotFound { name: String },

    #[error("failed to move {name} to Trash: {detail}")]
    TrashFailed { name: String, detail: String },

    #[error("item is no longer in Trash: {name}")]
    TrashItemMissing { name: String },

    #[error("failed to delete {name}: {detail}")]
    DeleteFailed { name: String, detail: String },

    #[error("failed to rename {name}: {detail}")]
    RenameFailed { name: String, detail: String },
}

impl LocalizedError for FileOpError {
    fn error_code(&self) -> &'static str {
        match self {
            Self::ReadOnly { .. } => "error.file_read_only",
            Self::InvalidName { .. } => "error.file_invalid_name",
            Self::TargetAlreadyExists { .. } => "error.file_already_exists",
            Self::NotFound { .. } => "error.file_not_found",
            Self::TrashFailed { .. } => "error.file_trash_failed",
            Self::TrashItemMissing { .. } => "error.file_trash_item_missing",
            Self::DeleteFailed { .. } => "error.file_delete_failed",
            Self::RenameFailed { .. } => "error.file_rename_failed",
        }
    }

    fn numeric_code(&self) -> u16 {
        match self {
            Self::ReadOnly { .. } => 301,
            Self::InvalidName { .. } => 302,
            Self::TargetAlreadyExists { .. } => 303,
            Self::NotFound { .. } => 304,
            Self::TrashFailed { .. } => 305,
            Self::TrashItemMissing { .. } => 306,
            Self::DeleteFailed { .. } => 307,
            Self::RenameFailed { .. } => 308,
        }
    }

    fn params(&self) -> Vec<(&'static str, String)> {
        match self {
            Self::ReadOnly { name }
            | Self::TargetAlreadyExists { name }
            | Self::NotFound { name }
            | Self::TrashItemMissing { name } => vec![("name", name.clone())],
            Self::InvalidName { detail } => vec![("detail", detail.clone())],
            Self::TrashFailed { name, detail }
            | Self::DeleteFailed { name, detail }
            | Self::RenameFailed { name, detail } => {
                vec![("name", name.clone()), ("detail", detail.clone())]
            }
        }
    }
}

#[derive(Debug, Error)]
pub enum NetworkError {
    #[error("invalid URL (expected http or https)")]
    InvalidUrl,

    #[error("HTTP status {status}")]
    HttpStatus { status: u16 },

    #[error("network request failed: {detail}")]
    RequestFailed { detail: String },

    #[error("payload exceeds {limit_mib} MiB limit")]
    PayloadTooLarge { limit_mib: u64 },

    #[error("rate limited by remote server (HTTP {status})")]
    RateLimited { status: u16 },

    #[error("download cancelled")]
    Cancelled,
}

impl LocalizedError for NetworkError {
    fn error_code(&self) -> &'static str {
        match self {
            Self::InvalidUrl => "error.net_invalid_url",
            Self::HttpStatus { .. } => "error.net_http_status",
            Self::RequestFailed { .. } => "error.net_request_failed",
            Self::PayloadTooLarge { .. } => "error.net_payload_too_large",
            Self::RateLimited { .. } => "error.net_rate_limited",
            Self::Cancelled => "error.net_cancelled",
        }
    }

    fn numeric_code(&self) -> u16 {
        match self {
            Self::InvalidUrl => 401,
            Self::HttpStatus { .. } => 402,
            Self::RequestFailed { .. } => 403,
            Self::PayloadTooLarge { .. } => 404,
            Self::RateLimited { .. } => 405,
            Self::Cancelled => 406,
        }
    }

    fn params(&self) -> Vec<(&'static str, String)> {
        match self {
            Self::HttpStatus { status } | Self::RateLimited { status } => {
                vec![("status", status.to_string())]
            }
            Self::RequestFailed { detail } => vec![("detail", detail.clone())],
            Self::PayloadTooLarge { limit_mib } => vec![("limit_mib", limit_mib.to_string())],
            Self::InvalidUrl | Self::Cancelled => Vec::new(),
        }
    }
}

#[derive(Debug, Error)]
pub enum PlatformError {
    #[error("platform integration unavailable: {detail}")]
    Unavailable { detail: String },
}

impl LocalizedError for PlatformError {
    fn error_code(&self) -> &'static str {
        match self {
            Self::Unavailable { .. } => "error.platform_unavailable",
        }
    }

    fn numeric_code(&self) -> u16 {
        501
    }

    fn params(&self) -> Vec<(&'static str, String)> {
        match self {
            Self::Unavailable { detail } => vec![("detail", detail.clone())],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn all_error_codes_are_unique_and_prefixed() {
        let mut seen = HashSet::new();
        for &code in ALL_ERROR_CODES {
            assert!(code.starts_with("error."), "unexpected code: {code}");
            assert!(seen.insert(code), "duplicate error code: {code}");
        }
    }

    #[test]
    fn every_error_variant_is_registered_with_unique_numeric_code() {
        let samples: Vec<Box<dyn LocalizedError>> = vec![
            Box::new(DecodeError::Io {
                detail: "eof".into(),
            }),
            Box::new(DecodeError::UnsupportedFormat),
            Box::new(DecodeError::PdfUnsupported),
            Box::new(DecodeError::Corrupt {
                detail: "bad".into(),
            }),
            Box::new(DecodeError::AllocationLimitExceeded { limit_mib: 4096 }),
            Box::new(ConfigError::Io {
                detail: "perm".into(),
            }),
            Box::new(ConfigError::Parse { line: 3, col: 9 }),
            Box::new(FileOpError::ReadOnly {
                name: "a.png".into(),
            }),
            Box::new(FileOpError::InvalidName {
                detail: "reserved".into(),
            }),
            Box::new(FileOpError::TargetAlreadyExists {
                name: "b.png".into(),
            }),
            Box::new(FileOpError::NotFound {
                name: "c.png".into(),
            }),
            Box::new(FileOpError::TrashFailed {
                name: "a.png".into(),
                detail: "err".into(),
            }),
            Box::new(FileOpError::TrashItemMissing {
                name: "a.png".into(),
            }),
            Box::new(FileOpError::DeleteFailed {
                name: "a.png".into(),
                detail: "err".into(),
            }),
            Box::new(FileOpError::RenameFailed {
                name: "a.png".into(),
                detail: "err".into(),
            }),
            Box::new(NetworkError::InvalidUrl),
            Box::new(NetworkError::HttpStatus { status: 404 }),
            Box::new(NetworkError::RequestFailed {
                detail: "dns".into(),
            }),
            Box::new(NetworkError::PayloadTooLarge { limit_mib: 256 }),
            Box::new(NetworkError::RateLimited { status: 429 }),
            Box::new(NetworkError::Cancelled),
            Box::new(PlatformError::Unavailable {
                detail: "dbus".into(),
            }),
        ];

        assert_eq!(samples.len(), ALL_ERROR_CODES.len());

        let mut numeric_ids = HashSet::new();
        for err in samples {
            assert!(
                ALL_ERROR_CODES.contains(&err.error_code()),
                "unregistered code: {}",
                err.error_code()
            );
            assert!(
                numeric_ids.insert(err.numeric_code()),
                "duplicate numeric code: {}",
                err.numeric_code()
            );
        }
    }
}
