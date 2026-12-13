//! Network helpers: `Open URL` streaming downloader with `.part` staging + short socket timeout
//! cancel polling (`REQ-NET-001..004`), GitHub repository targeting, 4-hour startup update
//! throttle, and semver comparison (`REQ-NET-005..009`, `AC-FILE-004..005`).

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use ureq::tls::{TlsConfig, TlsProvider};

use crate::decode::{DecodeOptions, DecodedImage, ImageSource, decode_path};
use crate::error::NetworkError;
use crate::file_ops::format_url_temp_filename;

/// Startup rate limit for automatic update checks (`4 hours`, `REQ-NET-007`).
pub const STARTUP_CHECK_INTERVAL_SECS: i64 = 4 * 3600;

/// Hard download payload cap for `Open URL` (`256 MiB`, `REQ-NET-002`).
pub const MAX_URL_DOWNLOAD_BYTES: u64 = 256 * 1024 * 1024;

static RUSTLS_RING_INIT: OnceLock<()> = OnceLock::new();

fn ensure_rustls_ring_provider() {
    RUSTLS_RING_INIT.get_or_init(|| {
        #[allow(deprecated)]
        let provider = rustls::crypto::ring::default_provider();
        let _ = provider.install_default();
    });
}

fn build_ureq_agent(
    connect_timeout: Duration,
    read_poll_timeout: Duration,
    max_redirects: u32,
) -> ureq::Agent {
    ensure_rustls_ring_provider();
    let tls = TlsConfig::builder().provider(TlsProvider::Rustls).build();
    ureq::Agent::config_builder()
        .tls_config(tls)
        .timeout_connect(Some(connect_timeout))
        .timeout_per_read(Some(read_poll_timeout))
        .max_redirects(max_redirects)
        .http_status_as_error(false)
        .build()
        .into()
}

/// Builds the mandatory `User-Agent` header (`REQ-NET-002`, `REQ-NET-006`).
pub fn user_agent_header(version: &str, repository_url: &str) -> String {
    if repository_url.trim().is_empty() {
        format!("imgpui/{version}")
    } else {
        format!("imgpui/{version} (+{})", repository_url.trim())
    }
}

/// Validates that `raw` is a syntactically valid `http://` or `https://` URL (`REQ-NET-001`).
pub fn validate_http_url(raw: &str) -> Result<String, NetworkError> {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    let rest = if let Some(r) = lower.strip_prefix("https://") {
        r
    } else if let Some(r) = lower.strip_prefix("http://") {
        r
    } else {
        return Err(NetworkError::InvalidUrl);
    };

    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    if host.is_empty() || host.contains(char::is_whitespace) {
        return Err(NetworkError::InvalidUrl);
    }

    Ok(trimmed.to_string())
}

/// Configuration for `download_url_to_cache` (`REQ-NET-002..003`).
#[derive(Debug, Clone)]
pub struct DownloadConfig {
    pub user_agent: String,
    pub connect_timeout: Duration,
    /// Short per-read socket poll timeout so `cancel_flag` aborts promptly (`250–500 ms`).
    pub read_poll_timeout: Duration,
    /// Overall idle/no-progress deadline (`30 s`, `REQ-NET-002`).
    pub idle_timeout: Duration,
    pub max_bytes: u64,
    pub max_redirects: u32,
}

impl Default for DownloadConfig {
    fn default() -> Self {
        Self {
            user_agent: user_agent_header(env!("CARGO_PKG_VERSION"), env!("CARGO_PKG_REPOSITORY")),
            connect_timeout: Duration::from_secs(15),
            read_poll_timeout: Duration::from_millis(250),
            idle_timeout: Duration::from_secs(30),
            max_bytes: MAX_URL_DOWNLOAD_BYTES,
            max_redirects: 5,
        }
    }
}

/// Result of a validated `Open URL` download (`REQ-NET-003`).
#[derive(Debug, Clone)]
pub struct DownloadedImage {
    pub temp_path: PathBuf,
    pub decoded: DecodedImage,
}

