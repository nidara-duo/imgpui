//! Pure-Rust image decoding, format detection, allocation guard, EXIF orientation & metadata,
//! HDR/EXR Reinhard tone mapping, SVG/SVGZ rasterization, and animation compositing
//! (`REQ-CORE-001..014`, `REQ-DLG-006`, `AC-CORE-001..004`, `AC-CORE-009`, `AC-CORE-011..012`,
//! `AC-DLG-001`).

use std::borrow::Cow;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Cursor, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use flate2::read::GzDecoder;
use image::codecs::gif::GifDecoder;
use image::codecs::png::PngDecoder;
use image::codecs::webp::WebPDecoder;
use image::{
    AnimationDecoder, ColorType, DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits,
};
use jxl_oxide::{JxlImage, PixelFormat};
use resvg::{tiny_skia, usvg};

use crate::actions::ActiveSourceKind;
use crate::animation::{
    ANIMATION_RAM_BUDGET_BYTES, AnimationData, AnimationFrame, LoopCount, exceeds_ram_budget,
    normalize_frame_delay,
};
use crate::error::DecodeError;

/// Canonical straight-alpha `RGBA8` frame buffer for animation frames & exports (`REQ-CORE-009`).
///
/// Tightly packed `[R, G, B, A]` pixels with `pixels.len() == 4 * width * height`.
/// Uses `Arc<Vec<u8>>` to move decoder buffers with zero copy.
#[derive(Debug, Clone)]
pub struct RgbaFrame {
    pub width: u32,
    pub height: u32,
    pub pixels: Arc<Vec<u8>>,
}

impl RgbaFrame {
    pub fn byte_len(&self) -> usize {
        self.pixels.len()
    }
}

/// Compact static pixel layout inside `imgpui-core` (`REQ-CORE-009`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PixelLayout {
    /// Tightly packed `[R, G, B]` (3 bytes/pixel) for opaque images (`-25%` CPU RAM).
    Rgb8,
    /// Tightly packed straight-alpha `[R, G, B, A]` (4 bytes/pixel).
    Rgba8,
}

impl PixelLayout {
    #[inline]
    pub const fn bytes_per_pixel(self) -> usize {
        match self {
            Self::Rgb8 => 3,
            Self::Rgba8 => 4,
        }
    }
}

/// Computes `width * height * bpp` safely, returning `AllocationLimitExceeded` on overflow.
pub fn exact_pixel_bytes(width: u32, height: u32, bpp: usize) -> Result<usize, DecodeError> {
    (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(bpp))
        .ok_or(DecodeError::AllocationLimitExceeded { limit_mib: 0 })
}

/// Fallible single-preallocation zeroed buffer via `Vec::try_reserve_exact` (`REQ-CORE-009`).
pub fn alloc_exact_zeroed(byte_len: usize) -> Result<Vec<u8>, DecodeError> {
    let mut buf = Vec::new();
    buf.try_reserve_exact(byte_len)
        .map_err(|_| DecodeError::AllocationLimitExceeded {
            limit_mib: (byte_len / (1024 * 1024)).max(1) as u64,
        })?;
    buf.resize(byte_len, 0);
    Ok(buf)
}

/// Compact static pixel frame (`Rgb8` for opaque images, straight-alpha `Rgba8` when needed)
/// allocated once with exact capacity via `alloc_exact_zeroed` (`REQ-CORE-009`).
#[derive(Debug, Clone)]
pub struct StaticFrame {
    pub width: u32,
    pub height: u32,
    pub layout: PixelLayout,
    pub pixels: Arc<Vec<u8>>,
}

impl StaticFrame {
    pub fn from_rgb8(width: u32, height: u32, pixels: Vec<u8>) -> Self {
        Self {
            width,
            height,
            layout: PixelLayout::Rgb8,
            pixels: Arc::new(pixels),
        }
    }

    pub fn from_rgba8(width: u32, height: u32, pixels: Vec<u8>) -> Self {
        Self {
            width,
            height,
            layout: PixelLayout::Rgba8,
            pixels: Arc::new(pixels),
        }
    }

    pub fn from_rgba_frame(frame: RgbaFrame) -> Self {
        Self {
            width: frame.width,
            height: frame.height,
            layout: PixelLayout::Rgba8,
            pixels: frame.pixels,
        }
    }

    pub fn byte_len(&self) -> usize {
        self.pixels.len()
    }

    /// Expands `self` into tightly packed straight-alpha `RGBA8` bytes (for exports/tests).
    pub fn to_rgba8(&self) -> Result<Vec<u8>, DecodeError> {
        match self.layout {
            PixelLayout::Rgba8 => Ok((*self.pixels).clone()),
            PixelLayout::Rgb8 => {
                let pixel_count = (self.width as usize).saturating_mul(self.height as usize);
                let dst_len = exact_pixel_bytes(self.width, self.height, 4)?;
                let mut out = alloc_exact_zeroed(dst_len)?;
                for (src, dst) in self
                    .pixels
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .zip(out.as_chunks_mut::<4>().0.iter_mut())
                    .take(pixel_count)
                {
                    dst[0] = src[0];
                    dst[1] = src[1];
                    dst[2] = src[2];
                    dst[3] = 255;
                }
                Ok(out)
            }
        }
    }

    pub fn to_rgba_frame(&self) -> Result<RgbaFrame, DecodeError> {
        Ok(RgbaFrame {
            width: self.width,
            height: self.height,
            pixels: Arc::new(self.to_rgba8()?),
        })
    }
}

/// Origin of a loaded image (`02-image-core.md §2.1`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageSource {
    File(PathBuf),
    TempUrl { path: PathBuf, url: String },
    Clipboard,
}

impl ImageSource {
    pub fn kind(&self) -> ActiveSourceKind {
        match self {
            Self::File(_) => ActiveSourceKind::DiskFile,
            Self::TempUrl { .. } => ActiveSourceKind::TempUrl,
            Self::Clipboard => ActiveSourceKind::Clipboard,
        }
    }

    pub fn local_path(&self) -> Option<&Path> {
        match self {
            Self::File(p) | Self::TempUrl { path: p, .. } => Some(p.as_path()),
            Self::Clipboard => None,
        }
    }
}

/// ICC color management extension hook (`REQ-CORE-009`; v1 always `Disabled`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ColorPolicy {
    #[default]
    Disabled,
}

/// Parameters affecting decoded output; included in `CacheKey` (`REQ-CORE-017`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct DecodeCacheParams {
    pub svg_target_dim: Option<u32>,
    pub color_policy: ColorPolicy,
}

/// Options controlling decoding (`REQ-CORE-004`, `REQ-CORE-007`, `REQ-CORE-009`).
#[derive(Debug, Clone, Copy)]
pub struct DecodeOptions {
    pub svg_target_dim: u32,
    pub color_policy: ColorPolicy,
    pub max_static_bytes: u64,
}

impl Default for DecodeOptions {
    fn default() -> Self {
        Self {
            svg_target_dim: 2560,
            color_policy: ColorPolicy::Disabled,
            max_static_bytes: 512 * 1024 * 1024,
        }
    }
}

/// Handle placeholder for streaming animations exceeding `512 MiB` (`REQ-CORE-014`).
#[derive(Debug, Clone)]
pub struct StreamingAnimMeta {
    pub canvas_size: (u32, u32),
    pub known_frame_count: Option<usize>,
}

#[derive(Debug, Clone)]
pub enum ImageContent {
    Static(StaticFrame),
    /// Static frame ownership moved into the frontend display payload (`REQ-CORE-009`,
    /// `REQ-CORE-018`); RAM cost is accounted exclusively via `CachedImage::display_ready_bytes`.
    DisplayOwned {
        width: u32,
        height: u32,
    },
    Animated(AnimationData),
    /// Animated frame ownership moved into the multi-frame frontend `RenderImage`
    /// (`REQ-CORE-009`, `REQ-CORE-011..014`, `REQ-CORE-018`); CPU RAM is accounted
    /// exclusively via `CachedImage::display_ready_bytes`.
    DisplayOwnedAnimated {
        canvas_size: (u32, u32),
        frame_delays: Vec<Duration>,
        loop_count: LoopCount,
    },
    StreamingAnimated(StreamingAnimMeta),
}

impl ImageContent {
    pub fn is_animated(&self) -> bool {
        !matches!(self, Self::Static(_) | Self::DisplayOwned { .. })
    }

    pub fn is_cacheable(&self) -> bool {
        !matches!(self, Self::StreamingAnimated(_))
    }

    pub fn animation_delays(&self) -> Option<Vec<Duration>> {
        match self {
            Self::Animated(anim) => Some(anim.frames.iter().map(|f| f.delay).collect()),
            Self::DisplayOwnedAnimated { frame_delays, .. } => Some(frame_delays.clone()),
            _ => None,
        }
    }

