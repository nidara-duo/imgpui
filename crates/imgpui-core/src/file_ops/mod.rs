//! File operation validators, async rename, delete feasibility, FIFO Trash/Undo queue,
//! `file://` URI codec, non-blocking recents auditor, and crash-orphan temp sweeper
//! (`05-file-ops-and-network.md`).

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, SystemTime};

use parking_lot::{Condvar, Mutex};

use crate::config::{RecentEntry, TargetOs};
use crate::error::FileOpError;

/// Maximum number of recent files kept in `state.json` (`REQ-FILE-011`).
pub const MAX_RECENTS: usize = 10;

/// Maximum pending Trash ID lookup jobs queued per window (`REQ-FILE-002`).
pub const MAX_TRASH_LOOKUP_QUEUE: usize = 32;

/// Timeout per Trash ID lookup (`REQ-FILE-002`).
pub const TRASH_LOOKUP_TIMEOUT: Duration = Duration::from_millis(2000);

/// Subdirectory inside `std::env::temp_dir()` for managed `Open URL` files (`REQ-NET-003`).
pub const URL_TEMP_SUBDIR: &str = "imgpui-url-cache";

/// Reserved Windows DOS device base names (`REQ-FILE-005`).
const WINDOWS_RESERVED_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Stage-1 pure syntactic filename validator (`REQ-FILE-005`, `AC-FILE-007`).
///
/// Performs ZERO disk I/O so it is safe to call per keystroke on the UI thread (`REQ-ARCH-005`).
pub fn validate_filename_syntax(name: &str, os: TargetOs) -> Result<(), FileOpError> {
    if name.is_empty() || name.trim().is_empty() {
        return Err(FileOpError::InvalidName {
            detail: "filename cannot be empty".into(),
        });
    }
    if name == "." || name == ".." {
        return Err(FileOpError::InvalidName {
            detail: "relative directory names are not allowed".into(),
        });
    }
    if name.contains('/') || name.contains('\\') {
        return Err(FileOpError::InvalidName {
            detail: "path separators are not allowed".into(),
        });
    }
    if name.bytes().any(|b| b < 0x20) {
        return Err(FileOpError::InvalidName {
            detail: "control characters are not allowed".into(),
        });
    }

    match os {
        TargetOs::Windows => {
            if name.encode_utf16().count() > 255 {
                return Err(FileOpError::InvalidName {
                    detail: "filename exceeds 255 UTF-16 code units".into(),
                });
            }
            const FORBIDDEN: &[char] = &['<', '>', ':', '"', '|', '?', '*'];
            if name.chars().any(|c| FORBIDDEN.contains(&c)) {
                return Err(FileOpError::InvalidName {
                    detail: "contains Windows-forbidden character".into(),
                });
            }
            if name.ends_with('.') || name.ends_with(' ') {
                return Err(FileOpError::InvalidName {
                    detail: "Windows filenames cannot end with a dot or space".into(),
                });
            }
            // Reserved names apply bare OR before any dot (e.g. `con.png`, `NUL.tar.gz`).
            let stem = name.split('.').next().unwrap_or(name).trim_end();
            let upper = stem.to_ascii_uppercase();
            if WINDOWS_RESERVED_NAMES.contains(&upper.as_str()) {
                return Err(FileOpError::InvalidName {
                    detail: format!("reserved Windows device name: {stem}"),
                });
            }
        }
        TargetOs::Linux => {
            if name.len() > 255 {
                return Err(FileOpError::InvalidName {
                    detail: "filename exceeds 255 UTF-8 bytes".into(),
                });
            }
        }
    }

    Ok(())
}