/// Streams `raw_url` into `cache_dir/imgpui-<pid>-<tag>.part`, validates via `decode_path`,
/// infers true format/extension, and atomically renames to `imgpui-<pid>-<tag>.<ext>`
/// (`REQ-NET-001..004`, `AC-FILE-004`).
pub fn download_url_to_cache<P>(
    raw_url: &str,
    cache_dir: &Path,
    unique_tag: &str,
    config: &DownloadConfig,
    decode_opts: &DecodeOptions,
    cancel_flag: &AtomicBool,
    mut on_progress: P,
) -> Result<DownloadedImage, NetworkError>
where
    P: FnMut(u64, Option<u64>),
{
    let url = validate_http_url(raw_url)?;
    if cancel_flag.load(Ordering::Acquire) {
        return Err(NetworkError::Cancelled);
    }

    fs::create_dir_all(cache_dir).map_err(|e| NetworkError::RequestFailed {
        detail: e.to_string(),
    })?;

    let pid = std::process::id();
    let part_path = cache_dir.join(format!("imgpui-{pid}-{unique_tag}.part"));

    let agent = build_ureq_agent(
        config.connect_timeout,
        config.read_poll_timeout,
        config.max_redirects,
    );

    let response = agent
        .get(&url)
        .header("User-Agent", &config.user_agent)
        .call()
        .map_err(map_ureq_error)?;

    let status = response.status().as_u16();
    if status >= 400 {
        return Err(NetworkError::HttpStatus { status });
    }

    let total_len = response
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok());

    if let Some(len) = total_len
        && len > config.max_bytes
    {
        return Err(NetworkError::PayloadTooLarge {
            limit_mib: (config.max_bytes / (1024 * 1024)).max(1),
        });
    }

    let download_result = (|| -> Result<(), NetworkError> {
        let mut file = File::create(&part_path).map_err(|e| NetworkError::RequestFailed {
            detail: e.to_string(),
        })?;
        let mut reader = response.into_body().into_reader();
        let mut buf = [0u8; 32 * 1024];
        let mut received: u64 = 0;
        let mut last_progress = Instant::now();

        on_progress(0, total_len);

        loop {
            if cancel_flag.load(Ordering::Acquire) {
                return Err(NetworkError::Cancelled);
            }
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    last_progress = Instant::now();
                    received = received.saturating_add(n as u64);
                    if received > config.max_bytes {
                        return Err(NetworkError::PayloadTooLarge {
                            limit_mib: (config.max_bytes / (1024 * 1024)).max(1),
                        });
                    }
                    file.write_all(&buf[..n])
                        .map_err(|e| NetworkError::RequestFailed {
                            detail: e.to_string(),
                        })?;
                    on_progress(received, total_len);
                }
                Err(ref e) if is_poll_timeout_or_intr(e) => {
                    if cancel_flag.load(Ordering::Acquire) {
                        return Err(NetworkError::Cancelled);
                    }
                    if last_progress.elapsed() >= config.idle_timeout {
                        return Err(NetworkError::RequestFailed {
                            detail: "download timed out without progress".into(),
                        });
                    }
                }
                Err(e) => {
                    if cancel_flag.load(Ordering::Acquire) {
                        return Err(NetworkError::Cancelled);
                    }
                    return Err(NetworkError::RequestFailed {
                        detail: e.to_string(),
                    });
                }
            }
        }

        file.sync_all().map_err(|e| NetworkError::RequestFailed {
            detail: e.to_string(),
        })?;
        Ok(())
    })();

    if let Err(err) = download_result {
        let _ = fs::remove_file(&part_path);
        return Err(err);
    }

    if cancel_flag.load(Ordering::Acquire) {
        let _ = fs::remove_file(&part_path);
        return Err(NetworkError::Cancelled);
    }

    // Validate downloaded bytes and infer true extension before exposing as `TempUrl`.
    let decoded = match decode_path(
        &part_path,
        ImageSource::TempUrl {
            path: part_path.clone(),
            url: url.clone(),
        },
        decode_opts,
    ) {
        Ok(d) => d,
        Err(err) => {
            let _ = fs::remove_file(&part_path);
            return Err(NetworkError::RequestFailed {
                detail: err.to_string(),
            });
        }
    };

    let ext = extension_for_format_name(decoded.format_name);
    let final_path = cache_dir.join(format_url_temp_filename(pid, unique_tag, ext));
    if let Err(err) = fs::rename(&part_path, &final_path) {
        let _ = fs::remove_file(&part_path);
        return Err(NetworkError::RequestFailed {
            detail: err.to_string(),
        });
    }

    let mut final_decoded = decoded;
    final_decoded.source = ImageSource::TempUrl {
        path: final_path.clone(),
        url,
    };

    Ok(DownloadedImage {
        temp_path: final_path,
        decoded: final_decoded,
    })
}