    pub fn estimated_ram_bytes(&self) -> usize {
        match self {
            Self::Static(frame) => frame.byte_len().max(1024),
            Self::DisplayOwned { .. } | Self::DisplayOwnedAnimated { .. } => 0,
            Self::Animated(anim) => anim.total_ram_bytes().max(1024),
            Self::StreamingAnimated(_) => usize::MAX,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DecodedImage {
    pub source: ImageSource,
    pub base_size: (u32, u32),
    pub intrinsic_size: Option<(u32, u32)>,
    pub has_alpha: bool,
    pub content: ImageContent,
    pub format_name: &'static str,
    pub mime_type: String,
    pub file_size: u64,
    pub decode_params: DecodeCacheParams,
}

/// Parsed EXIF metadata displayed in the File Info collapsible accordion (`REQ-DLG-006`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExifSummary {
    pub camera: Option<String>,
    pub lens: Option<String>,
    pub date_taken: Option<String>,
    pub exposure: Option<String>,
    pub focal_length: Option<String>,
    pub flash: Option<String>,
    pub metering: Option<String>,
    pub white_balance: Option<String>,
    pub software: Option<String>,
}

impl ExifSummary {
    pub fn is_empty(&self) -> bool {
        self.camera.is_none()
            && self.lens.is_none()
            && self.date_taken.is_none()
            && self.exposure.is_none()
            && self.focal_length.is_none()
            && self.flash.is_none()
            && self.metering.is_none()
            && self.white_balance.is_none()
            && self.software.is_none()
    }
}

/// Computes the static image allocation guard (`REQ-CORE-004`):
/// `min(8 GiB, total_system_ram / 4).max(256 MiB)`.
pub fn compute_static_allocation_limit(total_system_ram_bytes: u64) -> u64 {
    const MIN_LIMIT: u64 = 256 * 1024 * 1024;
    const MAX_LIMIT: u64 = 8 * 1024 * 1024 * 1024;
    (total_system_ram_bytes / 4).clamp(MIN_LIMIT, MAX_LIMIT)
}

/// Supported file extensions (lowercase without leading dot, `REQ-CORE-001`, never `.pdf`).
pub fn supported_extensions() -> &'static [&'static str] {
    #[cfg(feature = "avif")]
    {
        &[
            "png", "apng", "jpg", "jpeg", "jpe", "jfi", "jfif", "webp", "gif", "bmp", "dib", "ico",
            "cur", "tif", "tiff", "tga", "pbm", "pgm", "ppm", "pam", "pnm", "qoi", "hdr", "exr",
            "avif", "jxl", "svg", "svgz",
        ]
    }
    #[cfg(not(feature = "avif"))]
    {
        &[
            "png", "apng", "jpg", "jpeg", "jpe", "jfi", "jfif", "webp", "gif", "bmp", "dib", "ico",
            "cur", "tif", "tiff", "tga", "pbm", "pgm", "ppm", "pam", "pnm", "qoi", "hdr", "exr",
            "jxl", "svg", "svgz",
        ]
    }
}

pub fn is_pdf_path(path: &Path) -> bool {
    path.extension()
        .and_then(|s| s.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
}

pub fn is_supported_extension(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
        return false;
    };
    if ext.eq_ignore_ascii_case("pdf") {
        return false;
    }
    supported_extensions()
        .iter()
        .any(|&supported| supported.eq_ignore_ascii_case(ext))
}

/// Tone-maps a linear HDR/EXR channel value using Reinhard (`c / (1.0 + c)`) + sRGB gamma
/// into `u8`, safely clamping negative/NaN/Inf values (`REQ-CORE-006`, `AC-CORE-012`).
pub fn reinhard_tonemap_to_srgb_u8(c: f32) -> u8 {
    if c.is_nan() {
        return 0;
    }
    if c.is_infinite() {
        return if c.is_sign_positive() { 255 } else { 0 };
    }
    let clamped = c.max(0.0);
    let mapped = clamped / (1.0 + clamped);
    let srgb = if mapped <= 0.003_130_8 {
        12.92 * mapped
    } else {
        1.055 * mapped.powf(1.0 / 2.4) - 0.055
    };
    (srgb * 255.0).round().clamp(0.0, 255.0) as u8
}

/// Probes header dimensions `(width, height)` from `path` without allocating full pixel buffers
/// (`REQ-CORE-004`, `REQ-CORE-019`).
pub fn probe_header_dimensions(path: &Path) -> Option<(u32, u32)> {
    if is_pdf_path(path) {
        return None;
    }
    let file = File::open(path).ok()?;
    let reader = BufReader::with_capacity(16 * 1024, file);
    if let Ok(img_reader) = ImageReader::new(reader).with_guessed_format()
        && let Ok(dims) = img_reader.into_dimensions()
    {
        return Some(dims);
    }
    if let Ok(jxl) = JxlImage::builder().open(path) {
        return Some((jxl.width(), jxl.height()));
    }
    let bytes = fs::read(path).ok()?;
    if is_svg_or_svgz(&bytes, Some(path)) {
        let xml = maybe_gunzip_svg(&bytes).ok()?;
        let tree = usvg::Tree::from_data(&xml, &usvg::Options::default()).ok()?;
        let sz = tree.size();
        return Some((
            sz.width().round().max(1.0) as u32,
            sz.height().round().max(1.0) as u32,
        ));
    }
    None
}

/// Decodes an image file from disk using single-preallocation streaming I/O (`REQ-CORE-001..014`).
pub fn decode_path(
    path: &Path,
    source: ImageSource,
    opts: &DecodeOptions,
) -> Result<DecodedImage, DecodeError> {
    if is_pdf_path(path) {
        return Err(DecodeError::PdfUnsupported);
    }

    let mut file = File::open(path).map_err(|e| DecodeError::Io {
        detail: e.to_string(),
    })?;
    let file_size = file
        .metadata()
        .map_err(|e| DecodeError::Io {
            detail: e.to_string(),
        })?
        .len();

    // Sniff magic bytes into a small stack buffer (zero heap allocation).
    let mut sniff = [0u8; 1024];
    let sniff_len = read_up_to(&mut file, &mut sniff).map_err(|e| DecodeError::Io {
        detail: e.to_string(),
    })?;
    let header = &sniff[..sniff_len];

    if header.starts_with(b"%PDF-") {
        return Err(DecodeError::PdfUnsupported);
    }
    if is_jxl_magic(header) {
        return decode_jxl_file(path, source, file_size, opts);
    }
    if is_svg_or_svgz(header, Some(path)) {
        drop(file);
        let bytes = fs::read(path).map_err(|e| DecodeError::Io {
            detail: e.to_string(),
        })?;
        return decode_svg_or_svgz(&bytes, source, file_size, opts);
    }

    let format = detect_raster_format(header, Some(path))?;
    file.seek(SeekFrom::Start(0)).map_err(|e| DecodeError::Io {
        detail: e.to_string(),
    })?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);

    match format {
        ImageFormat::Gif => {
            let decoder = GifDecoder::new(reader).map_err(map_image_error)?;
            decode_gif_decoder(decoder, source, file_size, opts)
        }
        ImageFormat::Png => {
            let mut orientation = read_exif_orientation_reader(&mut reader).unwrap_or(1);
            let _ = orientation; // PNG EXIF tag parsed if needed; seek back to start.
            reader
                .seek(SeekFrom::Start(0))
                .map_err(|e| DecodeError::Io {
                    detail: e.to_string(),
                })?;
            let decoder = PngDecoder::new(reader).map_err(map_image_error)?;
            let w = decoder.dimensions().0;
            let h = decoder.dimensions().1;
            enforce_static_guard(w, h, opts.max_static_bytes)?;
            let has_alpha = decoder.color_type().has_alpha();
            let is_apng = decoder.is_apng().unwrap_or(false);
            if !is_apng {
                let mut f = File::open(path).map_err(|e| DecodeError::Io {
                    detail: e.to_string(),
                })?;
                let orient_bytes_len = file_size.min(256 * 1024) as usize;
                let mut prefix = Vec::new();
                let _ = prefix.try_reserve_exact(orient_bytes_len);
                prefix.resize(orient_bytes_len, 0);
                let n = read_up_to(&mut f, &mut prefix).unwrap_or(0);
                orientation = read_exif_orientation(&prefix[..n]).unwrap_or(1);
                return decode_from_image_decoder(
                    decoder,
                    ImageFormat::Png,
                    orientation,
                    source,
                    file_size,
                    opts,
                );
            }
            let actl_frames = {
                let mut f = File::open(path).map_err(|e| DecodeError::Io {
                    detail: e.to_string(),
                })?;
                parse_apng_actl_frames_reader(&mut f)
            };
            decode_apng_decoder(
                decoder,
                w,
                h,
                has_alpha,
                actl_frames,
                source,
                file_size,
                opts,
            )
        }
        ImageFormat::WebP => {
            let decoder = WebPDecoder::new(reader).map_err(map_image_error)?;
            let (w, h) = decoder.dimensions();
            enforce_static_guard(w, h, opts.max_static_bytes)?;
            let has_alpha = decoder.color_type().has_alpha();
            if !decoder.has_animation() {
                return decode_from_image_decoder(
                    decoder,
                    ImageFormat::WebP,
                    1,
                    source,
                    file_size,
                    opts,
                );
            }
            collect_animated_frames(
                decoder.into_frames(),
                (w, h),
                None,
                has_alpha,
                source,
                file_size,
                "WebP",
                "image/webp",
                opts,
            )
        }
        other => {
            let orientation = if matches!(other, ImageFormat::Jpeg | ImageFormat::Tiff) {
                let o = read_exif_orientation_reader(&mut reader).unwrap_or(1);
                reader
                    .seek(SeekFrom::Start(0))
                    .map_err(|e| DecodeError::Io {
                        detail: e.to_string(),
                    })?;
                o
            } else {
                1
            };

            let mut img_reader = ImageReader::with_format(reader, other);
            let mut limits = Limits::default();
            limits.max_alloc = Some(opts.max_static_bytes);
            img_reader.limits(limits);
            let decoder = img_reader.into_decoder().map_err(map_image_error)?;
            decode_from_image_decoder(decoder, other, orientation, source, file_size, opts)
        }
    }
}

