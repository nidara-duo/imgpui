//! Single pixel-conversion boundary from `imgpui-core`'s compact `StaticFrame` / `RgbaFrame`
//! to GPUI's straight-alpha `BGRA8` `RenderImage` layout (`REQ-VIEW-014`, `REQ-VIEW-016`; verified
//! against `gpui-pre 0.3.16` `decode_static_image_from_decoder`, `polychrome_sprite_fragment`, and
//! `WindowImageAtlasCache`).

use std::sync::Arc;

use gpui_kit::RenderImage;
use image::{Frame as ImageFrame, RgbaImage};
use imgpui_core::decode::{
    DecodedImage, ImageContent, PixelLayout, RgbaFrame, alloc_exact_zeroed, exact_pixel_bytes,
};
use imgpui_core::error::DecodeError;
use imgpui_core::viewport::{
    ResampleFilter, SourcePatchRect, ViewTransform, apply_4bpp_transform, cap_dimensions,
    crop_resize_bgra8_to_bgra8, crop_resize_static_to_bgra8, fit_within_box,
    inverse_transform_patch_rect, resize_rgba_frame,
};

/// Minimum texture side length that makes `gpui-pre-d3d11`'s `DirectXAtlas` allocate a
/// dedicated texture instead of packing into an unpadded shared atlas (`DEDICATED_TEXTURE_THRESHOLD = 512`).
const DEDICATED_GPU_TEXTURE_MIN_DIM: u32 = 513;

/// Swaps `[R, G, B, A]` <-> `[B, G, R, A]` in place with zero heap allocation.
pub fn rgba8_to_bgra8_in_place(pixels: &mut [u8]) {
    for px in pixels.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
}

/// Allocates and converts straight-alpha `[R, G, B, A]` pixels into `[B, G, R, A]` bytes.
#[allow(dead_code)] // Used by M4 Save Frame As / Copy conversions and tests.
pub fn rgba8_to_bgra8(frame: &RgbaFrame) -> Vec<u8> {
    let mut out = vec![0u8; frame.pixels.len()];
    for (src, dst) in frame
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .zip(out.as_chunks_mut::<4>().0.iter_mut())
    {
        dst[0] = src[2];
        dst[1] = src[1];
        dst[2] = src[0];
        dst[3] = src[3];
    }
    out
}

/// Converts straight-alpha `BGRA8` bytes back to canonical straight-alpha `RGBA8`.
#[allow(dead_code)] // Used by M4 Copy / Save Frame As when `DisplayOwned` holds BGRA pixels.
pub fn bgra8_to_rgba8(bytes: &[u8]) -> Vec<u8> {
    let mut out = bytes.to_vec();
    rgba8_to_bgra8_in_place(&mut out);
    out
}

fn build_render_image_from_bgra(
    width: u32,
    height: u32,
    bgra_pixels: Vec<u8>,
) -> Result<(Arc<RenderImage>, usize), DecodeError> {
    let byte_len = bgra_pixels.len();
    let img =
        RgbaImage::from_raw(width, height, bgra_pixels).ok_or_else(|| DecodeError::Corrupt {
            detail: "invalid BGRA buffer dimensions for RenderImage".to_string(),
        })?;
    let render = Arc::new(RenderImage::new(vec![ImageFrame::new(img)]));
    Ok((render, byte_len))
}

fn rgb8_to_bgra8_exact(width: u32, height: u32, rgb: &[u8]) -> Result<Vec<u8>, DecodeError> {
    let out_len = exact_pixel_bytes(width, height, 4)?;
    let mut out = alloc_exact_zeroed(out_len)?;
    let pixel_count = (width as usize).saturating_mul(height as usize);
    for (s, d) in rgb
        .as_chunks::<3>()
        .0
        .iter()
        .zip(out.as_chunks_mut::<4>().0.iter_mut())
        .take(pixel_count)
    {
        d[0] = s[2];
        d[1] = s[1];
        d[2] = s[0];
        d[3] = 255;
    }
    Ok(out)
}

