# Changelog

Notable changes to imgpui. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.2.0]

### Fixed

- Sync viewport bounds inside `canvas::prepaint` and re-notify after async Windows fullscreen toggle so fullscreen, maximize, and resize immediately re-center and scale the image without requiring an Alt-Tab.
- Invalidate stale zoomed `ActivePatch` textures on zoom, clip canvas drawing via GPUI `ContentMask` to avoid integer UV quantization artifacts, prevent small magnified crops (`<= 512×512`) from bleeding out of the unpadded shared D3D11 atlas, and normalize pixel-based touchpad scroll zoom deltas.
- Load and cache system fonts for SVG/SVGZ decoding with CSS generic/alias font resolution (`system-ui`, `-apple-system`, `ui-sans-serif`, `ui-serif`, `ui-monospace`) so SVG `<text>` and `<tspan>` elements render properly.
- Upload and transform all frames of animated GIF, WebP, and APNG images (`ImageContent::DisplayOwnedAnimated`), drive frame playback with `AnimationController`, and wire up animation keyboard shortcuts (`P`, `N`, `[`, `]`, `\`).

## [0.1.3]

### Added

- Windows application icon (`app-icon.ico` across 16–256 px) and `VERSIONINFO` resource embedded into `imgpui.exe` via `embed-resource`, so Explorer, shortcuts, taskbar, and GPUI windows display the app icon.
- Vector banner logo (`assets/imgpui-logo.svg`) and `512×512` app icon (`assets/imgpui-icon.png`) added to the repository and `README.md`.

## [0.1.2]

### Fixed

- Windows builds are linked as `WINDOWS` subsystem executables, so opening `imgpui` from Explorer, the Start menu, or a Scoop shortcut no longer flashes an empty console window.
- `--help`, `-V`, and usage errors still reach the terminal that invoked the binary: those paths re-attach to the parent console, while a normal GUI launch stays detached and redirected output (`> file.txt`, pipes) is left untouched (`REQ-WIN-001`).

## [0.1.1]

### Fixed

- Enable `async-std` feature for Linux `rfd` `xdg-portal` backend so Linux builds succeed.
- Gate the automated `Release` workflow on the full cross-platform `CI` workflow (`workflow_call`) so releases cannot run without passing CI.

## [0.1.0]

Initial release of `imgpui` — a minimalist, GPU-accelerated desktop image viewer written in Rust with GPUI.

### Added

- Hardware-accelerated image viewer shell built on GPUI and `gpui-component` for Windows, Linux, and macOS.
- Pure-Rust decoding for PNG, JPEG, GIF, WebP, BMP, ICO, TIFF, TGA, PNM, QOI, HDR, EXR, JPEG XL, and SVG/SVGZ with EXIF orientation normalization.
- Adaptive Tier-1 underlay and zoomed visible-patch rendering with smooth bilinear / nearest-neighbor resampling, rotation, mirror, flip, pan, and cursor-anchored zoom.
- Folder scanning with natural sorting, keyboard/mouse/touchpad navigation, neighbor preloading, LRU cache, and native file open dialog.
- Cross-platform automated GitHub Releases for Linux (`x86_64`), macOS (`aarch64`, `x86_64`), and Windows (`x86_64`).