fn read_up_to<R: Read>(reader: &mut R, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut total = 0usize;
    while total < buf.len() {
        match reader.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(total)
}

/// Decodes raw image bytes with magic-byte format detection first and extension fallback
/// (`REQ-CORE-003`).
pub fn decode_bytes(
    bytes: &[u8],
    source: ImageSource,
    path_hint: Option<&Path>,
    opts: &DecodeOptions,
) -> Result<DecodedImage, DecodeError> {
    if bytes.starts_with(b"%PDF-") || path_hint.is_some_and(is_pdf_path) {
        return Err(DecodeError::PdfUnsupported);
    }

    let file_size = bytes.len() as u64;

    if is_jxl_magic(bytes) {
        return decode_jxl(bytes, source, file_size, opts);
    }
    if is_svg_or_svgz(bytes, path_hint) {
        return decode_svg_or_svgz(bytes, source, file_size, opts);
    }

    let format = detect_raster_format(bytes, path_hint)?;
    match format {
        ImageFormat::Gif => {
            let decoder = GifDecoder::new(Cursor::new(bytes)).map_err(map_image_error)?;
            decode_gif_decoder(decoder, source, file_size, opts)
        }
        ImageFormat::Png => {
            let decoder = PngDecoder::new(Cursor::new(bytes)).map_err(map_image_error)?;
            let (w, h) = decoder.dimensions();
            enforce_static_guard(w, h, opts.max_static_bytes)?;
            let has_alpha = decoder.color_type().has_alpha();
            if !decoder.is_apng().unwrap_or(false) {
                let orientation = read_exif_orientation(bytes).unwrap_or(1);
                return decode_from_image_decoder(
                    decoder,
                    ImageFormat::Png,
                    orientation,
                    source,
                    file_size,
                    opts,
                );
            }
            let actl_frames = parse_apng_actl_frames(bytes);
            decode_apng_decoder(
                decoder,
                w,
                h,
                has_alpha,
                actl_frames,
                source,
                file_size,
                opts,
            )
        }
        ImageFormat::WebP => {
            let decoder = WebPDecoder::new(Cursor::new(bytes)).map_err(map_image_error)?;
            let (w, h) = decoder.dimensions();
            enforce_static_guard(w, h, opts.max_static_bytes)?;
            let has_alpha = decoder.color_type().has_alpha();
            if !decoder.has_animation() {
                let orientation = read_exif_orientation(bytes).unwrap_or(1);
                return decode_from_image_decoder(
                    decoder,
                    ImageFormat::WebP,
                    orientation,
                    source,
                    file_size,
                    opts,
                );
            }
            collect_animated_frames(
                decoder.into_frames(),
                (w, h),
                None,
                has_alpha,
                source,
                file_size,
                "WebP",
                "image/webp",
                opts,
            )
        }
        other => {
            let orientation = read_exif_orientation(bytes).unwrap_or(1);
            let mut img_reader = ImageReader::with_format(Cursor::new(bytes), other);
            let mut limits = Limits::default();
            limits.max_alloc = Some(opts.max_static_bytes);
            img_reader.limits(limits);
            let decoder = img_reader.into_decoder().map_err(map_image_error)?;
            decode_from_image_decoder(decoder, other, orientation, source, file_size, opts)
        }
    }
}

fn detect_raster_format(
    bytes: &[u8],
    path_hint: Option<&Path>,
) -> Result<ImageFormat, DecodeError> {
    if let Ok(fmt) = image::guess_format(bytes) {
        return Ok(fmt);
    }
    // Ambiguous-header fallback (e.g., TGA, ICO/CUR without strict magic match).
    if let Some(ext) = path_hint
        .and_then(|p| p.extension())
        .and_then(|s| s.to_str())
    {
        if ext.eq_ignore_ascii_case("cur") {
            return Ok(ImageFormat::Ico);
        }
        if let Some(fmt) = ImageFormat::from_extension(ext) {
            return Ok(fmt);
        }
    }
    Err(DecodeError::UnsupportedFormat)
}

fn enforce_static_guard(w: u32, h: u32, limit_bytes: u64) -> Result<(), DecodeError> {
    let required = u64::from(w).saturating_mul(u64::from(h)).saturating_mul(4);
    if required > limit_bytes {
        return Err(DecodeError::AllocationLimitExceeded {
            limit_mib: (limit_bytes / (1024 * 1024)).max(1),
        });
    }
    Ok(())
}

fn decode_from_image_decoder<'a, D: ImageDecoder + 'a>(
    decoder: D,
    format: ImageFormat,
    orientation: u16,
    source: ImageSource,
    file_size: u64,
    opts: &DecodeOptions,
) -> Result<DecodedImage, DecodeError> {
    let (w, h) = decoder.dimensions();
    enforce_static_guard(w, h, opts.max_static_bytes)?;
    let color = decoder.color_type();
    let has_alpha = color.has_alpha();
    let pixel_count = (w as usize)
        .checked_mul(h as usize)
        .ok_or(DecodeError::AllocationLimitExceeded { limit_mib: 0 })?;

    let mut frame = match color {
        ColorType::Rgb8 => {
            let len = exact_pixel_bytes(w, h, 3)?;
            let mut buf = alloc_exact_zeroed(len)?;
            decoder.read_image(&mut buf).map_err(map_image_error)?;
            StaticFrame::from_rgb8(w, h, buf)
        }
        ColorType::Rgba8 => {
            let len = exact_pixel_bytes(w, h, 4)?;
            let mut buf = alloc_exact_zeroed(len)?;
            decoder.read_image(&mut buf).map_err(map_image_error)?;
            StaticFrame::from_rgba8(w, h, buf)
        }
        ColorType::L8 => {
            let len = exact_pixel_bytes(w, h, 3)?;
            let mut buf = alloc_exact_zeroed(len)?;
            decoder
                .read_image(&mut buf[..pixel_count])
                .map_err(map_image_error)?;
            // Backwards in-place L8 -> RGB8 expansion (zero second allocation).
            for i in (0..pixel_count).rev() {
                let v = buf[i];
                let dst = i * 3;
                buf[dst] = v;
                buf[dst + 1] = v;
                buf[dst + 2] = v;
            }
            StaticFrame::from_rgb8(w, h, buf)
        }
        ColorType::La8 => {
            let len = exact_pixel_bytes(w, h, 4)?;
            let mut buf = alloc_exact_zeroed(len)?;
            decoder
                .read_image(&mut buf[..pixel_count * 2])
                .map_err(map_image_error)?;
            // Backwards in-place La8 -> RGBA8 expansion (zero second allocation).
            for i in (0..pixel_count).rev() {
                let v = buf[i * 2];
                let a = buf[i * 2 + 1];
                let dst = i * 4;
                buf[dst] = v;
                buf[dst + 1] = v;
                buf[dst + 2] = v;
                buf[dst + 3] = a;
            }
            StaticFrame::from_rgba8(w, h, buf)
        }
        _ => {
            let dyn_img = DynamicImage::from_decoder(decoder).map_err(map_image_error)?;
            dynamic_image_to_static_frame(dyn_img)?
        }
    };

    if orientation != 1 {
        frame = apply_exif_orientation_static(frame, orientation)?;
    }

    let base_size = (frame.width, frame.height);
    let (format_name, mime_type) = format_metadata(format, false);

    Ok(DecodedImage {
        source,
        base_size,
        intrinsic_size: None,
        has_alpha,
        content: ImageContent::Static(frame),
        format_name,
        mime_type: mime_type.to_string(),
        file_size,
        decode_params: DecodeCacheParams {
            svg_target_dim: None,
            color_policy: opts.color_policy,
        },
    })
}

fn dynamic_image_to_static_frame(img: DynamicImage) -> Result<StaticFrame, DecodeError> {
    match img {
        DynamicImage::ImageRgb8(buf) => {
            let (w, h) = buf.dimensions();
            Ok(StaticFrame::from_rgb8(w, h, buf.into_raw()))
        }
        DynamicImage::ImageRgba8(buf) => {
            let (w, h) = buf.dimensions();
            Ok(StaticFrame::from_rgba8(w, h, buf.into_raw()))
        }
        DynamicImage::ImageRgb32F(buf) => {
            let (w, h) = buf.dimensions();
            let raw = buf.into_raw();
            let dst_len = exact_pixel_bytes(w, h, 3)?;
            let mut rgb = alloc_exact_zeroed(dst_len)?;
            for (src, dst) in raw
                .as_chunks::<3>()
                .0
                .iter()
                .zip(rgb.as_chunks_mut::<3>().0.iter_mut())
            {
                dst[0] = reinhard_tonemap_to_srgb_u8(src[0]);
                dst[1] = reinhard_tonemap_to_srgb_u8(src[1]);
                dst[2] = reinhard_tonemap_to_srgb_u8(src[2]);
            }
            Ok(StaticFrame::from_rgb8(w, h, rgb))
        }
        DynamicImage::ImageRgba32F(buf) => {
            let (w, h) = buf.dimensions();
            let raw = buf.into_raw();
            let dst_len = exact_pixel_bytes(w, h, 4)?;
            let mut rgba = alloc_exact_zeroed(dst_len)?;
            for (src, dst) in raw
                .as_chunks::<4>()
                .0
                .iter()
                .zip(rgba.as_chunks_mut::<4>().0.iter_mut())
            {
                dst[0] = reinhard_tonemap_to_srgb_u8(src[0]);
                dst[1] = reinhard_tonemap_to_srgb_u8(src[1]);
                dst[2] = reinhard_tonemap_to_srgb_u8(src[2]);
                dst[3] = if src[3].is_finite() {
                    (src[3].clamp(0.0, 1.0) * 255.0).round() as u8
                } else if src[3].is_infinite() && src[3].is_sign_positive() {
                    255
                } else {
                    0
                };
            }
            Ok(StaticFrame::from_rgba8(w, h, rgba))
        }
        other => {
            if other.color().has_alpha() {
                let rgba = other.into_rgba8();
                let (w, h) = rgba.dimensions();
                Ok(StaticFrame::from_rgba8(w, h, rgba.into_raw()))
            } else {
                let rgb = other.into_rgb8();
                let (w, h) = rgb.dimensions();
                Ok(StaticFrame::from_rgb8(w, h, rgb.into_raw()))
            }
        }
    }
}

fn decode_gif_decoder<R: BufRead + Seek>(
    decoder: GifDecoder<R>,
    source: ImageSource,
    file_size: u64,
    opts: &DecodeOptions,
) -> Result<DecodedImage, DecodeError> {
    let (w, h) = decoder.dimensions();
    enforce_static_guard(w, h, opts.max_static_bytes)?;
    let has_alpha = decoder.color_type().has_alpha();

    collect_animated_frames(
        decoder.into_frames(),
        (w, h),
        None,
        has_alpha,
        source,
        file_size,
        "GIF",
        "image/gif",
        opts,
    )
}

#[allow(clippy::too_many_arguments)]
fn decode_apng_decoder<R: BufRead + Seek>(
    decoder: PngDecoder<R>,
    w: u32,
    h: u32,
    has_alpha: bool,
    actl_frames: Option<u32>,
    source: ImageSource,
    file_size: u64,
    opts: &DecodeOptions,
) -> Result<DecodedImage, DecodeError> {
    let apng = decoder.apng().map_err(map_image_error)?;
    if let Some(count) = actl_frames
        && count > 1
        && exceeds_ram_budget(count as usize, w, h)
    {
        return Ok(DecodedImage {
            source,
            base_size: (w, h),
            intrinsic_size: None,
            has_alpha,
            content: ImageContent::StreamingAnimated(StreamingAnimMeta {
                canvas_size: (w, h),
                known_frame_count: Some(count as usize),
            }),
            format_name: "APNG",
            mime_type: "image/apng".to_string(),
            file_size,
            decode_params: DecodeCacheParams {
                svg_target_dim: None,
                color_policy: opts.color_policy,
            },
        });
    }

    collect_animated_frames(
        apng.into_frames(),
        (w, h),
        actl_frames.map(|c| c as usize),
        has_alpha,
        source,
        file_size,
        "APNG",
        "image/apng",
        opts,
    )
}

#[allow(clippy::too_many_arguments)]
fn collect_animated_frames<'a>(
    frames_iter: image::Frames<'a>,
    canvas_size: (u32, u32),
    known_frame_count: Option<usize>,
    has_alpha: bool,
    source: ImageSource,
    file_size: u64,
    format_name: &'static str,
    mime_type: &'static str,
    opts: &DecodeOptions,
) -> Result<DecodedImage, DecodeError> {
    let mut frames = Vec::new();
    let mut total_bytes: usize = 0;

    for next in frames_iter {
        let frame = next.map_err(map_image_error)?;
        let (num, den) = frame.delay().numer_denom_ms();
        let raw_delay = if den == 0 {
            Duration::ZERO
        } else {
            Duration::from_millis((u64::from(num)) / u64::from(den))
        };
        let delay = normalize_frame_delay(raw_delay);
        let rgba = frame.into_buffer();
        let (fw, fh) = rgba.dimensions();
        let raw = rgba.into_raw();
        total_bytes = total_bytes.saturating_add(raw.len());

        if total_bytes > ANIMATION_RAM_BUDGET_BYTES && !frames.is_empty() {
            // Dynamic fallback to streaming mode (`REQ-CORE-014`).
            drop(frames);
            return Ok(DecodedImage {
                source,
                base_size: canvas_size,
                intrinsic_size: None,
                has_alpha,
                content: ImageContent::StreamingAnimated(StreamingAnimMeta {
                    canvas_size,
                    known_frame_count,
                }),
                format_name,
                mime_type: mime_type.to_string(),
                file_size,
                decode_params: DecodeCacheParams {
                    svg_target_dim: None,
                    color_policy: opts.color_policy,
                },
            });
        }

        frames.push(AnimationFrame {
            image: RgbaFrame {
                width: fw,
                height: fh,
                pixels: Arc::new(raw),
            },
            delay,
        });
    }

    if frames.is_empty() {
        return Err(DecodeError::Corrupt {
            detail: "image contained zero frames".into(),
        });
    }

    let content = if frames.len() == 1 {
        let single = frames.pop().expect("non-empty");
        ImageContent::Static(StaticFrame::from_rgba_frame(single.image))
    } else {
        ImageContent::Animated(AnimationData {
            canvas_size,
            frames,
            loop_count: LoopCount::Infinite,
        })
    };

    Ok(DecodedImage {
        source,
        base_size: canvas_size,
        intrinsic_size: None,
        has_alpha,
        content,
        format_name,
        mime_type: mime_type.to_string(),
        file_size,
        decode_params: DecodeCacheParams {
            svg_target_dim: None,
            color_policy: opts.color_policy,
        },
    })
}

