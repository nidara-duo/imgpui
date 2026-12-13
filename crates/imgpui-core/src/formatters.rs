//! Pure display formatters (`REQ-WIN-008`, `REQ-DLG-005`, `AC-WIN-002`, `AC-DLG-003`).

use crate::actions::ActiveSourceKind;
use crate::config::TitleBarMode;

/// Formats a byte count using binary IEC units (`B`, `KiB`, `MiB`, `GiB`, `TiB`).
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: &[&str] = &["B", "KiB", "MiB", "GiB", "TiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }

    let mut value = bytes as f64;
    let mut unit_idx = 0usize;
    while value >= 1024.0 && unit_idx + 1 < UNITS.len() {
        value /= 1024.0;
        unit_idx += 1;
    }

    format!("{value:.2} {}", UNITS[unit_idx])
}

/// Formats an unsigned integer with comma thousand separators (e.g. `1,234,567`).
pub fn format_grouped_u64(value: u64) -> String {
    let digits = value.to_string();
    let len = digits.len();
    let mut out = String::with_capacity(len + len / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (len - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Formats image dimensions as megapixels rounded to 1 decimal place (e.g. `"2.1"`).
pub fn format_megapixels(width: u32, height: u32) -> String {
    let pixels = (width as u64) * (height as u64);
    let mp = (pixels as f64) / 1_000_000.0;
    format!("{mp:.1}")
}

/// Computes greatest common divisor and formats reduced aspect ratio (`1920x1080 -> "16:9"`).
/// Returns `"-"` if either dimension is zero.
pub fn format_aspect_ratio(width: u32, height: u32) -> String {
    if width == 0 || height == 0 {
        return "-".to_string();
    }
    let g = gcd(width, height);
    format!("{}:{}", width / g, height / g)
}

fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a
}

/// Parses a `#RRGGBB` hex color string into `(r, g, b)`.
pub fn parse_hex_rgb(hex: &str) -> Option<(u8, u8, u8)> {
    let raw = hex.trim().strip_prefix('#').unwrap_or(hex.trim());
    if raw.len() != 6 || !raw.is_ascii() {
        return None;
    }
    let r = u8::from_str_radix(&raw[0..2], 16).ok()?;
    let g = u8::from_str_radix(&raw[2..4], 16).ok()?;
    let b = u8::from_str_radix(&raw[4..6], 16).ok()?;
    Some((r, g, b))
}

/// Computes perceived luminance in `[0.0, 1.0]` (`REQ-VIEW-018`, `REQ-WIN-016`).
pub fn perceived_luminance(r: u8, g: u8, b: u8) -> f64 {
    (0.299 * f64::from(r) + 0.587 * f64::from(g) + 0.114 * f64::from(b)) / 255.0
}

/// Returns `true` when centered error-overlay text should use dark `#000000` ink (`L > 0.5`,
/// `REQ-WIN-016`), and `false` for light `#FFFFFF` ink.
pub fn error_overlay_uses_dark_text(bg_hex: &str) -> bool {
    parse_hex_rgb(bg_hex).is_some_and(|(r, g, b)| perceived_luminance(r, g, b) > 0.5)
}

/// Inputs for formatting the window titlebar & fullscreen details strip (`REQ-WIN-008`).
#[derive(Debug, Clone)]
pub struct TitleBarInput<'a> {
    pub mode: TitleBarMode,
    pub app_name: &'a str,
    pub source_kind: ActiveSourceKind,
    /// Filename, URL basename, or localized `"Clipboard Image"` label.
    pub display_name: Option<&'a str>,
    /// 0-based index in folder (`Some` only for `DiskFile`).
    pub folder_index: Option<usize>,
    pub folder_total: usize,
    pub base_size: Option<(u32, u32)>,
    pub file_size_bytes: Option<u64>,
    pub has_error: bool,
}

/// Formats the window title according to `REQ-WIN-008`.
pub fn format_titlebar(input: &TitleBarInput<'_>) -> String {
    let app = input.app_name;

    if input.source_kind == ActiveSourceKind::Empty {
        return app.to_string();
    }

    let Some(name) = input.display_name else {
        return app.to_string();
    };

    match input.mode {
        TitleBarMode::Basic => app.to_string(),
        TitleBarMode::Minimal => name.to_string(),
        TitleBarMode::Practical => {
            if input.source_kind == ActiveSourceKind::DiskFile
                && let Some(idx) = input.folder_index
                && input.folder_total > 0
            {
                return format!("{}/{} - {}", idx + 1, input.folder_total, name);
            }
            name.to_string()
        }
        TitleBarMode::Verbose => {
            let mut parts = Vec::with_capacity(4);
            if input.source_kind == ActiveSourceKind::DiskFile {
                if let Some(idx) = input.folder_index {
                    if input.folder_total > 0 {
                        parts.push(format!("{}/{} - {}", idx + 1, input.folder_total, name));
                    } else {
                        parts.push(name.to_string());
                    }
                } else {
                    parts.push(name.to_string());
                }
            } else {
                parts.push(name.to_string());
            }

            if !input.has_error {
                if let Some((w, h)) = input.base_size {
                    parts.push(format!("{w}x{h}"));
                }
                if let Some(size) = input.file_size_bytes
                    && size > 0
                {
                    parts.push(format_bytes(size));
                }
            }

            parts.push(app.to_string());
            parts.join(" - ")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_bytes_covers_boundaries() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(1023), "1023 B");
        assert_eq!(format_bytes(1024), "1.00 KiB");
        assert_eq!(format_bytes(1536), "1.50 KiB");
        assert_eq!(format_bytes(1024 * 1024), "1.00 MiB");
        assert_eq!(format_bytes(2 * 1024 * 1024 * 1024), "2.00 GiB");
    }

    #[test]
    fn format_grouped_u64_groups_thousands() {
        assert_eq!(format_grouped_u64(0), "0");
        assert_eq!(format_grouped_u64(999), "999");
        assert_eq!(format_grouped_u64(1_000), "1,000");
        assert_eq!(format_grouped_u64(1_234_567), "1,234,567");
    }

    #[test]
    fn format_aspect_ratio_handles_common_and_zero_cases() {
        assert_eq!(format_aspect_ratio(1920, 1080), "16:9");
        assert_eq!(format_aspect_ratio(1000, 1000), "1:1");
        assert_eq!(format_aspect_ratio(3000, 2000), "3:2");
        assert_eq!(format_aspect_ratio(0, 100), "-");
        assert_eq!(format_aspect_ratio(100, 0), "-");
        assert_eq!(format_aspect_ratio(0, 0), "-");
    }

    #[test]
    fn format_megapixels_rounds_to_one_decimal() {
        assert_eq!(format_megapixels(1920, 1080), "2.1");
        assert_eq!(format_megapixels(4000, 3000), "12.0");
        assert_eq!(format_megapixels(16, 16), "0.0");
    }

    #[test]
    fn format_titlebar_covers_all_modes_and_sources() {
        let base_disk = TitleBarInput {
            mode: TitleBarMode::Basic,
            app_name: "imgpui",
            source_kind: ActiveSourceKind::DiskFile,
            display_name: Some("photo.jpg"),
            folder_index: Some(2),
            folder_total: 42,
            base_size: Some((3000, 2000)),
            file_size_bytes: Some(2_097_152),
            has_error: false,
        };

        assert_eq!(format_titlebar(&base_disk), "imgpui");

        let minimal = TitleBarInput {
            mode: TitleBarMode::Minimal,
            ..base_disk.clone()
        };
        assert_eq!(format_titlebar(&minimal), "photo.jpg");

        let practical = TitleBarInput {
            mode: TitleBarMode::Practical,
            ..base_disk.clone()
        };
        assert_eq!(format_titlebar(&practical), "3/42 - photo.jpg");

        let verbose = TitleBarInput {
            mode: TitleBarMode::Verbose,
            ..base_disk.clone()
        };
        assert_eq!(
            format_titlebar(&verbose),
            "3/42 - photo.jpg - 3000x2000 - 2.00 MiB - imgpui"
        );

        // Errored disk file omits dimensions and size in Verbose mode.
        let errored = TitleBarInput {
            mode: TitleBarMode::Verbose,
            has_error: true,
            ..base_disk.clone()
        };
        assert_eq!(format_titlebar(&errored), "3/42 - photo.jpg - imgpui");

        // Clipboard image omits folder index and zero size.
        let clipboard = TitleBarInput {
            mode: TitleBarMode::Verbose,
            source_kind: ActiveSourceKind::Clipboard,
            display_name: Some("Clipboard Image"),
            folder_index: None,
            folder_total: 0,
            base_size: Some((800, 600)),
            file_size_bytes: Some(0),
            has_error: false,
            app_name: "imgpui",
        };
        assert_eq!(
            format_titlebar(&clipboard),
            "Clipboard Image - 800x600 - imgpui"
        );

        // Empty window always displays app name.
        let empty = TitleBarInput {
            mode: TitleBarMode::Verbose,
            source_kind: ActiveSourceKind::Empty,
            display_name: None,
            ..base_disk
        };
        assert_eq!(format_titlebar(&empty), "imgpui");
    }

    #[test]
    fn error_overlay_contrast_follows_perceived_luminance() {
        assert_eq!(parse_hex_rgb("#212121"), Some((0x21, 0x21, 0x21)));
        assert!(!error_overlay_uses_dark_text("#212121"));
        assert!(error_overlay_uses_dark_text("#F0F0F0"));
        assert!(error_overlay_uses_dark_text("#FFFFFF"));
        assert!(!error_overlay_uses_dark_text("not-a-color"));
    }
}