/// Stage-2 rename executor (`REQ-FILE-005`, `AC-FILE-001`): runs on a background worker.
///
/// Validates syntax, checks target collision on disk (allowing case-only renames on Windows),
/// and renames `old_path` to `parent / new_name`.
pub fn execute_rename(
    old_path: &Path,
    new_name: &str,
    os: TargetOs,
) -> Result<PathBuf, FileOpError> {
    validate_filename_syntax(new_name, os)?;

    if !old_path.exists() {
        return Err(FileOpError::NotFound {
            name: display_name(old_path),
        });
    }
    let Some(parent) = old_path.parent() else {
        return Err(FileOpError::RenameFailed {
            name: display_name(old_path),
            detail: "missing parent directory".into(),
        });
    };
    let new_path = parent.join(new_name);

    let same_case_insensitive_windows = os == TargetOs::Windows
        && old_path
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|old_n| old_n.eq_ignore_ascii_case(new_name));

    if new_path.exists() && !same_case_insensitive_windows {
        return Err(FileOpError::TargetAlreadyExists {
            name: new_name.to_string(),
        });
    }

    fs::rename(old_path, &new_path).map_err(|e| FileOpError::RenameFailed {
        name: display_name(old_path),
        detail: e.to_string(),
    })?;
    Ok(new_path)
}

/// Returns the byte range `(start, end)` to pre-select in the Rename modal (`REQ-FILE-005`).
///
/// Selects the stem before the last `.` when `.` is present and not at index 0
/// (e.g., `"archive.v2.png"` -> `0..10`; `".hidden"` -> `0..7`; `"README"` -> `0..6`).
pub fn stem_selection_range(file_name: &str) -> (usize, usize) {
    match file_name.rfind('.') {
        Some(dot_idx) if dot_idx > 0 => (0, dot_idx),
        _ => (0, file_name.len()),
    }
}

/// Pure in-memory deduplication & cap for `recents` (`REQ-FILE-011`, `AC-FILE-002`).
///
/// Performs ZERO disk I/O; safe on the UI thread when inserting or opening `Open Recent`.
pub fn audit_recents_in_memory(recents: &mut Vec<RecentEntry>, save_recents: bool) {
    if !save_recents {
        recents.clear();
        return;
    }
    let mut seen = HashSet::new();
    recents.retain(|entry| seen.insert(entry.file_path.clone()));
    recents.truncate(MAX_RECENTS);
}

/// Background filesystem existence audit for `recents` (`REQ-FILE-011`, `AC-FILE-002`).
///
/// MUST run on a background worker (`REQ-ARCH-005`). Deduplicates, removes missing paths,
/// caps at `MAX_RECENTS`, and returns the missing paths pruned for `RecentsPatch::RemovePaths`.
pub fn audit_recents_fs(recents: &mut Vec<RecentEntry>, save_recents: bool) -> Vec<PathBuf> {
    if !save_recents {
        recents.clear();
        return Vec::new();
    }
    let mut seen = HashSet::new();
    let mut removed = Vec::new();
    recents.retain(|entry| {
        if !entry.file_path.exists() {
            removed.push(entry.file_path.clone());
            false
        } else {
            seen.insert(entry.file_path.clone())
        }
    });
    recents.truncate(MAX_RECENTS);
    removed
}

/// Per-OS delete feasibility pre-check (`REQ-FILE-001`, `AC-FILE-009`).
///
/// - **Windows:** rejects files with the `readonly` attribute (`FileOpError::ReadOnly`).
/// - **Linux/Unix:** deletion depends on parent directory write+execute permissions, NOT file bits
///   (a `0444` file inside a writable `0755` directory IS deletable!).
pub fn check_delete_feasibility(path: &Path) -> Result<(), FileOpError> {
    if !path.exists() {
        return Err(FileOpError::NotFound {
            name: display_name(path),
        });
    }

    #[cfg(target_os = "windows")]
    {
        let meta = fs::metadata(path).map_err(|e| FileOpError::DeleteFailed {
            name: display_name(path),
            detail: e.to_string(),
        })?;
        if meta.permissions().readonly() {
            return Err(FileOpError::ReadOnly {
                name: display_name(path),
            });
        }
        Ok(())
    }

    #[cfg(not(target_os = "windows"))]
    {
        use std::os::unix::fs::PermissionsExt;
        let Some(parent) = path.parent() else {
            return Err(FileOpError::ReadOnly {
                name: display_name(path),
            });
        };
        let parent_meta = fs::metadata(parent).map_err(|e| FileOpError::DeleteFailed {
            name: display_name(path),
            detail: e.to_string(),
        })?;
        // Check owner write+exec bits when not running as root (uid == 0 bypasses DAC).
        let mode = parent_meta.permissions().mode();
        if (mode & 0o200) == 0 && (mode & 0o002) == 0 {
            return Err(FileOpError::ReadOnly {
                name: display_name(path),
            });
        }
        Ok(())
    }
}