/// Transfers or prepares a decoded image's Tier-1 display underlay into a straight-alpha `BGRA8`
/// `Arc<RenderImage>` on a background worker (`REQ-CORE-009`, `REQ-CORE-019`, `REQ-VIEW-014`,
/// `REQ-VIEW-016`).
///
/// - Small static images fitting within `eff_box` (`min(tier1_box, max_gpu_dim)`) transition to
///   `ImageContent::DisplayOwned` (`Rgba8` swapped in place zero-copy; `Rgb8` expanded once and
///   source dropped immediately) so CPU RAM retains a single buffer.
/// - Larger static images exceeding `eff_box` keep their compact `StaticFrame` (`Rgb8` 3 bpp /
///   `Rgba8` 4 bpp) master and upload only a Lanczos3 display-fitted Tier-1 `RenderImage`.
pub fn into_display_ready(
    mut decoded: DecodedImage,
    tier1_box: (u32, u32),
    max_gpu_dim: u32,
) -> Result<(DecodedImage, Arc<RenderImage>, usize), DecodeError> {
    let eff_w = tier1_box.0.min(max_gpu_dim).max(1);
    let eff_h = tier1_box.1.min(max_gpu_dim).max(1);

    let small_static_fits = matches!(
        &decoded.content,
        ImageContent::Static(frame) if frame.width <= eff_w && frame.height <= eff_h
    );

    if small_static_fits {
        let placeholder = ImageContent::DisplayOwned {
            width: decoded.base_size.0,
            height: decoded.base_size.1,
        };
        let ImageContent::Static(frame) = std::mem::replace(&mut decoded.content, placeholder)
        else {
            unreachable!("checked Static above");
        };
        decoded.content = ImageContent::DisplayOwned {
            width: frame.width,
            height: frame.height,
        };
        let bgra = match frame.layout {
            PixelLayout::Rgba8 => {
                let mut pixels = Arc::try_unwrap(frame.pixels).unwrap_or_else(|arc| (*arc).clone());
                rgba8_to_bgra8_in_place(&mut pixels);
                pixels
            }
            PixelLayout::Rgb8 => rgb8_to_bgra8_exact(frame.width, frame.height, &frame.pixels)?,
        };
        let (render, byte_len) = build_render_image_from_bgra(frame.width, frame.height, bgra)?;
        return Ok((decoded, render, byte_len));
    }

    if matches!(&decoded.content, ImageContent::Animated(_)) {
        let placeholder = ImageContent::DisplayOwned {
            width: decoded.base_size.0,
            height: decoded.base_size.1,
        };
        let ImageContent::Animated(anim) = std::mem::replace(&mut decoded.content, placeholder)
        else {
            unreachable!("checked Animated above");
        };
        if anim.frames.is_empty() {
            return Err(DecodeError::UnsupportedFormat);
        }

        let mut frame_delays = Vec::with_capacity(anim.frames.len());
        let mut render_frames = Vec::with_capacity(anim.frames.len());
        let mut total_bytes = 0usize;

        for frame in anim.frames {
            frame_delays.push(frame.delay);
            let tier1_dims = fit_within_box(frame.image.width, frame.image.height, eff_w, eff_h);
            let capped = if tier1_dims != (frame.image.width, frame.image.height) {
                resize_rgba_frame(&frame.image, tier1_dims, ResampleFilter::Lanczos3)?
            } else {
                frame.image
            };
            let mut pixels = Arc::try_unwrap(capped.pixels).unwrap_or_else(|arc| (*arc).clone());
            rgba8_to_bgra8_in_place(&mut pixels);
            total_bytes = total_bytes.saturating_add(pixels.len());
            let img =
                RgbaImage::from_raw(capped.width, capped.height, pixels).ok_or_else(|| {
                    DecodeError::Corrupt {
                        detail: "invalid BGRA buffer dimensions for RenderImage".to_string(),
                    }
                })?;
            render_frames.push(ImageFrame::new(img));
        }

        decoded.content = ImageContent::DisplayOwnedAnimated {
            canvas_size: anim.canvas_size,
            frame_delays,
            loop_count: anim.loop_count,
        };
        return Ok((
            decoded,
            Arc::new(RenderImage::new(render_frames)),
            total_bytes,
        ));
    }

    match &decoded.content {
        ImageContent::Static(frame) => {
            let tier1_dims = fit_within_box(frame.width, frame.height, eff_w, eff_h);
            let bgra =
                crop_resize_static_to_bgra8(frame, None, tier1_dims, ResampleFilter::Lanczos3)?;
            let (render, byte_len) =
                build_render_image_from_bgra(tier1_dims.0, tier1_dims.1, bgra)?;
            Ok((decoded, render, byte_len))
        }
        ImageContent::Animated(_)
        | ImageContent::DisplayOwned { .. }
        | ImageContent::DisplayOwnedAnimated { .. }
        | ImageContent::StreamingAnimated(_) => Err(DecodeError::UnsupportedFormat),
    }
}