fn is_poll_timeout_or_intr(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted
    ) || err
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<ureq::Error>())
        .is_some_and(|ue| matches!(ue, ureq::Error::Timeout(_)))
}

fn extension_for_format_name(format_name: &str) -> &'static str {
    match format_name {
        "PNG" | "APNG" => "png",
        "JPEG" => "jpg",
        "WebP" => "webp",
        "GIF" => "gif",
        "BMP" => "bmp",
        "ICO" => "ico",
        "TIFF" => "tiff",
        "TGA" => "tga",
        "PNM" => "ppm",
        "QOI" => "qoi",
        "HDR" => "hdr",
        "EXR" => "exr",
        "JXL" => "jxl",
        "SVG" => "svg",
        _ => "img",
    }
}

fn map_ureq_error(err: ureq::Error) -> NetworkError {
    match err {
        ureq::Error::Timeout(_) => NetworkError::RequestFailed {
            detail: "connection or read timed out".into(),
        },
        other => NetworkError::RequestFailed {
            detail: other.to_string(),
        },
    }
}

/// Extracts `(owner, repo)` from a GitHub repository URL (`REQ-NET-006`).
/// Returns `None` if empty or not a GitHub URL.
pub fn parse_github_repo_slug(repo_url: &str) -> Option<(String, String)> {
    let trimmed = repo_url.trim().trim_end_matches('/');
    let rest = trimmed
        .strip_prefix("https://github.com/")
        .or_else(|| trimmed.strip_prefix("http://github.com/"))?;
    let mut parts = rest.split('/');
    let owner = parts.next()?.trim();
    let repo = parts.next()?.trim().trim_end_matches(".git");
    if owner.is_empty() || repo.is_empty() || parts.next().is_some() {
        return None;
    }
    Some((owner.to_string(), repo.to_string()))
}

/// Returns `true` iff an automatic startup update check should run (`REQ-NET-007`).
pub fn should_run_startup_check(
    update_notifications_enabled: bool,
    last_check_utc: i64,
    now_utc: i64,
) -> bool {
    if !update_notifications_enabled {
        return false;
    }
    last_check_utc <= 0 || now_utc.saturating_sub(last_check_utc) >= STARTUP_CHECK_INTERVAL_SECS
}

/// Compares a GitHub release `tag_name` against `current_version` using SemVer (`REQ-NET-008`).
/// Ignores pre-release tags.
#[cfg(feature = "online-update-check")]
pub fn is_newer_release(tag_name: &str, current_version: &str) -> Option<bool> {
    let clean_tag = tag_name.trim().trim_start_matches(['v', 'V']);
    let latest = semver::Version::parse(clean_tag).ok()?;
    if !latest.pre.is_empty() {
        return Some(false);
    }
    let current = semver::Version::parse(current_version.trim()).ok()?;
    Some(latest > current)
}

#[cfg(feature = "online-update-check")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub tag_name: String,
    pub published_at: String,
    pub body: String,
    pub html_url: String,
}

#[cfg(feature = "online-update-check")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateStatus {
    Unavailable,
    UpToDate,
    UpdateAvailable(ReleaseInfo),
}