/// Parses `[Trash Info]` `Path=` from a Linux `.trashinfo` file and percent-decodes it
/// (`REQ-FILE-002`, `AC-FILE-003`). Relative paths resolve against `trash_topdir`.
pub fn parse_trashinfo_path(contents: &str, trash_topdir: &Path) -> Option<PathBuf> {
    let mut in_section = false;
    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.starts_with('[') && line.ends_with(']') {
            in_section = line == "[Trash Info]";
            continue;
        }
        if in_section && let Some(encoded) = line.strip_prefix("Path=") {
            let decoded_bytes = percent_decode_bytes(encoded.as_bytes());
            let decoded_path = os_path_from_bytes(&decoded_bytes)?;
            return if decoded_path.is_absolute() {
                Some(decoded_path)
            } else {
                Some(trash_topdir.join(decoded_path))
            };
        }
    }
    None
}

/// Resolution status of a Trash delete entry inside the session undo stack (`REQ-FILE-002`, `REQ-FILE-004`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrashResolution {
    Pending,
    Resolved(OsString),
    Failed,
}

#[derive(Debug)]
struct SlotInner {
    original_path: PathBuf,
    resolution: Mutex<TrashResolution>,
    cv: Condvar,
}

/// Handle to a queued Trash undo slot; supports async/blocking wait if `Ctrl+Z` is pressed
/// within the `2000 ms` lookup window (`REQ-FILE-004`).
#[derive(Debug, Clone)]
pub struct TrashedSlot {
    inner: Arc<SlotInner>,
}

impl TrashedSlot {
    pub fn new_pending(original_path: PathBuf) -> Self {
        Self {
            inner: Arc::new(SlotInner {
                original_path,
                resolution: Mutex::new(TrashResolution::Pending),
                cv: Condvar::new(),
            }),
        }
    }

    pub fn original_path(&self) -> &Path {
        &self.inner.original_path
    }

    pub fn mark_resolved(&self, id: OsString) {
        *self.inner.resolution.lock() = TrashResolution::Resolved(id);
        self.inner.cv.notify_all();
    }

    pub fn mark_failed(&self) {
        *self.inner.resolution.lock() = TrashResolution::Failed;
        self.inner.cv.notify_all();
    }

    pub fn status(&self) -> TrashResolution {
        self.inner.resolution.lock().clone()
    }

    /// Waits up to `timeout` for a `Pending` slot to resolve (`REQ-FILE-004`; call on background task!).
    pub fn wait_resolved(&self, timeout: Duration) -> Option<OsString> {
        let mut guard = self.inner.resolution.lock();
        if matches!(*guard, TrashResolution::Pending) {
            let _ = self.inner.cv.wait_for(&mut guard, timeout);
        }
        match &*guard {
            TrashResolution::Resolved(id) => Some(id.clone()),
            TrashResolution::Pending | TrashResolution::Failed => None,
        }
    }
}

type TrashLookupJob = (
    TrashedSlot,
    Box<dyn FnOnce(&Path) -> Option<OsString> + Send>,
);