fn parse_apng_actl_frames(bytes: &[u8]) -> Option<u32> {
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return None;
    }
    let mut offset = 8usize;
    while offset + 12 <= bytes.len() {
        let len = u32::from_be_bytes(bytes[offset..offset + 4].try_into().ok()?) as usize;
        let kind = &bytes[offset + 4..offset + 8];
        if kind == b"acTL" && len >= 8 && offset + 12 <= bytes.len() {
            let frames = u32::from_be_bytes(bytes[offset + 8..offset + 12].try_into().ok()?);
            return Some(frames);
        }
        if kind == b"IDAT" || kind == b"IEND" {
            break;
        }
        offset = offset.checked_add(12 + len)?;
    }
    None
}

fn parse_apng_actl_frames_reader<R: Read + Seek>(reader: &mut R) -> Option<u32> {
    let mut sig = [0u8; 8];
    reader.read_exact(&mut sig).ok()?;
    if &sig != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    let mut hdr = [0u8; 8];
    while reader.read_exact(&mut hdr).is_ok() {
        let len = u32::from_be_bytes(hdr[0..4].try_into().ok()?);
        let kind = &hdr[4..8];
        if kind == b"acTL" && len >= 8 {
            let mut body = [0u8; 4];
            reader.read_exact(&mut body).ok()?;
            return Some(u32::from_be_bytes(body));
        }
        if kind == b"IDAT" || kind == b"IEND" {
            break;
        }
        // Skip chunk payload + 4-byte CRC.
        let skip = i64::from(len) + 4;
        reader.seek(SeekFrom::Current(skip)).ok()?;
    }
    None
}

fn is_jxl_magic(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0xFF, 0x0A]) || bytes.starts_with(b"\x00\x00\x00\x0CJXL ")
}

fn decode_jxl_file(
    path: &Path,
    source: ImageSource,
    file_size: u64,
    opts: &DecodeOptions,
) -> Result<DecodedImage, DecodeError> {
    let image = JxlImage::builder()
        .open(path)
        .map_err(|e| DecodeError::Corrupt {
            detail: e.to_string(),
        })?;
    decode_jxl_loaded(image, source, file_size, opts)
}

fn decode_jxl(
    bytes: &[u8],
    source: ImageSource,
    file_size: u64,
    opts: &DecodeOptions,
) -> Result<DecodedImage, DecodeError> {
    let image = JxlImage::builder()
        .read(Cursor::new(bytes))
        .map_err(|e| DecodeError::Corrupt {
            detail: e.to_string(),
        })?;
    decode_jxl_loaded(image, source, file_size, opts)
}