/// Builds an on-demand cropped visible-patch `Arc<RenderImage>` for zoomed viewing (`REQ-VIEW-014`).
pub fn build_visible_patch_render_image(
    decoded: &DecodedImage,
    base_render_image: &Arc<RenderImage>,
    source_patch: SourcePatchRect,
    patch_output_px: (u32, u32),
    transform: ViewTransform,
    filter: ResampleFilter,
    max_gpu_dim: u32,
) -> Option<Arc<RenderImage>> {
    let max_gpu_dim = max_gpu_dim.max(1);
    let base_crop = inverse_transform_patch_rect(source_patch, decoded.base_size, transform);

    // When magnifying with smooth GPU bilinear (`filter != Nearest`) and output exceeds crop size,
    // upload the 1:1 source crop directly when it already gets a dedicated texture (or the viewport
    // itself is small) so GPU bilinear scales without allocating a huge CPU buffer. If a small
    // `<= 512×512` crop would be packed into GPUI's unpadded shared atlas, scale it up to at least
    // `DEDICATED_GPU_TEXTURE_MIN_DIM` so linear sampling cannot bleed neighboring tiles.
    let (logical_target_w, logical_target_h) = if filter != ResampleFilter::Nearest
        && patch_output_px.0 > source_patch.width
        && patch_output_px.1 > source_patch.height
    {
        let viewport_needs_dedicated = patch_output_px.0 >= DEDICATED_GPU_TEXTURE_MIN_DIM
            || patch_output_px.1 >= DEDICATED_GPU_TEXTURE_MIN_DIM;
        let crop_is_dedicated = source_patch.width >= DEDICATED_GPU_TEXTURE_MIN_DIM
            || source_patch.height >= DEDICATED_GPU_TEXTURE_MIN_DIM;
        if !viewport_needs_dedicated || crop_is_dedicated {
            (
                source_patch.width.min(max_gpu_dim).max(1),
                source_patch.height.min(max_gpu_dim).max(1),
            )
        } else {
            let sw = f64::from(source_patch.width.max(1));
            let sh = f64::from(source_patch.height.max(1));
            let fit_scale = (f64::from(patch_output_px.0.max(1)) / sw)
                .min(f64::from(patch_output_px.1.max(1)) / sh);
            let min_dedicated_scale = f64::from(DEDICATED_GPU_TEXTURE_MIN_DIM) / sw.max(sh);
            let scale = fit_scale.max(min_dedicated_scale);
            let target_w = (sw * scale).round().max(1.0) as u32;
            let target_h = (sh * scale).round().max(1.0) as u32;
            cap_dimensions(target_w, target_h, max_gpu_dim)
        }
    } else {
        (
            patch_output_px.0.min(max_gpu_dim).max(1),
            patch_output_px.1.min(max_gpu_dim).max(1),
        )
    };

    let (pre_w, pre_h) = if transform.rotation.swaps_axes() {
        (logical_target_h, logical_target_w)
    } else {
        (logical_target_w, logical_target_h)
    };

    let mut pre_bgra = match &decoded.content {
        ImageContent::Static(frame) => {
            crop_resize_static_to_bgra8(frame, Some(base_crop), (pre_w, pre_h), filter).ok()?
        }
        ImageContent::DisplayOwned { .. } => {
            let bytes = base_render_image.as_bytes(0)?;
            let sz = base_render_image.size(0);
            let rw = u32::try_from(sz.width.0).ok()?;
            let rh = u32::try_from(sz.height.0).ok()?;
            crop_resize_bgra8_to_bgra8(bytes, rw, rh, Some(base_crop), (pre_w, pre_h), filter)
                .ok()?
        }
        ImageContent::Animated(_)
        | ImageContent::DisplayOwnedAnimated { .. }
        | ImageContent::StreamingAnimated(_) => return None,
    };

    let (final_w, final_h, final_bgra) = if transform.is_identity() {
        (pre_w, pre_h, pre_bgra)
    } else {
        let transformed = apply_4bpp_transform(&pre_bgra, pre_w, pre_h, transform)?;
        // Explicitly drop pre_bgra immediately before returning.
        pre_bgra.clear();
        pre_bgra.shrink_to_fit();
        transformed
    };

    build_render_image_from_bgra(final_w, final_h, final_bgra)
        .ok()
        .map(|(img, _)| img)
}