/// Per-window session undo stack backed by a **serialized bounded FIFO lookup queue**
/// (`REQ-FILE-002`, `REQ-FILE-004`, `AC-FILE-003`).
///
/// Deleting A then B preserves BOTH entries and never cancels A's Trash ID lookup.
pub struct UndoDeleteQueue {
    stack: Arc<Mutex<Vec<TrashedSlot>>>,
    tx: mpsc::SyncSender<TrashLookupJob>,
}

impl std::fmt::Debug for UndoDeleteQueue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UndoDeleteQueue")
            .field("len", &self.len())
            .finish()
    }
}

impl Default for UndoDeleteQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl UndoDeleteQueue {
    pub fn new() -> Self {
        let stack: Arc<Mutex<Vec<TrashedSlot>>> = Arc::new(Mutex::new(Vec::new()));
        let stack_for_worker = Arc::clone(&stack);
        let (tx, rx) = mpsc::sync_channel::<TrashLookupJob>(MAX_TRASH_LOOKUP_QUEUE);

        thread::Builder::new()
            .name("imgpui-trash-lookup".into())
            .spawn(move || {
                while let Ok((slot, resolver)) = rx.recv() {
                    if let Some(id) = resolver(slot.original_path()) {
                        slot.mark_resolved(id);
                    } else {
                        slot.mark_failed();
                        stack_for_worker
                            .lock()
                            .retain(|s| !Arc::ptr_eq(&s.inner, &slot.inner));
                    }
                }
            })
            .expect("spawn trash lookup thread");

        Self { stack, tx }
    }

    pub fn is_empty(&self) -> bool {
        self.stack.lock().is_empty()
    }

    pub fn len(&self) -> usize {
        self.stack.lock().len()
    }

    /// Pushes `original_path` as `Pending` and enqueues `resolver` on the serialized FIFO worker.
    pub fn push_and_resolve<F>(&self, original_path: PathBuf, resolver: F) -> TrashedSlot
    where
        F: FnOnce(&Path) -> Option<OsString> + Send + 'static,
    {
        let slot = TrashedSlot::new_pending(original_path);
        self.stack.lock().push(slot.clone());
        if self
            .tx
            .try_send((slot.clone(), Box::new(resolver)))
            .is_err()
        {
            slot.mark_failed();
            self.stack
                .lock()
                .retain(|s| !Arc::ptr_eq(&s.inner, &slot.inner));
        }
        slot
    }

    /// Pops the top `TrashedSlot` for `UndoDelete` (may still be `Pending`, awaiting on background).
    pub fn pop(&self) -> Option<TrashedSlot> {
        self.stack.lock().pop()
    }
}

/// Restores a resolved Trash entry by exact `TrashItem.id` after verifying `!original_path.exists()`
/// (`REQ-FILE-004`).
pub fn restore_trashed_entry(original_path: &Path, trash_id: &OsString) -> Result<(), FileOpError> {
    if original_path.exists() {
        return Err(FileOpError::TargetAlreadyExists {
            name: display_name(original_path),
        });
    }

    #[cfg(any(
        target_os = "windows",
        all(
            unix,
            not(target_os = "macos"),
            not(target_os = "ios"),
            not(target_os = "android")
        )
    ))]
    {
        let items = trash::os_limited::list().map_err(|e| FileOpError::TrashFailed {
            name: display_name(original_path),
            detail: e.to_string(),
        })?;
        let Some(item) = items.into_iter().find(|it| &it.id == trash_id) else {
            return Err(FileOpError::TrashItemMissing {
                name: display_name(original_path),
            });
        };
        trash::os_limited::restore_all([item]).map_err(|e| FileOpError::TrashFailed {
            name: display_name(original_path),
            detail: e.to_string(),
        })
    }

    #[cfg(not(any(
        target_os = "windows",
        all(
            unix,
            not(target_os = "macos"),
            not(target_os = "ios"),
            not(target_os = "android")
        )
    )))]
    {
        let _ = trash_id;
        Err(FileOpError::TrashFailed {
            name: display_name(original_path),
            detail: "restoring items from Trash is not supported on this platform".into(),
        })
    }
}