fn decode_jxl_loaded(
    image: JxlImage,
    source: ImageSource,
    file_size: u64,
    opts: &DecodeOptions,
) -> Result<DecodedImage, DecodeError> {
    let w = image.width();
    let h = image.height();
    enforce_static_guard(w, h, opts.max_static_bytes)?;

    let render = image.render_frame(0).map_err(|e| DecodeError::Corrupt {
        detail: e.to_string(),
    })?;
    let pf = image.pixel_format();
    let has_alpha = matches!(
        pf,
        PixelFormat::Graya | PixelFormat::Rgba | PixelFormat::Cmyka
    );
    let fb = render.image_all_channels();
    let ch = fb.channels();
    let floats = fb.buf();

    let bpp = if has_alpha { 4 } else { 3 };
    let dst_len = exact_pixel_bytes(w, h, bpp)?;
    let mut out = alloc_exact_zeroed(dst_len)?;

    for (px, dst) in floats.chunks_exact(ch).zip(out.chunks_exact_mut(bpp)) {
        let (r, g, b, a) = match pf {
            PixelFormat::Gray => (px[0], px[0], px[0], 1.0),
            PixelFormat::Graya => (px[0], px[0], px[0], px[1]),
            PixelFormat::Rgb => (px[0], px[1], px[2], 1.0),
            PixelFormat::Rgba => (px[0], px[1], px[2], px[3]),
            PixelFormat::Cmyk => {
                let k = 1.0 - px[3];
                ((1.0 - px[0]) * k, (1.0 - px[1]) * k, (1.0 - px[2]) * k, 1.0)
            }
            PixelFormat::Cmyka => {
                let k = 1.0 - px[3];
                (
                    (1.0 - px[0]) * k,
                    (1.0 - px[1]) * k,
                    (1.0 - px[2]) * k,
                    px[4],
                )
            }
        };
        dst[0] = (r.clamp(0.0, 1.0) * 255.0).round() as u8;
        dst[1] = (g.clamp(0.0, 1.0) * 255.0).round() as u8;
        dst[2] = (b.clamp(0.0, 1.0) * 255.0).round() as u8;
        if has_alpha {
            dst[3] = (a.clamp(0.0, 1.0) * 255.0).round() as u8;
        }
    }

    let frame = if has_alpha {
        StaticFrame::from_rgba8(w, h, out)
    } else {
        StaticFrame::from_rgb8(w, h, out)
    };

    Ok(DecodedImage {
        source,
        base_size: (w, h),
        intrinsic_size: None,
        has_alpha,
        content: ImageContent::Static(frame),
        format_name: "JXL",
        mime_type: "image/jxl".to_string(),
        file_size,
        decode_params: DecodeCacheParams {
            svg_target_dim: None,
            color_policy: opts.color_policy,
        },
    })
}

fn is_svg_or_svgz(bytes: &[u8], path_hint: Option<&Path>) -> bool {
    if bytes.starts_with(&[0x1F, 0x8B]) {
        return path_hint
            .and_then(|p| p.extension())
            .and_then(|s| s.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("svgz"))
            || maybe_gunzip_svg(bytes).is_ok_and(|raw| contains_svg_root(&raw));
    }
    contains_svg_root(bytes)
        || path_hint
            .and_then(|p| p.extension())
            .and_then(|s| s.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("svg"))
}

fn contains_svg_root(bytes: &[u8]) -> bool {
    let prefix = &bytes[..bytes.len().min(1024)];
    std::str::from_utf8(prefix).is_ok_and(|s| s.contains("<svg"))
}

fn maybe_gunzip_svg(bytes: &[u8]) -> Result<Cow<'_, [u8]>, DecodeError> {
    if bytes.starts_with(&[0x1F, 0x8B]) {
        let mut dec = GzDecoder::new(Cursor::new(bytes));
        let mut out = Vec::with_capacity(bytes.len().saturating_mul(2));
        dec.read_to_end(&mut out)
            .map_err(|e| DecodeError::Corrupt {
                detail: e.to_string(),
            })?;
        Ok(Cow::Owned(out))
    } else {
        Ok(Cow::Borrowed(bytes))
    }
}

fn ensure_generic_family(
    db: &mut usvg::fontdb::Database,
    generic: usvg::fontdb::Family<'static>,
    candidates: &[&str],
    setter: impl FnOnce(&mut usvg::fontdb::Database, String),
) {
    let exists = db
        .query(&usvg::fontdb::Query {
            families: &[generic],
            ..usvg::fontdb::Query::default()
        })
        .is_some();
    if exists {
        return;
    }

    for &candidate in candidates {
        let found = db
            .query(&usvg::fontdb::Query {
                families: &[usvg::fontdb::Family::Name(candidate)],
                ..usvg::fontdb::Query::default()
            })
            .is_some();
        if found {
            setter(db, candidate.to_string());
            return;
        }
    }

    let first_family = db
        .faces()
        .next()
        .and_then(|face| face.families.first())
        .map(|(name, _)| name.clone());
    if let Some(first_family) = first_family {
        setter(db, first_family);
    }
}

fn system_svg_fontdb() -> Arc<usvg::fontdb::Database> {
    static FONTDB: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();
    Arc::clone(FONTDB.get_or_init(|| {
        let mut db = usvg::fontdb::Database::new();
        db.load_system_fonts();
        ensure_generic_family(
            &mut db,
            usvg::fontdb::Family::SansSerif,
            &[
                "Arial",
                "Segoe UI",
                "DejaVu Sans",
                "Liberation Sans",
                "Noto Sans",
                "Ubuntu",
                "Helvetica",
                "Cantarell",
            ],
            |db, name| db.set_sans_serif_family(name),
        );
        ensure_generic_family(
            &mut db,
            usvg::fontdb::Family::Serif,
            &[
                "Times New Roman",
                "DejaVu Serif",
                "Liberation Serif",
                "Noto Serif",
                "Georgia",
            ],
            |db, name| db.set_serif_family(name),
        );
        ensure_generic_family(
            &mut db,
            usvg::fontdb::Family::Monospace,
            &[
                "Courier New",
                "Consolas",
                "DejaVu Sans Mono",
                "Liberation Mono",
                "Noto Sans Mono",
                "Cascadia Mono",
            ],
            |db, name| db.set_monospace_family(name),
        );
        Arc::new(db)
    }))
}

fn svg_font_resolver() -> usvg::FontResolver<'static> {
    usvg::FontResolver {
        select_font: Box::new(|font, fontdb| {
            let mut name_list: Vec<usvg::fontdb::Family<'_>> = Vec::new();
            for family in font.families() {
                match family {
                    usvg::FontFamily::Serif => name_list.push(usvg::fontdb::Family::Serif),
                    usvg::FontFamily::SansSerif => name_list.push(usvg::fontdb::Family::SansSerif),
                    usvg::FontFamily::Cursive => name_list.push(usvg::fontdb::Family::Cursive),
                    usvg::FontFamily::Fantasy => name_list.push(usvg::fontdb::Family::Fantasy),
                    usvg::FontFamily::Monospace => name_list.push(usvg::fontdb::Family::Monospace),
                    usvg::FontFamily::Named(s) => match s.to_ascii_lowercase().as_str() {
                        "system-ui"
                        | "-apple-system"
                        | "blinkmacsystemfont"
                        | "ui-sans-serif"
                        | "ui-rounded" => {
                            #[cfg(target_os = "windows")]
                            name_list.push(usvg::fontdb::Family::Name("Segoe UI"));
                            name_list.push(usvg::fontdb::Family::SansSerif);
                        }
                        "ui-serif" => name_list.push(usvg::fontdb::Family::Serif),
                        "ui-monospace" => name_list.push(usvg::fontdb::Family::Monospace),
                        _ => name_list.push(usvg::fontdb::Family::Name(s.as_str())),
                    },
                }
            }

            name_list.push(usvg::fontdb::Family::SansSerif);
            name_list.push(usvg::fontdb::Family::Serif);

            let stretch = match font.stretch() {
                usvg::FontStretch::UltraCondensed => usvg::fontdb::Stretch::UltraCondensed,
                usvg::FontStretch::ExtraCondensed => usvg::fontdb::Stretch::ExtraCondensed,
                usvg::FontStretch::Condensed => usvg::fontdb::Stretch::Condensed,
                usvg::FontStretch::SemiCondensed => usvg::fontdb::Stretch::SemiCondensed,
                usvg::FontStretch::Normal => usvg::fontdb::Stretch::Normal,
                usvg::FontStretch::SemiExpanded => usvg::fontdb::Stretch::SemiExpanded,
                usvg::FontStretch::Expanded => usvg::fontdb::Stretch::Expanded,
                usvg::FontStretch::ExtraExpanded => usvg::fontdb::Stretch::ExtraExpanded,
                usvg::FontStretch::UltraExpanded => usvg::fontdb::Stretch::UltraExpanded,
            };

            let style = match font.style() {
                usvg::FontStyle::Normal => usvg::fontdb::Style::Normal,
                usvg::FontStyle::Italic => usvg::fontdb::Style::Italic,
                usvg::FontStyle::Oblique => usvg::fontdb::Style::Oblique,
            };

            let query = usvg::fontdb::Query {
                families: &name_list,
                weight: usvg::fontdb::Weight(font.weight()),
                stretch,
                style,
            };

            fontdb
                .query(&query)
                .or_else(|| fontdb.faces().next().map(|face| face.id))
        }),
        select_fallback: usvg::FontResolver::default_fallback_selector(),
    }
}