/// Applies `ViewTransform` to a `RenderImage` on a background worker (`REQ-VIEW-014`).
///
/// Identity transform returns a zero-copy `Arc::clone`.
pub fn transform_render_image(
    base: &Arc<RenderImage>,
    transform: ViewTransform,
) -> Option<Arc<RenderImage>> {
    if transform.is_identity() {
        return Some(Arc::clone(base));
    }
    let frame_count = base.frame_count();
    if frame_count == 0 {
        return None;
    }
    let mut frames = Vec::with_capacity(frame_count);
    for frame_index in 0..frame_count {
        let bytes = base.as_bytes(frame_index)?;
        let size = base.size(frame_index);
        let w = u32::try_from(size.width.0).ok()?;
        let h = u32::try_from(size.height.0).ok()?;
        let (out_w, out_h, out_bgra) = apply_4bpp_transform(bytes, w, h, transform)?;
        let img = RgbaImage::from_raw(out_w, out_h, out_bgra)?;
        frames.push(ImageFrame::new(img));
    }
    Some(Arc::new(RenderImage::new(frames)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use imgpui_core::decode::{DecodeCacheParams, ImageSource, StaticFrame};
    use imgpui_core::viewport::Rotation;

    #[test]
    fn converts_opaque_transparent_and_translucent_rgba8_to_straight_bgra8_in_place() {
        let mut pixels = vec![
            255, 10, 20, 255, // red -> BGRA (20, 10, 255, 255)
            200, 150, 100, 0, // transparent straight-alpha preserved
            255, 255, 255, 128, // translucent white preserved
            0, 10, 200, 128, // translucent blue -> BGRA (200, 10, 0, 128)
        ];
        rgba8_to_bgra8_in_place(&mut pixels);
        assert_eq!(
            pixels,
            vec![
                20, 10, 255, 255, 100, 150, 200, 0, 255, 255, 255, 128, 200, 10, 0, 128,
            ]
        );
        assert_eq!(
            bgra8_to_rgba8(&pixels),
            vec![
                255, 10, 20, 255, 200, 150, 100, 0, 255, 255, 255, 128, 0, 10, 200, 128
            ]
        );
    }

    #[test]
    fn into_display_ready_moves_small_static_into_display_owned_and_transforms() {
        let decoded = DecodedImage {
            source: ImageSource::Clipboard,
            base_size: (2, 1),
            intrinsic_size: None,
            has_alpha: true,
            content: ImageContent::Static(StaticFrame::from_rgba8(
                2,
                1,
                vec![255, 0, 0, 255, 0, 255, 0, 255],
            )),
            format_name: "PNG",
            mime_type: "image/png".to_string(),
            file_size: 100,
            decode_params: DecodeCacheParams::default(),
        };

        let (out_decoded, render_img, byte_len) =
            into_display_ready(decoded, (1920, 1080), 8192).unwrap();
        assert_eq!(byte_len, 8);
        assert!(matches!(
            out_decoded.content,
            ImageContent::DisplayOwned {
                width: 2,
                height: 1
            }
        ));
        assert_eq!(out_decoded.content.estimated_ram_bytes(), 0);
        // Converted straight-alpha BGRA bytes in place:
        assert_eq!(
            render_img.as_bytes(0).unwrap(),
            &[0, 0, 255, 255, 0, 255, 0, 255]
        );

        let identity = transform_render_image(&render_img, ViewTransform::default()).unwrap();
        assert!(Arc::ptr_eq(&identity, &render_img));

        let rotated = transform_render_image(
            &render_img,
            ViewTransform {
                rotation: Rotation::Deg90,
                mirrored: false,
                flipped: false,
            },
        )
        .unwrap();
        assert_eq!(rotated.size(0).width.0, 1);
        assert_eq!(rotated.size(0).height.0, 2);
        assert_eq!(
            rotated.as_bytes(0).unwrap(),
            &[0, 0, 255, 255, 0, 255, 0, 255]
        );
    }

    #[test]
    fn into_display_ready_builds_adaptive_tier1_underlay_and_visible_patch_for_large_rgb8() {
        // 8x4 opaque Rgb8 (24*4 = 96 bytes) under 4x4 tier1_box -> Tier-1 underlay 4x2 (32 bytes),
        // keeping Static(Rgb8) intact for visible patch crops.
        let mut rgb = Vec::with_capacity(8 * 4 * 3);
        for y in 0..4u8 {
            for x in 0..8u8 {
                rgb.extend_from_slice(&[x * 30, y * 50, 200]);
            }
        }
        let decoded = DecodedImage {
            source: ImageSource::Clipboard,
            base_size: (8, 4),
            intrinsic_size: None,
            has_alpha: false,
            content: ImageContent::Static(StaticFrame::from_rgb8(8, 4, rgb)),
            format_name: "JPEG",
            mime_type: "image/jpeg".to_string(),
            file_size: 200,
            decode_params: DecodeCacheParams::default(),
        };

        let (out_decoded, render_img, byte_len) =
            into_display_ready(decoded, (4, 4), 8192).unwrap();
        assert!(matches!(out_decoded.content, ImageContent::Static(_)));
        assert_eq!(render_img.size(0).width.0, 4);
        assert_eq!(render_img.size(0).height.0, 2);
        assert_eq!(byte_len, 4 * 2 * 4);

        let patch = build_visible_patch_render_image(
            &out_decoded,
            &render_img,
            SourcePatchRect {
                x: 2,
                y: 1,
                width: 3,
                height: 2,
            },
            (6, 4),
            ViewTransform {
                rotation: Rotation::Deg90,
                mirrored: true,
                flipped: false,
            },
            ResampleFilter::Bilinear,
            8192,
        )
        .unwrap();
        assert_eq!(patch.size(0).width.0, 3);
        assert_eq!(patch.size(0).height.0, 2);
    }

    #[test]
    fn magnified_bilinear_patch_avoids_shared_atlas_threshold_when_viewport_is_large() {
        let (w, h) = (800u32, 400u32);
        let decoded = DecodedImage {
            source: ImageSource::Clipboard,
            base_size: (w, h),
            intrinsic_size: None,
            has_alpha: false,
            content: ImageContent::Static(StaticFrame::from_rgb8(
                w,
                h,
                vec![128u8; (w as usize) * (h as usize) * 3],
            )),
            format_name: "PNG",
            mime_type: "image/png".to_string(),
            file_size: 100,
            decode_params: DecodeCacheParams::default(),
        };
        let (out_decoded, render_img, _) = into_display_ready(decoded, (1920, 1080), 8192).unwrap();

        // 1. Small crop (200x100) magnified into large viewport (1200x600) must get dedicated texture.
        let small_crop_patch = build_visible_patch_render_image(
            &out_decoded,
            &render_img,
            SourcePatchRect {
                x: 10,
                y: 10,
                width: 200,
                height: 100,
            },
            (1200, 600),
            ViewTransform::default(),
            ResampleFilter::Bilinear,
            8192,
        )
        .unwrap();
        let sw = small_crop_patch.size(0).width.0;
        let sh = small_crop_patch.size(0).height.0;
        assert!(sw >= 513 || sh >= 513, "got {sw}x{sh}");
        assert_eq!(sw, sh * 2, "aspect ratio must stay 2:1, got {sw}x{sh}");

        // 2. Crop already >= 513 (600x300) magnified into (1200x600) stays on 1:1 fast path.
        let large_crop_patch = build_visible_patch_render_image(
            &out_decoded,
            &render_img,
            SourcePatchRect {
                x: 0,
                y: 0,
                width: 600,
                height: 300,
            },
            (1200, 600),
            ViewTransform::default(),
            ResampleFilter::Bilinear,
            8192,
        )
        .unwrap();
        assert_eq!(large_crop_patch.size(0).width.0, 600);
        assert_eq!(large_crop_patch.size(0).height.0, 300);
    }

    #[test]
    fn into_display_ready_uploads_and_transforms_all_animation_frames() {
        use imgpui_core::animation::{AnimationData, AnimationFrame, LoopCount};
        use std::time::Duration;

        let f0 = vec![255, 0, 0, 255, 255, 0, 0, 255]; // red
        let f1 = vec![0, 255, 0, 255, 0, 255, 0, 255]; // green
        let f2 = vec![0, 0, 255, 255, 0, 0, 255, 255]; // blue

        let decoded = DecodedImage {
            source: ImageSource::Clipboard,
            base_size: (2, 1),
            intrinsic_size: None,
            has_alpha: true,
            content: ImageContent::Animated(AnimationData {
                canvas_size: (2, 1),
                frames: vec![
                    AnimationFrame {
                        image: RgbaFrame {
                            width: 2,
                            height: 1,
                            pixels: Arc::new(f0),
                        },
                        delay: Duration::from_millis(50),
                    },
                    AnimationFrame {
                        image: RgbaFrame {
                            width: 2,
                            height: 1,
                            pixels: Arc::new(f1),
                        },
                        delay: Duration::from_millis(80),
                    },
                    AnimationFrame {
                        image: RgbaFrame {
                            width: 2,
                            height: 1,
                            pixels: Arc::new(f2),
                        },
                        delay: Duration::from_millis(120),
                    },
                ],
                loop_count: LoopCount::Infinite,
            }),
            format_name: "GIF",
            mime_type: "image/gif".to_string(),
            file_size: 100,
            decode_params: DecodeCacheParams::default(),
        };

        let (out_decoded, render_img, byte_len) =
            into_display_ready(decoded, (1920, 1080), 8192).unwrap();
        assert_eq!(byte_len, 24);
        assert_eq!(render_img.frame_count(), 3);
        assert_eq!(
            out_decoded.content.animation_delays(),
            Some(vec![
                Duration::from_millis(50),
                Duration::from_millis(80),
                Duration::from_millis(120),
            ])
        );
        assert!(matches!(
            out_decoded.content,
            ImageContent::DisplayOwnedAnimated {
                canvas_size: (2, 1),
                loop_count: LoopCount::Infinite,
                ..
            }
        ));
        assert_eq!(out_decoded.content.estimated_ram_bytes(), 0);
        // Converted straight-alpha BGRA8 bytes per frame:
        assert_eq!(&render_img.as_bytes(0).unwrap()[0..4], &[0, 0, 255, 255]);
        assert_eq!(&render_img.as_bytes(1).unwrap()[0..4], &[0, 255, 0, 255]);
        assert_eq!(&render_img.as_bytes(2).unwrap()[0..4], &[255, 0, 0, 255]);

        let rotated = transform_render_image(
            &render_img,
            ViewTransform {
                rotation: Rotation::Deg90,
                mirrored: false,
                flipped: false,
            },
        )
        .unwrap();
        assert_eq!(rotated.frame_count(), 3);
        for idx in 0..3 {
            assert_eq!(rotated.size(idx).width.0, 1);
            assert_eq!(rotated.size(idx).height.0, 2);
        }
        assert_eq!(&rotated.as_bytes(0).unwrap()[0..4], &[0, 0, 255, 255]);
        assert_eq!(&rotated.as_bytes(1).unwrap()[0..4], &[0, 255, 0, 255]);
        assert_eq!(&rotated.as_bytes(2).unwrap()[0..4], &[255, 0, 0, 255]);
    }
}