/// Encodes a local path into an RFC 8089 / RFC 3986 percent-encoded `file://` URI
/// (`REQ-FILE-007`, `REQ-FILE-009`, `AC-FILE-001`).
pub fn path_to_file_uri(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let normalized = raw.replace('\\', "/");
    let with_leading_slash = if normalized.starts_with('/') {
        normalized
    } else {
        format!("/{normalized}")
    };

    let mut out = String::from("file://");
    for byte in with_leading_slash.as_bytes() {
        let is_unreserved = byte.is_ascii_alphanumeric()
            || matches!(*byte, b'-' | b'.' | b'_' | b'~' | b'/' | b':');
        if is_unreserved {
            out.push(*byte as char);
        } else {
            out.push('%');
            out.push(hex_upper(byte >> 4));
            out.push(hex_upper(byte & 0x0F));
        }
    }
    out
}

/// Decodes a `file://` URI back into a local `PathBuf`, percent-decoding all escapes
/// (`REQ-FILE-010`, `AC-FILE-001`).
pub fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let trimmed = uri.trim();
    let rest = trimmed
        .strip_prefix("file://localhost")
        .or_else(|| trimmed.strip_prefix("file://"))?;
    let decoded_bytes = percent_decode_bytes(rest.as_bytes());
    let mut s = String::from_utf8(decoded_bytes).ok()?;
    // Handle Windows drive URI `/C:/path` -> `C:/path`.
    let bytes = s.as_bytes();
    if bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' {
        s.remove(0);
    }
    Some(PathBuf::from(s))
}

/// Parses a `text/uri-list` payload (ignoring `#` comment lines and blank lines)
/// into local `PathBuf`s (`REQ-FILE-010`).
pub fn parse_uri_list(raw: &str) -> Vec<PathBuf> {
    raw.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(file_uri_to_path)
        .collect()
}

fn hex_upper(nibble: u8) -> char {
    match nibble {
        0..=9 => (b'0' + nibble) as char,
        10..=15 => (b'A' + (nibble - 10)) as char,
        _ => '0',
    }
}

fn percent_decode_bytes(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i] == b'%'
            && i + 2 < input.len()
            && let (Some(h), Some(l)) = (from_hex(input[i + 1]), from_hex(input[i + 2]))
        {
            out.push((h << 4) | l);
            i += 3;
            continue;
        }
        out.push(input[i]);
        i += 1;
    }
    out
}

fn from_hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn os_path_from_bytes(bytes: &[u8]) -> Option<PathBuf> {
    #[cfg(unix)]
    {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        Some(PathBuf::from(OsStr::from_bytes(bytes)))
    }
    #[cfg(not(unix))]
    {
        std::str::from_utf8(bytes).ok().map(PathBuf::from)
    }
}

/// Returns the directory used to store `Open URL` temporary files (`REQ-NET-003`).
pub fn url_temp_cache_dir() -> PathBuf {
    std::env::temp_dir().join(URL_TEMP_SUBDIR)
}

/// Builds a managed temp filename `imgpui-<pid>-<tag>.<ext>` (`REQ-NET-003`).
pub fn format_url_temp_filename(pid: u32, unique_tag: &str, ext: &str) -> String {
    let clean_ext = ext.trim_start_matches('.');
    format!("imgpui-{pid}-{unique_tag}.{clean_ext}")
}