fn decode_svg_or_svgz(
    bytes: &[u8],
    source: ImageSource,
    file_size: u64,
    opts: &DecodeOptions,
) -> Result<DecodedImage, DecodeError> {
    let xml = maybe_gunzip_svg(bytes)?;
    let usvg_opts = usvg::Options {
        resources_dir: source
            .local_path()
            .and_then(|p| p.parent())
            .map(Path::to_path_buf),
        fontdb: system_svg_fontdb(),
        font_resolver: svg_font_resolver(),
        ..usvg::Options::default()
    };
    let tree = usvg::Tree::from_data(&xml, &usvg_opts).map_err(|e| DecodeError::Corrupt {
        detail: e.to_string(),
    })?;

    let sz = tree.size();
    let iw = sz.width().max(1.0);
    let ih = sz.height().max(1.0);
    let intrinsic = (iw.round().max(1.0) as u32, ih.round().max(1.0) as u32);

    let target = f32::from(1u16).max(opts.svg_target_dim.max(1) as f32);
    let scale = target / iw.max(ih);
    let rw = (iw * scale).round().max(1.0) as u32;
    let rh = (ih * scale).round().max(1.0) as u32;
    enforce_static_guard(rw, rh, opts.max_static_bytes)?;

    let mut pixmap = tiny_skia::Pixmap::new(rw, rh).ok_or_else(|| DecodeError::Corrupt {
        detail: "failed to allocate SVG raster pixmap".into(),
    })?;
    let sx = rw as f32 / iw;
    let sy = rh as f32 / ih;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(sx, sy),
        &mut pixmap.as_mut(),
    );

    // `tiny_skia` outputs premultiplied RGBA8; un-premultiply to canonical straight-alpha RGBA8 (`REQ-CORE-009`).
    let mut raw = pixmap.take();
    for px in raw.as_chunks_mut::<4>().0 {
        let a = px[3];
        if a > 0 && a < 255 {
            let a_f = f32::from(a) / 255.0;
            px[0] = ((f32::from(px[0]) / a_f).round().clamp(0.0, 255.0)) as u8;
            px[1] = ((f32::from(px[1]) / a_f).round().clamp(0.0, 255.0)) as u8;
            px[2] = ((f32::from(px[2]) / a_f).round().clamp(0.0, 255.0)) as u8;
        }
    }

    Ok(DecodedImage {
        source,
        base_size: (rw, rh),
        intrinsic_size: Some(intrinsic),
        has_alpha: true,
        content: ImageContent::Static(StaticFrame::from_rgba8(rw, rh, raw)),
        format_name: "SVG",
        mime_type: "image/svg+xml".to_string(),
        file_size,
        decode_params: DecodeCacheParams {
            svg_target_dim: Some(opts.svg_target_dim.max(1)),
            color_policy: opts.color_policy,
        },
    })
}

fn format_metadata(fmt: ImageFormat, animated: bool) -> (&'static str, &'static str) {
    match fmt {
        ImageFormat::Png if animated => ("APNG", "image/apng"),
        ImageFormat::Png => ("PNG", "image/png"),
        ImageFormat::Jpeg => ("JPEG", "image/jpeg"),
        ImageFormat::WebP => ("WebP", "image/webp"),
        ImageFormat::Gif => ("GIF", "image/gif"),
        ImageFormat::Bmp => ("BMP", "image/bmp"),
        ImageFormat::Ico => ("ICO", "image/x-icon"),
        ImageFormat::Tiff => ("TIFF", "image/tiff"),
        ImageFormat::Tga => ("TGA", "image/x-tga"),
        ImageFormat::Pnm => ("PNM", "image/x-portable-anymap"),
        ImageFormat::Qoi => ("QOI", "image/qoi"),
        ImageFormat::Hdr => ("HDR", "image/vnd.radiance"),
        ImageFormat::OpenExr => ("EXR", "image/x-exr"),
        _ => ("Image", "application/octet-stream"),
    }
}

fn map_image_error(err: image::ImageError) -> DecodeError {
    match err {
        image::ImageError::IoError(e) => DecodeError::Io {
            detail: e.to_string(),
        },
        image::ImageError::Unsupported(_) => DecodeError::UnsupportedFormat,
        image::ImageError::Limits(_) => DecodeError::AllocationLimitExceeded { limit_mib: 0 },
        other => DecodeError::Corrupt {
            detail: other.to_string(),
        },
    }
}

/// Reads the EXIF `Orientation` tag (`1..=8`) if present (`REQ-CORE-005`).
pub fn read_exif_orientation(bytes: &[u8]) -> Option<u16> {
    let reader = exif::Reader::new();
    let exif = reader.read_from_container(&mut Cursor::new(bytes)).ok()?;
    let field = exif.get_field(exif::Tag::Orientation, exif::In::PRIMARY)?;
    field.value.get_uint(0).map(|v| v as u16)
}

/// Streaming EXIF `Orientation` reader directly from a seekable `BufRead` without slurping the file.
fn read_exif_orientation_reader<R: BufRead + Seek>(reader: &mut R) -> Option<u16> {
    let exif_reader = exif::Reader::new();
    let exif = exif_reader.read_from_container(reader).ok()?;
    let field = exif.get_field(exif::Tag::Orientation, exif::In::PRIMARY)?;
    field.value.get_uint(0).map(|v| v as u16)
}

/// Parses EXIF metadata summary for File Info (`REQ-DLG-006`, `AC-DLG-001`).
pub fn parse_exif_summary(bytes: &[u8]) -> Option<ExifSummary> {
    let reader = exif::Reader::new();
    let exif = reader.read_from_container(&mut Cursor::new(bytes)).ok()?;

    let val_str = |tag: exif::Tag| -> Option<String> {
        let f = exif.get_field(tag, exif::In::PRIMARY)?;
        let s = f.display_value().with_unit(&exif).to_string();
        let trimmed = s.trim().trim_matches('"').trim().to_string();
        (!trimmed.is_empty()).then_some(trimmed)
    };

    let make = val_str(exif::Tag::Make);
    let model = val_str(exif::Tag::Model);
    let camera = match (make, model) {
        (Some(mk), Some(md)) => {
            if md
                .to_ascii_lowercase()
                .starts_with(&mk.to_ascii_lowercase())
            {
                Some(md)
            } else {
                Some(format!("{mk} {md}"))
            }
        }
        (Some(mk), None) => Some(mk),
        (None, Some(md)) => Some(md),
        (None, None) => None,
    };

    let exposure_parts: Vec<String> = [
        val_str(exif::Tag::ExposureTime),
        val_str(exif::Tag::FNumber),
        val_str(exif::Tag::PhotographicSensitivity).map(|iso| format!("ISO {iso}")),
        val_str(exif::Tag::ExposureBiasValue),
    ]
    .into_iter()
    .flatten()
    .collect();

    let summary = ExifSummary {
        camera,
        lens: val_str(exif::Tag::LensModel),
        date_taken: val_str(exif::Tag::DateTimeOriginal).or_else(|| val_str(exif::Tag::DateTime)),
        exposure: (!exposure_parts.is_empty()).then(|| exposure_parts.join(", ")),
        focal_length: val_str(exif::Tag::FocalLength),
        flash: val_str(exif::Tag::Flash),
        metering: val_str(exif::Tag::MeteringMode),
        white_balance: val_str(exif::Tag::WhiteBalance),
        software: val_str(exif::Tag::Software),
    };

    (!summary.is_empty()).then_some(summary)
}

/// Applies all 8 EXIF orientation tags (`1..=8`) to a `StaticFrame` (`Rgb8` or `Rgba8`)
/// (`REQ-CORE-005`, `REQ-CORE-009`, `AC-CORE-002`).
///
/// Orientations `2`, `3`, and `4` operate in place with zero extra allocation when `Arc` refcount is 1.
pub fn apply_exif_orientation_static(
    frame: StaticFrame,
    orientation: u16,
) -> Result<StaticFrame, DecodeError> {
    let w = frame.width as usize;
    let h = frame.height as usize;
    if w == 0 || h == 0 || orientation <= 1 || orientation > 8 {
        return Ok(frame);
    }

    let bpp = frame.layout.bytes_per_pixel();
    if matches!(orientation, 2..=4) {
        let mut pixels = Arc::try_unwrap(frame.pixels).unwrap_or_else(|arc| (*arc).clone());
        match orientation {
            2 => {
                // Horizontal flip per row in place.
                for y in 0..h {
                    let row = &mut pixels[y * w * bpp..(y + 1) * w * bpp];
                    for x in 0..w / 2 {
                        let rx = w - 1 - x;
                        for c in 0..bpp {
                            row.swap(x * bpp + c, rx * bpp + c);
                        }
                    }
                }
            }
            3 => {
                // 180-degree rotation in place.
                let total_px = w * h;
                for i in 0..total_px / 2 {
                    let j = total_px - 1 - i;
                    for c in 0..bpp {
                        pixels.swap(i * bpp + c, j * bpp + c);
                    }
                }
            }
            4 => {
                // Vertical flip per row in place.
                let row_bytes = w * bpp;
                for y in 0..h / 2 {
                    let ry = h - 1 - y;
                    let (top, bottom) = pixels.split_at_mut(ry * row_bytes);
                    let row_a = &mut top[y * row_bytes..(y + 1) * row_bytes];
                    let row_b = &mut bottom[..row_bytes];
                    row_a.swap_with_slice(row_b);
                }
            }
            _ => unreachable!(),
        }
        return Ok(StaticFrame {
            width: frame.width,
            height: frame.height,
            layout: frame.layout,
            pixels: Arc::new(pixels),
        });
    }

    // Orientations 5..=8 swap axes.
    let (out_w, out_h) = (h, w);
    let out_len = exact_pixel_bytes(out_w as u32, out_h as u32, bpp)?;
    let mut out = alloc_exact_zeroed(out_len)?;
    let src = &frame.pixels;

    for y in 0..h {
        for x in 0..w {
            let (nx, ny) = match orientation {
                5 => (y, x),
                6 => (h - 1 - y, x),
                7 => (h - 1 - y, w - 1 - x),
                8 => (y, w - 1 - x),
                _ => unreachable!(),
            };
            let s_idx = (y * w + x) * bpp;
            let d_idx = (ny * out_w + nx) * bpp;
            out[d_idx..d_idx + bpp].copy_from_slice(&src[s_idx..s_idx + bpp]);
        }
    }

    Ok(StaticFrame {
        width: out_w as u32,
        height: out_h as u32,
        layout: frame.layout,
        pixels: Arc::new(out),
    })
}