/// Queries the latest GitHub release (`REQ-NET-006..009`, `AC-FILE-005`).
#[cfg(feature = "online-update-check")]
pub fn check_latest_release(
    api_base_override: Option<&str>,
    repo_url: &str,
    current_version: &str,
) -> Result<UpdateStatus, NetworkError> {
    let endpoint = if let Some(base) = api_base_override {
        format!("{}/releases/latest", base.trim_end_matches('/'))
    } else {
        let Some((owner, repo)) = parse_github_repo_slug(repo_url) else {
            return Ok(UpdateStatus::Unavailable);
        };
        format!("https://api.github.com/repos/{owner}/{repo}/releases/latest")
    };

    let ua = user_agent_header(current_version, repo_url);
    let agent = build_ureq_agent(Duration::from_secs(10), Duration::from_secs(10), 3);
    let mut resp = agent
        .get(&endpoint)
        .header("User-Agent", &ua)
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(map_ureq_error)?;

    let status = resp.status().as_u16();
    if status == 403 || status == 429 {
        return Err(NetworkError::RateLimited { status });
    }
    if status >= 400 {
        return Err(NetworkError::HttpStatus { status });
    }

    let json: serde_json::Value =
        resp.body_mut()
            .read_json()
            .map_err(|e| NetworkError::RequestFailed {
                detail: e.to_string(),
            })?;

    let tag_name = json["tag_name"].as_str().unwrap_or("").to_string();
    if is_newer_release(&tag_name, current_version) == Some(true) {
        let html_url = json["html_url"].as_str().unwrap_or(repo_url).to_string();
        Ok(UpdateStatus::UpdateAvailable(ReleaseInfo {
            tag_name,
            published_at: json["published_at"].as_str().unwrap_or("").to_string(),
            body: json["body"].as_str().unwrap_or("").to_string(),
            html_url,
        }))
    } else {
        Ok(UpdateStatus::UpToDate)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::ImageContent;
    use image::codecs::gif::{GifEncoder, Repeat};
    use image::{Delay, Frame, Rgba, RgbaImage};
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::thread;
    use tempfile::TempDir;

    fn make_animated_gif_bytes() -> Vec<u8> {
        let mut buf = Vec::new();
        {
            let mut enc = GifEncoder::new(&mut buf);
            enc.set_repeat(Repeat::Infinite).unwrap();
            let f1 = Frame::from_parts(
                RgbaImage::from_pixel(2, 2, Rgba([255, 0, 0, 255])),
                0,
                0,
                Delay::from_numer_denom_ms(50, 1),
            );
            let f2 = Frame::from_parts(
                RgbaImage::from_pixel(2, 2, Rgba([0, 255, 0, 255])),
                0,
                0,
                Delay::from_numer_denom_ms(50, 1),
            );
            enc.encode_frames([f1, f2]).unwrap();
        }
        buf
    }

    #[test]
    fn validate_http_url_accepts_http_https_and_rejects_other_schemes() {
        assert!(validate_http_url("https://example.com/a.png").is_ok());
        assert!(validate_http_url("  http://localhost:8080/img.gif  ").is_ok());
        assert!(validate_http_url("ftp://example.com/a.png").is_err());
        assert!(validate_http_url("file:///etc/passwd").is_err());
        assert!(validate_http_url("https://").is_err());
        assert!(validate_http_url("not a url").is_err());
    }

    #[test]
    fn github_slug_and_user_agent_handle_empty_and_valid_repos() {
        assert_eq!(parse_github_repo_slug(""), None);
        assert_eq!(parse_github_repo_slug("https://gitlab.com/a/b"), None);
        assert_eq!(
            parse_github_repo_slug("https://github.com/user/imgpui.git"),
            Some(("user".into(), "imgpui".into()))
        );
        assert_eq!(
            user_agent_header("0.1.0", "https://github.com/user/imgpui"),
            "imgpui/0.1.0 (+https://github.com/user/imgpui)"
        );
        assert_eq!(user_agent_header("0.1.0", ""), "imgpui/0.1.0");
    }

    #[test]
    fn ac_file_004_open_url_animated_gif_redirect_404_and_stalled_cancel() {
        let gif = make_animated_gif_bytes();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let gif_for_srv = gif.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let gif_ref = gif_for_srv.clone();
                thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut req_line = String::new();
                    let _ = reader.read_line(&mut req_line);
                    let mut has_ua = false;
                    loop {
                        let mut h = String::new();
                        if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" || h == "\n" {
                            break;
                        }
                        if h.to_ascii_lowercase().starts_with("user-agent:")
                            && h.contains("imgpui/")
                        {
                            has_ua = true;
                        }
                    }

                    let mut out = stream;
                    if req_line.contains("/redir") {
                        let _ = out.write_all(
                            b"HTTP/1.1 302 Found\r\nLocation: /anim.bin\r\nContent-Length: 0\r\n\r\n",
                        );
                    } else if req_line.contains("/anim.bin") {
                        assert!(has_ua, "User-Agent header required");
                        let hdr = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
                            gif_ref.len()
                        );
                        let _ = out.write_all(hdr.as_bytes());
                        let _ = out.write_all(&gif_ref);
                    } else if req_line.contains("/404") {
                        let _ =
                            out.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
                    } else if req_line.contains("/badimg") {
                        let _ =
                            out.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nnot-image");
                    } else if req_line.contains("/stall") {
                        let _ = out
                            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100000\r\n\r\nGIF89a");
                        let _ = out.flush();
                        thread::sleep(Duration::from_secs(10));
                    }
                });
            }
        });

        let dir = TempDir::new().unwrap();
        let cfg = DownloadConfig {
            read_poll_timeout: Duration::from_millis(100),
            ..Default::default()
        };
        let cancel = AtomicBool::new(false);
        let mut progress_hits = 0usize;

        // 1. Redirect + format-preserving animated GIF.
        let ok = download_url_to_cache(
            &format!("http://{addr}/redir"),
            dir.path(),
            "t1",
            &cfg,
            &DecodeOptions::default(),
            &cancel,
            |_, _| progress_hits += 1,
        )
        .unwrap();
        assert!(progress_hits >= 1);
        assert_eq!(
            ok.temp_path.extension().and_then(|s| s.to_str()),
            Some("gif")
        );
        assert!(matches!(ok.decoded.content, ImageContent::Animated(_)));

        // 2. 404 & invalid-image clean up .part files.
        assert!(matches!(
            download_url_to_cache(
                &format!("http://{addr}/404"),
                dir.path(),
                "t2",
                &cfg,
                &DecodeOptions::default(),
                &cancel,
                |_, _| {},
            ),
            Err(NetworkError::HttpStatus { status: 404 })
        ));
        assert!(
            download_url_to_cache(
                &format!("http://{addr}/badimg"),
                dir.path(),
                "t3",
                &cfg,
                &DecodeOptions::default(),
                &cancel,
                |_, _| {},
            )
            .is_err()
        );
        assert!(!dir.path().join("imgpui-t3.part").exists());

        // 3. Stalled server aborts promptly (< 1s) when cancel_flag flips!
        let stall_cancel = Arc::new(AtomicBool::new(false));
        let sc = Arc::clone(&stall_cancel);
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(150));
            sc.store(true, Ordering::Release);
        });
        let started = Instant::now();
        let err = download_url_to_cache(
            &format!("http://{addr}/stall"),
            dir.path(),
            "t4",
            &cfg,
            &DecodeOptions::default(),
            &stall_cancel,
            |_, _| {},
        )
        .unwrap_err();
        assert!(matches!(err, NetworkError::Cancelled));
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(
            fs::read_dir(dir.path()).unwrap().flatten().all(|e| e
                .path()
                .extension()
                .and_then(|s| s.to_str())
                != Some("part"))
        );
    }

    #[test]
    fn startup_check_respects_opt_in_and_4h_throttle() {
        assert!(!should_run_startup_check(false, 0, 100_000));
        assert!(should_run_startup_check(true, 0, 100_000));
        assert!(!should_run_startup_check(
            true,
            100_000,
            100_000 + STARTUP_CHECK_INTERVAL_SECS - 1
        ));
        assert!(should_run_startup_check(
            true,
            100_000,
            100_000 + STARTUP_CHECK_INTERVAL_SECS
        ));
    }

    #[cfg(feature = "online-update-check")]
    #[test]
    fn ac_file_005_semver_and_mock_github_api_rate_limit_and_update() {
        assert_eq!(is_newer_release("v0.2.0", "0.1.9"), Some(true));
        assert_eq!(is_newer_release("1.0.0", "1.0.0"), Some(false));
        assert_eq!(is_newer_release("v0.2.0-rc.1", "0.1.0"), Some(false));
        assert_eq!(is_newer_release("not-semver", "0.1.0"), None);

        // Empty repo URL -> Unavailable with zero network calls.
        assert_eq!(
            check_latest_release(None, "", "0.1.0").unwrap(),
            UpdateStatus::Unavailable
        );

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        thread::spawn(move || {
            for (idx, stream) in listener.incoming().flatten().take(2).enumerate() {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0
                        || line == "\r\n"
                        || line == "\n"
                    {
                        break;
                    }
                }
                let mut out = stream;
                if idx == 0 {
                    let _ = out
                        .write_all(b"HTTP/1.1 429 Too Many Requests\r\nContent-Length: 0\r\n\r\n");
                } else {
                    let body = r#"{"tag_name":"v0.2.0","published_at":"2026-12-12T00:00:00Z","body":"Release notes","html_url":"https://github.com/u/r/releases/tag/v0.2.0"}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = out.write_all(resp.as_bytes());
                }
            }
        });

        let base = format!("http://{addr}");
        assert!(matches!(
            check_latest_release(Some(&base), "https://github.com/u/r", "0.1.0"),
            Err(NetworkError::RateLimited { status: 429 })
        ));
        let ok = check_latest_release(Some(&base), "https://github.com/u/r", "0.1.0").unwrap();
        assert!(matches!(ok, UpdateStatus::UpdateAvailable(info) if info.tag_name == "v0.2.0"));
    }
}