/// Sweeps crash-orphaned files in `cache_dir` (`REQ-NET-003`, `AC-FILE-008`).
///
/// - For `imgpui-<pid>-*` files (including `.part`): deletes **ONLY** when `!is_pid_alive(pid)`
///   (live PID files are NEVER deleted regardless of age!).
/// - For unrecognized filenames without a parseable `imgpui-<pid>-*` prefix: deletes ONLY when
///   modification age exceeds `max_age` (fallback, typically 24 hours).
pub fn sweep_orphan_temp_files<F>(
    cache_dir: &Path,
    now: SystemTime,
    max_age: Duration,
    is_pid_alive: F,
) -> usize
where
    F: Fn(u32) -> bool,
{
    let Ok(entries) = fs::read_dir(cache_dir) else {
        return 0;
    };

    let mut deleted = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };

        let should_delete = match parse_pid_from_temp_name(name) {
            Some(pid) => !is_pid_alive(pid),
            None => entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|mtime| now.duration_since(mtime).ok())
                .is_some_and(|age| age > max_age),
        };

        if should_delete && fs::remove_file(&path).is_ok() {
            deleted += 1;
        }
    }
    deleted
}

fn parse_pid_from_temp_name(name: &str) -> Option<u32> {
    let rest = name.strip_prefix("imgpui-")?;
    let pid_part = rest.split('-').next()?;
    pid_part.parse::<u32>().ok()
}