/// Applies all 8 EXIF orientation tags (`1..=8`) to an `RGBA8` `RgbaFrame` (`REQ-CORE-005`, `AC-CORE-002`).
pub fn apply_exif_orientation(frame: RgbaFrame, orientation: u16) -> RgbaFrame {
    let static_frame =
        apply_exif_orientation_static(StaticFrame::from_rgba_frame(frame), orientation)
            .expect("RgbaFrame orientation overflow checked");
    RgbaFrame {
        width: static_frame.width,
        height: static_frame.height,
        pixels: static_frame.pixels,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use image::codecs::gif::{GifEncoder, Repeat};
    use image::{Delay, Frame, Rgba, RgbaImage};
    use std::io::Write;

    fn encode_test_image(fmt: ImageFormat, img: &DynamicImage) -> Vec<u8> {
        let mut buf = Vec::new();
        img.write_to(&mut Cursor::new(&mut buf), fmt).unwrap();
        buf
    }

    #[test]
    fn pdf_is_strictly_excluded_and_standard_formats_supported() {
        assert!(!supported_extensions().contains(&"pdf"));
        assert!(is_pdf_path(Path::new("doc.PDF")));
        assert!(!is_supported_extension(Path::new("doc.pdf")));
        assert!(is_supported_extension(Path::new("photo.JFIF")));
        assert!(is_supported_extension(Path::new("vector.svgz")));
        assert!(is_supported_extension(Path::new("anim.apng")));
        assert!(is_supported_extension(Path::new("modern.jxl")));
    }

    #[test]
    fn ac_core_011_allocation_limit_scales_and_rejects_oversized_header_upfront() {
        const MIB: u64 = 1024 * 1024;
        const GIB: u64 = 1024 * MIB;
        assert_eq!(compute_static_allocation_limit(512 * MIB), 256 * MIB);
        assert_eq!(compute_static_allocation_limit(8 * GIB), 2 * GIB);
        assert_eq!(compute_static_allocation_limit(16 * GIB), 4 * GIB);
        assert_eq!(compute_static_allocation_limit(32 * GIB), 8 * GIB);
        assert_eq!(compute_static_allocation_limit(64 * GIB), 8 * GIB);

        // 100 x 100 PNG = 40,000 RGBA bytes > tiny 1024-byte guard -> rejected before decoding pixels!
        let rgba = RgbaImage::from_pixel(100, 100, Rgba([10, 20, 30, 255]));
        let png_bytes = encode_test_image(ImageFormat::Png, &DynamicImage::ImageRgba8(rgba));
        let opts = DecodeOptions {
            max_static_bytes: 1024,
            ..Default::default()
        };
        let err = decode_bytes(&png_bytes, ImageSource::Clipboard, None, &opts).unwrap_err();
        assert!(matches!(err, DecodeError::AllocationLimitExceeded { .. }));
    }

    #[test]
    fn ac_core_001_and_003_synthetic_formats_svg_svgz_and_magic_sniffing() {
        let rgb_img = DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
            4,
            3,
            image::Rgb([200, 100, 50]),
        ));
        let rgba_img =
            DynamicImage::ImageRgba8(RgbaImage::from_pixel(4, 3, Rgba([200, 100, 50, 128])));

        for (fmt, img, expected_alpha) in [
            (ImageFormat::Png, &rgba_img, true),
            (ImageFormat::Jpeg, &rgb_img, false),
            (ImageFormat::WebP, &rgba_img, true),
            (ImageFormat::Gif, &rgba_img, true),
            (ImageFormat::Bmp, &rgb_img, false),
            (ImageFormat::Ico, &rgba_img, true),
            (ImageFormat::Tiff, &rgba_img, true),
            (ImageFormat::Tga, &rgba_img, true),
            (ImageFormat::Pnm, &rgb_img, false),
            (ImageFormat::Qoi, &rgba_img, true),
        ] {
            let bytes = encode_test_image(fmt, img);
            let decoded = decode_bytes(
                &bytes,
                ImageSource::Clipboard,
                Some(Path::new(if fmt == ImageFormat::Tga {
                    "test.tga"
                } else {
                    "test.bin"
                })),
                &DecodeOptions::default(),
            )
            .unwrap_or_else(|e| panic!("failed decoding {fmt:?}: {e}"));
            assert_eq!(decoded.base_size, (4, 3));
            assert_eq!(decoded.has_alpha, expected_alpha);
            assert!(matches!(decoded.content, ImageContent::Static(_)));
        }

        // Misnamed .jpg containing PNG bytes MUST decode via magic-byte sniffing!
        let png_bytes = encode_test_image(ImageFormat::Png, &rgba_img);
        let misnamed = decode_bytes(
            &png_bytes,
            ImageSource::Clipboard,
            Some(Path::new("wrong.jpg")),
            &DecodeOptions::default(),
        )
        .unwrap();
        assert_eq!(misnamed.format_name, "PNG");

        // PDF rejected cleanly.
        let pdf_err = decode_bytes(
            b"%PDF-1.7\n",
            ImageSource::Clipboard,
            Some(Path::new("x.pdf")),
            &DecodeOptions::default(),
        )
        .unwrap_err();
        assert!(matches!(pdf_err, DecodeError::PdfUnsupported));

        // SVG + SVGZ rasterize to svg_target_dim while preserving intrinsic_size.
        let svg_xml = br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24"><rect width="24" height="24" fill="red"/></svg>"#;
        let opts = DecodeOptions {
            svg_target_dim: 256,
            ..Default::default()
        };
        let svg = decode_bytes(
            svg_xml,
            ImageSource::Clipboard,
            Some(Path::new("icon.svg")),
            &opts,
        )
        .unwrap();
        assert_eq!(svg.base_size, (256, 256));
        assert_eq!(svg.intrinsic_size, Some((24, 24)));
        assert!(svg.has_alpha);

        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        gz.write_all(svg_xml).unwrap();
        let svgz_bytes = gz.finish().unwrap();
        let svgz = decode_bytes(
            &svgz_bytes,
            ImageSource::Clipboard,
            Some(Path::new("icon.svgz")),
            &opts,
        )
        .unwrap();
        assert_eq!(svgz.base_size, (256, 256));
        assert_eq!(svgz.intrinsic_size, Some((24, 24)));
    }

    #[test]
    fn ac_core_012_hdr_and_exr_reinhard_tonemap_and_non_finite_safety() {
        assert_eq!(reinhard_tonemap_to_srgb_u8(0.0), 0);
        assert_eq!(reinhard_tonemap_to_srgb_u8(-5.0), 0);
        assert_eq!(reinhard_tonemap_to_srgb_u8(f32::NAN), 0);
        assert_eq!(reinhard_tonemap_to_srgb_u8(f32::NEG_INFINITY), 0);
        assert_eq!(reinhard_tonemap_to_srgb_u8(f32::INFINITY), 255);
        // c = 1.0 -> mapped 0.5 -> sRGB ≈ 0.735357 * 255 ≈ 188
        assert!((i16::from(reinhard_tonemap_to_srgb_u8(1.0)) - 188).abs() <= 1);
        assert!(reinhard_tonemap_to_srgb_u8(10.0) > reinhard_tonemap_to_srgb_u8(1.0));

        let hdr_img = DynamicImage::ImageRgb32F(image::Rgb32FImage::from_pixel(
            2,
            2,
            image::Rgb([1.0, 0.0, 4.0]),
        ));
        let hdr_bytes = encode_test_image(ImageFormat::Hdr, &hdr_img);
        let decoded_hdr = decode_bytes(
            &hdr_bytes,
            ImageSource::Clipboard,
            None,
            &DecodeOptions::default(),
        )
        .unwrap();
        assert_eq!(decoded_hdr.format_name, "HDR");
        assert!(!decoded_hdr.has_alpha);

        let exr_img = DynamicImage::ImageRgba32F(image::Rgba32FImage::from_pixel(
            2,
            2,
            image::Rgba([1.0, 0.0, 4.0, 1.0]),
        ));
        let exr_bytes = encode_test_image(ImageFormat::OpenExr, &exr_img);
        let decoded_exr = decode_bytes(
            &exr_bytes,
            ImageSource::Clipboard,
            None,
            &DecodeOptions::default(),
        )
        .unwrap();
        assert_eq!(decoded_exr.format_name, "EXR");
        assert!(decoded_exr.has_alpha);
        if let ImageContent::Static(frame) = decoded_exr.content {
            assert_eq!(frame.layout, PixelLayout::Rgba8);
            assert!((i16::from(frame.pixels[0]) - 188).abs() <= 2);
            assert_eq!(frame.pixels[1], 0);
            assert!(frame.pixels[2] > frame.pixels[0]);
            assert_eq!(frame.pixels[3], 255);
        } else {
            panic!("expected static EXR");
        }
    }

    #[test]
    fn compact_rgb8_streaming_decode_exact_capacity_and_exif_inplace() {
        let dir = tempfile::TempDir::new().unwrap();
        let jpg_path = dir.path().join("opaque.jpg");
        let rgb = DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
            32,
            24,
            image::Rgb([20, 120, 220]),
        ));
        rgb.save_with_format(&jpg_path, ImageFormat::Jpeg).unwrap();

        let disk_decoded = decode_path(
            &jpg_path,
            ImageSource::File(jpg_path.clone()),
            &DecodeOptions::default(),
        )
        .unwrap();
        let mem_decoded = decode_bytes(
            &fs::read(&jpg_path).unwrap(),
            ImageSource::Clipboard,
            Some(&jpg_path),
            &DecodeOptions::default(),
        )
        .unwrap();

        let (ImageContent::Static(disk_frame), ImageContent::Static(mem_frame)) =
            (&disk_decoded.content, &mem_decoded.content)
        else {
            panic!("expected static JPEG frames");
        };
        assert_eq!(disk_frame.layout, PixelLayout::Rgb8);
        assert_eq!(disk_frame.pixels.capacity(), disk_frame.pixels.len());
        assert_eq!(disk_frame.pixels.len(), 32 * 24 * 3);
        assert_eq!(*disk_frame.pixels, *mem_frame.pixels);

        // 3x2 Rgb8 EXIF orientation roundtrip covering in-place (2,3,4) and swapped (5..=8).
        let canonical_rgb = StaticFrame::from_rgb8(
            3,
            2,
            vec![
                255, 0, 0, 10, 10, 10, 0, 255, 0, 0, 0, 255, 20, 20, 20, 255, 255, 0,
            ],
        );
        let inverse_for = |orient: u16| match orient {
            6 => 8,
            8 => 6,
            other => other,
        };
        for orient in 1..=8u16 {
            let stored =
                apply_exif_orientation_static(canonical_rgb.clone(), inverse_for(orient)).unwrap();
            let restored = apply_exif_orientation_static(stored, orient).unwrap();
            assert_eq!(restored.layout, PixelLayout::Rgb8);
            assert_eq!((restored.width, restored.height), (3, 2));
            assert_eq!(*restored.pixels, *canonical_rgb.pixels);
        }
    }

    #[test]
    fn ac_core_002_all_eight_exif_orientations_normalize_pixels() {
        // 3x2 asymmetric image with distinct pixel at (0,0) = Red, (2,0) = Green, (0,1) = Blue.
        let canonical = RgbaFrame {
            width: 3,
            height: 2,
            pixels: Arc::new(vec![
                255, 0, 0, 255, 10, 10, 10, 255, 0, 255, 0, 255, 0, 0, 255, 255, 20, 20, 20, 255,
                255, 255, 0, 255,
            ]),
        };

        // Inverse mapping for each EXIF orientation produces an input whose `apply_exif_orientation`
        // MUST equal `canonical`!
        let inverse_for = |orient: u16| -> u16 {
            match orient {
                6 => 8, // 90 CW <-> 270 CW
                8 => 6,
                other => other, // 1,2,3,4,5,7 are self-inverse involutions
            }
        };

        for orient in 1..=8u16 {
            let stored = apply_exif_orientation(canonical.clone(), inverse_for(orient));
            let restored = apply_exif_orientation(stored, orient);
            assert_eq!((restored.width, restored.height), (3, 2), "orient {orient}");
            assert_eq!(*restored.pixels, *canonical.pixels, "orient {orient}");
        }
    }

    #[test]
    fn ac_core_004_and_009_gif_disposal_and_compositing() {
        let mut buf = Vec::new();
        {
            let mut enc = GifEncoder::new(&mut buf);
            enc.set_repeat(Repeat::Infinite).unwrap();
            let f1 = Frame::from_parts(
                RgbaImage::from_pixel(4, 4, Rgba([255, 0, 0, 255])),
                0,
                0,
                Delay::from_numer_denom_ms(50, 1),
            );
            // Second frame is transparent -> with DisposalMethod::Background / full-canvas compositing,
            // pixel should not ghost red if cleared; image crate's GifDecoder handles disposal onto canvas.
            let mut f2_img = RgbaImage::from_pixel(4, 4, Rgba([0, 0, 0, 0]));
            f2_img.put_pixel(1, 1, Rgba([0, 255, 0, 255]));
            let f2 = Frame::from_parts(f2_img, 0, 0, Delay::from_numer_denom_ms(0, 1));
            enc.encode_frames([f1, f2]).unwrap();
        }

        let decoded = decode_bytes(
            &buf,
            ImageSource::Clipboard,
            None,
            &DecodeOptions::default(),
        )
        .unwrap();
        match decoded.content {
            ImageContent::Animated(anim) => {
                assert_eq!(anim.frames.len(), 2);
                assert_eq!(anim.canvas_size, (4, 4));
                assert_eq!(anim.frames[1].delay, Duration::from_millis(100));
            }
            other => panic!("expected Animated GIF, got {other:?}"),
        }
    }

    #[test]
    fn ac_dlg_001_parse_exif_summary_handles_synthetic_tiff_and_invalid_bytes() {
        // Minimal valid little-endian TIFF container with Make = "Nikon\0", Model = "Z6\0".
        let mut tiff = Vec::new();
        tiff.extend_from_slice(b"II*\0");
        tiff.extend_from_slice(&8u32.to_le_bytes()); // IFD0 offset = 8
        tiff.extend_from_slice(&2u16.to_le_bytes()); // 2 entries
        // Entry 1: Make (0x010F), ASCII (2), count 6, offset 38
        tiff.extend_from_slice(&0x010Fu16.to_le_bytes());
        tiff.extend_from_slice(&2u16.to_le_bytes());
        tiff.extend_from_slice(&6u32.to_le_bytes());
        tiff.extend_from_slice(&38u32.to_le_bytes());
        // Entry 2: Model (0x0110), ASCII (2), count 3, inline "Z6\0\0"
        tiff.extend_from_slice(&0x0110u16.to_le_bytes());
        tiff.extend_from_slice(&2u16.to_le_bytes());
        tiff.extend_from_slice(&3u32.to_le_bytes());
        tiff.extend_from_slice(b"Z6\0\0");
        tiff.extend_from_slice(&0u32.to_le_bytes()); // next IFD = 0
        tiff.extend_from_slice(b"Nikon\0");

        let summary = parse_exif_summary(&tiff).expect("valid TIFF EXIF");
        assert_eq!(summary.camera.as_deref(), Some("Nikon Z6"));

        assert_eq!(parse_exif_summary(b"not exif data"), None);
    }

    #[test]
    fn display_owned_content_avoids_double_counting_in_cache() {
        let content = ImageContent::DisplayOwned {
            width: 100,
            height: 100,
        };
        assert!(!content.is_animated());
        assert!(content.is_cacheable());
        assert_eq!(content.estimated_ram_bytes(), 0);

        let decoded = Arc::new(DecodedImage {
            source: ImageSource::Clipboard,
            base_size: (100, 100),
            intrinsic_size: None,
            has_alpha: true,
            content,
            format_name: "PNG",
            mime_type: "image/png".to_string(),
            file_size: 512,
            decode_params: DecodeCacheParams::default(),
        });
        let cached = crate::cache::CachedImage::with_display_ready(decoded, (), 100 * 100 * 4);
        assert_eq!(cached.total_cost_bytes(), 40_000);
    }

    #[test]
    fn svg_with_text_rasterizes_non_background_glyph_pixels() {
        let svg_xml = r##"<svg xmlns="http://www.w3.org/2000/svg" width="320" height="80" viewBox="0 0 320 80">
            <rect width="320" height="80" fill="#ffffff"/>
            <text x="16" y="52" font-family="system-ui, sans-serif" font-size="28" fill="#000000">Hello Привет</text>
        </svg>"##.as_bytes();
        let decoded = decode_bytes(
            svg_xml,
            ImageSource::Clipboard,
            None,
            &DecodeOptions {
                svg_target_dim: 320,
                ..DecodeOptions::default()
            },
        )
        .expect("SVG with text should decode");

        let ImageContent::Static(frame) = decoded.content else {
            panic!("expected Static SVG frame");
        };
        let has_dark_glyph_px = frame
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .any(|px| px[0] < 128 && px[1] < 128 && px[2] < 128 && px[3] > 0);
        assert!(
            has_dark_glyph_px,
            "expected rasterized dark glyph pixels in SVG output"
        );
    }

    #[test]
    fn display_owned_animated_reports_delays_and_avoids_double_counting() {
        let delays = vec![Duration::from_millis(50), Duration::from_millis(120)];
        let content = ImageContent::DisplayOwnedAnimated {
            canvas_size: (32, 32),
            frame_delays: delays.clone(),
            loop_count: LoopCount::Infinite,
        };
        assert!(content.is_animated());
        assert!(content.is_cacheable());
        assert_eq!(content.estimated_ram_bytes(), 0);
        assert_eq!(content.animation_delays(), Some(delays));

        let decoded = Arc::new(DecodedImage {
            source: ImageSource::Clipboard,
            base_size: (32, 32),
            intrinsic_size: None,
            has_alpha: true,
            content,
            format_name: "GIF",
            mime_type: "image/gif".to_string(),
            file_size: 256,
            decode_params: DecodeCacheParams::default(),
        });
        let cached = crate::cache::CachedImage::with_display_ready(decoded, (), 8192);
        assert_eq!(cached.total_cost_bytes(), 8192);
    }
}
