//! Folder scanning, 6 sort modes, navigation, loop-aware preload indices,
//! and 3-second rescan throttle (`REQ-CORE-022..028`, `AC-CORE-008`, `AC-CORE-010`).

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use unicode_normalization::UnicodeNormalization;

use crate::config::{SortMode, TargetOs};
use crate::decode::is_supported_extension;
use crate::platform::is_hidden_file;

/// Rescan throttle duration during rapid folder browsing (`REQ-CORE-028`).
pub const RESCAN_THROTTLE: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderEntry {
    pub path: PathBuf,
    pub file_name: String,
    pub modified_ns: i128,
    pub created_ns: i128,
    pub size_bytes: u64,
    pub mime_type: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavMode {
    First,
    Previous,
    Next,
    Last,
    Random,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NavOutcome {
    pub target_index: usize,
    pub search_direction: i8,
    pub cancel_slideshow: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DirSignature {
    dir_path: PathBuf,
    file_count: usize,
    sort_mode: SortMode,
    sort_descending: bool,
}

/// Manages sorted directory listings, current index, and navigation math.
#[derive(Debug, Clone)]
pub struct FolderNavigator {
    entries: Vec<FolderEntry>,
    current_index: Option<usize>,
    last_signature: Option<DirSignature>,
    random_seed: u64,
    last_loaded_at_ms: Option<u64>,
}

impl Default for FolderNavigator {
    fn default() -> Self {
        Self::new(0x5EED_1234_5678_9ABC)
    }
}

impl FolderNavigator {
    pub fn new(initial_seed: u64) -> Self {
        Self {
            entries: Vec::new(),
            current_index: None,
            last_signature: None,
            random_seed: initial_seed.max(1),
            last_loaded_at_ms: None,
        }
    }

    pub fn entries(&self) -> &[FolderEntry] {
        &self.entries
    }

    pub fn current_index(&self) -> Option<usize> {
        self.current_index
    }

    pub fn record_loaded_at(&mut self, now_ms: u64) {
        self.last_loaded_at_ms = Some(now_ms);
    }

    /// Returns `true` if `>= 3000 ms` elapsed since last load (or never loaded) (`REQ-CORE-028`).
    pub fn should_rescan(&self, now_ms: u64) -> bool {
        match self.last_loaded_at_ms {
            None => true,
            Some(prev) => now_ms.saturating_sub(prev) >= RESCAN_THROTTLE.as_millis() as u64,
        }
    }

    /// Scans `dir_path` (non-recursively), filters compatible files, and sorts them.
    pub fn scan_directory(
        &mut self,
        dir_path: &Path,
        sort_mode: SortMode,
        sort_descending: bool,
        skip_hidden: bool,
        allow_mime_sniffing: bool,
        seed_source: u64,
    ) {
        let mut collected = Vec::new();
        if let Ok(read_dir) = fs::read_dir(dir_path) {
            for item in read_dir.flatten() {
                let path = item.path();
                let Ok(meta) = fs::metadata(&path) else {
                    continue;
                };
                if !meta.is_file() {
                    continue;
                }
                let Some(file_name) = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .map(str::to_string)
                else {
                    continue;
                };
                // ALWAYS skip macOS AppleDouble metadata files (`REQ-CORE-024`).
                if file_name.starts_with("._") {
                    continue;
                }
                if skip_hidden && is_hidden_file(&path) {
                    continue;
                }

                let mut matched = is_supported_extension(&path);
                let mut mime_type = String::new();

                if !matched && (allow_mime_sniffing || sort_mode == SortMode::Type) {
                    if let Some(detected) = sniff_supported_mime(&path) {
                        matched = true;
                        mime_type = detected;
                    }
                } else if matched && sort_mode == SortMode::Type {
                    mime_type = sniff_supported_mime(&path)
                        .unwrap_or_else(|| guess_mime_from_ext(&path).to_string());
                }

                if !matched {
                    continue;
                }

                let modified_ns = meta.modified().ok().map(system_time_to_ns).unwrap_or(0);
                let created_ns = meta
                    .created()
                    .ok()
                    .map(system_time_to_ns)
                    .unwrap_or(modified_ns);

                collected.push(FolderEntry {
                    path,
                    file_name,
                    modified_ns,
                    created_ns,
                    size_bytes: meta.len(),
                    mime_type,
                });
            }
        }

        let signature = DirSignature {
            dir_path: dir_path.to_path_buf(),
            file_count: collected.len(),
            sort_mode,
            sort_descending,
        };
        if self.last_signature.as_ref() != Some(&signature) {
            self.random_seed = seed_source.max(1);
            self.last_signature = Some(signature);
        }

        sort_entries(&mut collected, sort_mode, sort_descending, self.random_seed);
        self.entries = collected;
    }

    /// Replaces entries directly (convenient for pure unit tests) and sorts them.
    pub fn set_entries_sorted(
        &mut self,
        dir_path: PathBuf,
        mut entries: Vec<FolderEntry>,
        sort_mode: SortMode,
        sort_descending: bool,
        seed_source: u64,
    ) {
        let signature = DirSignature {
            dir_path,
            file_count: entries.len(),
            sort_mode,
            sort_descending,
        };
        if self.last_signature.as_ref() != Some(&signature) {
            self.random_seed = seed_source.max(1);
            self.last_signature = Some(signature);
        }
        sort_entries(&mut entries, sort_mode, sort_descending, self.random_seed);
        self.entries = entries;
    }

    /// Resolves `target` in `entries` normalizing Unicode NFC and Windows case (`REQ-CORE-026`).
    pub fn update_current_index(&mut self, target: &Path, os: TargetOs) -> Option<usize> {
        let target_norm = normalize_path_key(target, os);
        let found = self
            .entries
            .iter()
            .position(|e| normalize_path_key(&e.path, os) == target_norm);
        self.current_index = found;
        found
    }

    /// Computes navigation target index (`REQ-CORE-027`).
    /// `random_u64` supplies deterministic entropy for `NavMode::Random`.
    pub fn compute_navigation(
        &self,
        mode: NavMode,
        loop_folders: bool,
        random_u64: u64,
    ) -> Option<NavOutcome> {
        let len = self.entries.len();
        if len == 0 {
            return None;
        }
        let cur = self.current_index.unwrap_or(0).min(len - 1);

        let outcome = match mode {
            NavMode::First => NavOutcome {
                target_index: 0,
                search_direction: 1,
                cancel_slideshow: false,
            },
            NavMode::Last => NavOutcome {
                target_index: len - 1,
                search_direction: -1,
                cancel_slideshow: false,
            },
            NavMode::Previous => {
                if cur == 0 {
                    if loop_folders {
                        NavOutcome {
                            target_index: len - 1,
                            search_direction: -1,
                            cancel_slideshow: false,
                        }
                    } else {
                        NavOutcome {
                            target_index: 0,
                            search_direction: -1,
                            cancel_slideshow: true,
                        }
                    }
                } else {
                    NavOutcome {
                        target_index: cur - 1,
                        search_direction: -1,
                        cancel_slideshow: false,
                    }
                }
            }
            NavMode::Next => {
                if cur + 1 >= len {
                    if loop_folders {
                        NavOutcome {
                            target_index: 0,
                            search_direction: 1,
                            cancel_slideshow: false,
                        }
                    } else {
                        NavOutcome {
                            target_index: len - 1,
                            search_direction: 1,
                            cancel_slideshow: true,
                        }
                    }
                } else {
                    NavOutcome {
                        target_index: cur + 1,
                        search_direction: 1,
                        cancel_slideshow: false,
                    }
                }
            }
            NavMode::Random => {
                let idx = if len == 1 {
                    0
                } else {
                    let pick = (random_u64 as usize) % (len - 1);
                    if pick >= cur { pick + 1 } else { pick }
                };
                NavOutcome {
                    target_index: idx,
                    search_direction: 1,
                    cancel_slideshow: false,
                }
            }
        };

        Some(outcome)
    }

    /// Computes deduplicated neighbor indices to preload (`REQ-CORE-022`).
    pub fn preload_indices(&self, distance: usize, loop_folders: bool) -> Vec<usize> {
        let len = self.entries.len();
        if distance == 0 || len <= 1 {
            return Vec::new();
        }
        let Some(cur) = self.current_index else {
            return Vec::new();
        };

        let mut seen = HashSet::new();
        seen.insert(cur);
        let mut out = Vec::new();

        for offset in 1..=distance {
            // Prioritize +offset (next) then -offset (previous).
            for delta in [offset as isize, -(offset as isize)] {
                let raw = cur as isize + delta;
                let resolved = if loop_folders {
                    Some(raw.rem_euclid(len as isize) as usize)
                } else if raw >= 0 && (raw as usize) < len {
                    Some(raw as usize)
                } else {
                    None
                };

                if let Some(idx) = resolved
                    && seen.insert(idx)
                {
                    out.push(idx);
                }
            }
        }
        out
    }
}

fn sort_entries(entries: &mut [FolderEntry], mode: SortMode, descending: bool, random_seed: u64) {
    match mode {
        SortMode::Name => {
            entries.sort_by(|a, b| {
                let ord = alphanumeric_sort::compare_str(
                    a.file_name.to_lowercase(),
                    b.file_name.to_lowercase(),
                )
                .then_with(|| a.file_name.cmp(&b.file_name));
                if descending { ord.reverse() } else { ord }
            });
        }
        SortMode::DateModified => {
            entries.sort_by(|a, b| {
                let ord = a
                    .modified_ns
                    .cmp(&b.modified_ns)
                    .then_with(|| a.file_name.cmp(&b.file_name));
                if descending { ord.reverse() } else { ord }
            });
        }
        SortMode::DateCreated => {
            entries.sort_by(|a, b| {
                let ord = a
                    .created_ns
                    .cmp(&b.created_ns)
                    .then_with(|| a.file_name.cmp(&b.file_name));
                if descending { ord.reverse() } else { ord }
            });
        }
        SortMode::Size => {
            entries.sort_by(|a, b| {
                let ord = a
                    .size_bytes
                    .cmp(&b.size_bytes)
                    .then_with(|| a.file_name.cmp(&b.file_name));
                if descending { ord.reverse() } else { ord }
            });
        }
        SortMode::Type => {
            entries.sort_by(|a, b| {
                let ord = a
                    .mime_type
                    .cmp(&b.mime_type)
                    .then_with(|| alphanumeric_sort::compare_str(&a.file_name, &b.file_name));
                if descending { ord.reverse() } else { ord }
            });
        }
        SortMode::Random => {
            // Deterministic SplitMix64 Fisher-Yates shuffle (`REQ-CORE-025`).
            let mut state = random_seed;
            for i in (1..entries.len()).rev() {
                state = splitmix64(state);
                let j = (state as usize) % (i + 1);
                entries.swap(i, j);
            }
            if descending {
                entries.reverse();
            }
        }
    }
}

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = x;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn normalize_path_key(path: &Path, os: TargetOs) -> String {
    let s: String = path.to_string_lossy().nfc().collect();
    match os {
        TargetOs::Windows => s.to_lowercase(),
        TargetOs::Linux => s,
    }
}

fn system_time_to_ns(time: SystemTime) -> i128 {
    match time.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(d) => d.as_nanos() as i128,
        Err(e) => -(e.duration().as_nanos() as i128),
    }
}

fn sniff_supported_mime(path: &Path) -> Option<String> {
    let mut buf = [0u8; 512];
    let mut file = fs::File::open(path).ok()?;
    let n = std::io::Read::read(&mut file, &mut buf).ok()?;
    let head = &buf[..n];

    if let Some(kind) = infer::get(head) {
        let mime = kind.mime_type();
        if mime == "application/pdf" {
            return None;
        }
        if mime.starts_with("image/") {
            return Some(mime.to_string());
        }
    }

    // Basic SVG XML sniff.
    if let Ok(text) = std::str::from_utf8(head)
        && text.contains("<svg")
    {
        return Some("image/svg+xml".to_string());
    }
    None
}

fn guess_mime_from_ext(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("png" | "apng") => "image/png",
        Some("jpg" | "jpeg" | "jpe" | "jfi" | "jfif") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("svg" | "svgz") => "image/svg+xml",
        Some("bmp" | "dib") => "image/bmp",
        Some("ico" | "cur") => "image/x-icon",
        Some("tif" | "tiff") => "image/tiff",
        Some("qoi") => "image/qoi",
        Some("jxl") => "image/jxl",
        Some("avif") => "image/avif",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn entry(name: &str, mtime: i128, size: u64, mime: &str) -> FolderEntry {
        FolderEntry {
            path: PathBuf::from(format!("/pics/{name}")),
            file_name: name.into(),
            modified_ns: mtime,
            created_ns: mtime,
            size_bytes: size,
            mime_type: mime.into(),
        }
    }

    #[test]
    fn ac_core_008_natural_name_and_intuitive_asc_desc_sorting() {
        let mut nav = FolderNavigator::default();
        let data = vec![
            entry("img10.png", 300, 3000, "image/png"),
            entry("img2.jpg", 100, 500, "image/jpeg"),
            entry("img1.webp", 200, 1500, "image/webp"),
        ];

        // Natural Name ascending: img1 < img2 < img10.
        nav.set_entries_sorted(
            PathBuf::from("/pics"),
            data.clone(),
            SortMode::Name,
            false,
            7,
        );
        let names: Vec<_> = nav.entries().iter().map(|e| e.file_name.as_str()).collect();
        assert_eq!(names, vec!["img1.webp", "img2.jpg", "img10.png"]);

        // Size ascending: smallest -> largest (`REQ-CORE-025` intuitive semantics!).
        nav.set_entries_sorted(
            PathBuf::from("/pics"),
            data.clone(),
            SortMode::Size,
            false,
            7,
        );
        let names: Vec<_> = nav.entries().iter().map(|e| e.file_name.as_str()).collect();
        assert_eq!(names, vec!["img2.jpg", "img1.webp", "img10.png"]);

        // DateModified descending: newest -> oldest.
        nav.set_entries_sorted(
            PathBuf::from("/pics"),
            data.clone(),
            SortMode::DateModified,
            true,
            7,
        );
        let names: Vec<_> = nav.entries().iter().map(|e| e.file_name.as_str()).collect();
        assert_eq!(names, vec!["img10.png", "img1.webp", "img2.jpg"]);

        // Random seed stability: same signature preserves exact shuffle even with new seed_source!
        nav.set_entries_sorted(
            PathBuf::from("/pics"),
            data.clone(),
            SortMode::Random,
            false,
            42,
        );
        let first_shuffle: Vec<_> = nav.entries().iter().map(|e| e.file_name.clone()).collect();
        nav.set_entries_sorted(PathBuf::from("/pics"), data, SortMode::Random, false, 9999);
        let second_shuffle: Vec<_> = nav.entries().iter().map(|e| e.file_name.clone()).collect();
        assert_eq!(first_shuffle, second_shuffle);
    }

    #[test]
    fn ac_core_008_folder_scanner_skips_appledouble_pdf_and_supports_mime_sniffing() {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("._ghost.png"), b"appledouble").unwrap();
        fs::write(dir.path().join("doc.pdf"), b"%PDF-1.7").unwrap();
        fs::write(dir.path().join("good.png"), b"\x89PNG\r\n\x1a\n").unwrap();
        // Extensionless PNG file discovered only when MIME content detection is ON.
        fs::write(
            dir.path().join("noext_png"),
            b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR",
        )
        .unwrap();

        let mut nav = FolderNavigator::default();
        nav.scan_directory(dir.path(), SortMode::Name, false, true, false, 1);
        assert_eq!(nav.entries().len(), 1);
        assert_eq!(nav.entries()[0].file_name, "good.png");

        nav.scan_directory(dir.path(), SortMode::Name, false, true, true, 1);
        assert_eq!(nav.entries().len(), 2);
    }

    #[test]
    fn ac_core_010_navigation_unicode_index_preload_dedup_and_3s_throttle() {
        let mut nav = FolderNavigator::default();
        // Store NFD decomposed filename `e\u{0301}.png`, query with NFC `\u{00e9}.png` & uppercase!
        let nfd_path = PathBuf::from("/pics/caf\u{0065}\u{0301}.png");
        let nfc_query = PathBuf::from("/PICS/CAF\u{00E9}.PNG");
        let list = vec![
            FolderEntry {
                path: nfd_path,
                file_name: "cafe\u{0301}.png".into(),
                modified_ns: 1,
                created_ns: 1,
                size_bytes: 10,
                mime_type: "image/png".into(),
            },
            entry("b.png", 2, 20, "image/png"),
            entry("c.png", 3, 30, "image/png"),
        ];
        nav.set_entries_sorted(PathBuf::from("/pics"), list, SortMode::Name, false, 1);

        assert_eq!(
            nav.update_current_index(&nfc_query, TargetOs::Windows),
            Some(2)
        );

        // At last index (2): Next with loop=true wraps to 0; loop=false cancels slideshow.
        let wrapped = nav.compute_navigation(NavMode::Next, true, 0).unwrap();
        assert_eq!(wrapped.target_index, 0);
        assert!(!wrapped.cancel_slideshow);

        let stopped = nav.compute_navigation(NavMode::Next, false, 0).unwrap();
        assert_eq!(stopped.target_index, 2);
        assert!(stopped.cancel_slideshow);

        // Preload window distance=4 on a 3-file folder deduplicates to strictly [0, 1] (never cur=2 or dups).
        let preload = nav.preload_indices(4, true);
        assert_eq!(preload, vec![0, 1]);

        // 3-second rescan throttle via deterministic timestamps.
        assert!(nav.should_rescan(1000));
        nav.record_loaded_at(1000);
        assert!(!nav.should_rescan(3999));
        assert!(nav.should_rescan(4000));
    }
}