fn display_name(path: &Path) -> String {
    path.file_name()
        .and_then(|s| s.to_str())
        .map(str::to_string)
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tempfile::TempDir;

    #[test]
    fn ac_file_007_validate_filename_syntax_limits_and_cross_platform_rules() {
        // Valid names.
        assert!(validate_filename_syntax("photo.png", TargetOs::Windows).is_ok());
        assert!(validate_filename_syntax("archive.v2.webp", TargetOs::Windows).is_ok());
        assert!(validate_filename_syntax("console.png", TargetOs::Windows).is_ok());
        assert!(validate_filename_syntax("file:name.png", TargetOs::Linux).is_ok());
        assert!(validate_filename_syntax("CON", TargetOs::Linux).is_ok());

        // Cross-platform invalid (both `/` and `\` rejected everywhere).
        for os in [TargetOs::Windows, TargetOs::Linux] {
            assert!(validate_filename_syntax("", os).is_err());
            assert!(validate_filename_syntax("   ", os).is_err());
            assert!(validate_filename_syntax(".", os).is_err());
            assert!(validate_filename_syntax("..", os).is_err());
            assert!(validate_filename_syntax("a/b.png", os).is_err());
            assert!(validate_filename_syntax("a\\b.png", os).is_err());
            assert!(validate_filename_syntax("bad\0name.png", os).is_err());
            assert!(validate_filename_syntax("bad\nname.png", os).is_err());
        }

        // 255-limit: 128 two-byte UTF-8 chars (`é`) = 256 bytes (rejected on Linux) vs 128 UTF-16 units (allowed on Windows).
        let multi_byte_128 = "é".repeat(128);
        assert_eq!(multi_byte_128.len(), 256);
        assert_eq!(multi_byte_128.encode_utf16().count(), 128);
        assert!(validate_filename_syntax(&multi_byte_128, TargetOs::Linux).is_err());
        assert!(validate_filename_syntax(&multi_byte_128, TargetOs::Windows).is_ok());

        // 256 ASCII chars rejected on both; 255 ASCII chars allowed on both.
        let ascii_255 = "a".repeat(255);
        let ascii_256 = "a".repeat(256);
        assert!(validate_filename_syntax(&ascii_255, TargetOs::Linux).is_ok());
        assert!(validate_filename_syntax(&ascii_255, TargetOs::Windows).is_ok());
        assert!(validate_filename_syntax(&ascii_256, TargetOs::Linux).is_err());
        assert!(validate_filename_syntax(&ascii_256, TargetOs::Windows).is_err());

        // Windows-specific forbidden chars, trailing dot/space, reserved device names.
        for bad in [
            "a:b.png",
            "a*b.png",
            "a?b.png",
            "a<b.png",
            "a>b.png",
            "a|b.png",
            "a\"b.png",
            "trailing.",
            "trailing ",
            "CON",
            "con.png",
            "NUL.tar.gz",
            "PRN",
            "AUX.jpg",
            "COM1.png",
            "com9",
            "LPT1.webp",
            "lpt9.gif",
        ] {
            assert!(
                validate_filename_syntax(bad, TargetOs::Windows).is_err(),
                "Windows must reject {bad:?}"
            );
        }
    }

    #[test]
    fn ac_file_001_rename_execution_stem_selection_and_file_uri_round_trip() {
        assert_eq!(stem_selection_range("archive.v2.png"), (0, 10));
        assert_eq!(stem_selection_range("photo.jpg"), (0, 5));
        assert_eq!(stem_selection_range(".hidden"), (0, 7));
        assert_eq!(stem_selection_range("README"), (0, 6));

        let dir = TempDir::new().unwrap();
        let src = dir.path().join("old.png");
        let existing = dir.path().join("taken.png");
        fs::write(&src, b"1").unwrap();
        fs::write(&existing, b"2").unwrap();

        assert!(matches!(
            execute_rename(&src, "taken.png", TargetOs::current()),
            Err(FileOpError::TargetAlreadyExists { .. })
        ));
        let renamed = execute_rename(&src, "new.png", TargetOs::current()).unwrap();
        assert!(renamed.exists());
        assert!(!src.exists());

        // Missing source error.
        assert!(matches!(
            execute_rename(
                &dir.path().join("missing.png"),
                "x.png",
                TargetOs::current()
            ),
            Err(FileOpError::NotFound { .. })
        ));

        // RFC 8089 file:// URI percent-encoding & decoding round-trip.
        let sample = Path::new("/tmp/my photos/100% #1?фото.png");
        let uri = path_to_file_uri(sample);
        assert!(uri.starts_with("file:///tmp/my%20photos/100%25%20%231%3F"));
        assert_eq!(file_uri_to_path(&uri).as_deref(), Some(sample));

        let list = format!("# comment\n{uri}\r\n");
        assert_eq!(parse_uri_list(&list), vec![sample.to_path_buf()]);
    }

    #[test]
    fn ac_file_002_recents_in_memory_and_async_fs_audit() {
        let dir = TempDir::new().unwrap();
        let mut recents = Vec::new();
        let mut paths = Vec::new();
        for i in 0..12 {
            let p = dir.path().join(format!("img_{i}.png"));
            fs::write(&p, b"x").unwrap();
            paths.push(p);
        }

        let missing_path = dir.path().join("missing.png");
        recents.push(RecentEntry {
            file_name: "missing.png".into(),
            file_path: missing_path.clone(),
        });
        for (i, p) in paths.iter().enumerate() {
            recents.push(RecentEntry {
                file_name: format!("img_{i}.png"),
                file_path: p.clone(),
            });
        }
        recents.push(RecentEntry {
            file_name: "img_0.png".into(),
            file_path: paths[0].clone(),
        });

        // In-memory audit deduplicates & caps at 10 without touching disk (missing_path still present if in top 10).
        let mut mem_copy = recents.clone();
        audit_recents_in_memory(&mut mem_copy, true);
        assert_eq!(mem_copy.len(), MAX_RECENTS);
        assert_eq!(mem_copy[0].file_path, missing_path);

        // Background FS audit removes missing_path and returns it for StatePatch::RemovePaths.
        let pruned = audit_recents_fs(&mut recents, true);
        assert_eq!(pruned, vec![missing_path]);
        assert_eq!(recents.len(), MAX_RECENTS);
        assert_eq!(recents[0].file_name, "img_0.png");

        audit_recents_in_memory(&mut recents, false);
        assert!(recents.is_empty());
    }

    #[test]
    fn ac_file_003_fifo_undo_queue_preserves_rapid_deletes_and_trashinfo_path_decode() {
        let queue = UndoDeleteQueue::new();
        let release_a = Arc::new(AtomicBool::new(false));
        let rel_a = Arc::clone(&release_a);

        // Delete A blocks briefly; delete B is queued behind A — A MUST NOT be cancelled!
        let slot_a = queue.push_and_resolve(PathBuf::from("/pics/a.png"), move |_| {
            while !rel_a.load(Ordering::Acquire) {
                thread::sleep(Duration::from_millis(5));
            }
            Some(OsString::from("id-a"))
        });
        let slot_b = queue.push_and_resolve(PathBuf::from("/pics/b.png"), |_| {
            Some(OsString::from("id-b"))
        });

        // User pops B immediately while Pending, then releases A; both resolve cleanly!
        let popped_b = queue.pop().unwrap();
        let popped_a = queue.pop().unwrap();
        assert_eq!(popped_b.original_path(), Path::new("/pics/b.png"));
        assert_eq!(popped_a.original_path(), Path::new("/pics/a.png"));

        release_a.store(true, Ordering::Release);
        assert_eq!(
            slot_a.wait_resolved(Duration::from_secs(2)),
            Some(OsString::from("id-a"))
        );
        assert_eq!(
            slot_b.wait_resolved(Duration::from_secs(2)),
            Some(OsString::from("id-b"))
        );

        // Linux .trashinfo Path= percent-decoding check.
        let info = "[Trash Info]\nPath=%2Fhome%2Fuser%2Fmy%20photo%20%231.png\nDeletionDate=2026-12-12T10:00:00\n";
        assert_eq!(
            parse_trashinfo_path(info, Path::new("/home/user/.local/share/Trash")),
            Some(PathBuf::from("/home/user/my photo #1.png"))
        );
    }

    #[test]
    fn ac_file_008_orphan_sweep_never_deletes_live_pid_even_if_older_than_24h() {
        let dir = TempDir::new().unwrap();
        let live_pid = 4242u32;
        let dead_pid = 999_999u32;

        let live_file = dir
            .path()
            .join(format_url_temp_filename(live_pid, "abc", "gif"));
        let dead_file = dir
            .path()
            .join(format_url_temp_filename(dead_pid, "xyz", "png"));
        let dead_part = dir.path().join(format!("imgpui-{dead_pid}-dl.part"));
        let unrecognized_old = dir.path().join("stray_old.png");

        fs::write(&live_file, b"live").unwrap();
        fs::write(&dead_file, b"dead").unwrap();
        fs::write(&dead_part, b"part").unwrap();
        fs::write(&unrecognized_old, b"stray").unwrap();

        // Simulate `now` being 48 hours in the future so BOTH live_file and unrecognized_old are >24h old!
        let future_now = SystemTime::now() + Duration::from_secs(48 * 3600);
        let deleted = sweep_orphan_temp_files(
            dir.path(),
            future_now,
            Duration::from_secs(24 * 3600),
            |pid| pid == live_pid,
        );

        assert_eq!(deleted, 3);
        assert!(
            live_file.exists(),
            "live PID file must NEVER be deleted even >24h"
        );
        assert!(!dead_file.exists());
        assert!(!dead_part.exists());
        assert!(!unrecognized_old.exists());
    }

    #[test]
    fn ac_file_009_per_os_delete_feasibility_precheck() {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("sample.png");
        fs::write(&file, b"x").unwrap();

        let mut perms = fs::metadata(&file).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&file, perms).unwrap();

        let res = check_delete_feasibility(&file);
        #[cfg(target_os = "windows")]
        assert!(matches!(res, Err(FileOpError::ReadOnly { .. })));
        #[cfg(not(target_os = "windows"))]
        assert!(
            res.is_ok(),
            "Linux delete feasibility depends on parent dir, not file bit"
        );

        // Cleanup readonly flag so TempDir drops cleanly on Windows.
        let mut writable = fs::metadata(&file).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        writable.set_readonly(false);
        fs::set_permissions(&file, writable).unwrap();
    }
}
