<p align="center">
  <img src="./assets/imgpui-logo.svg" alt="imgpui" width="480" />
</p>

# imgpui

A minimalist, GPU-accelerated desktop image viewer written in Rust with **GPUI** and **gpui-component**.

## Architecture

- `crates/imgpui-core` — Pure-Rust headless domain library (decoding, animations, LRU caching, folder scanning/sorting, viewport math, config/keymap persistence, file ops, network). Runs completely headless under `cargo test -p imgpui-core`.
- `crates/imgpui` — Thin GPUI + `gpui-component` desktop shell (`x86_64` Windows DirectX 11 and Linux Vulkan).
- `locales/en.yml` — Base English localization file (`rust-i18n`).

## System Prerequisites

### Windows (10/11 x86_64)
- Rust toolchain (`rustup`, MSVC build tools / Visual Studio C++ Build Tools)
- DirectX 11 capable GPU

### Linux (X11 / Wayland x86_64)
- Rust toolchain (`rustup`, `gcc`/`clang`, `pkg-config`)
- Vulkan-capable GPU & driver (headless / `llvmpipe` software rendering is not supported in v1)
- System GUI libraries required by GPUI (Debian/Ubuntu example):
  ```bash
  sudo apt-get install -y \
    libxkbcommon-dev libxkbcommon-x11-dev \
    libwayland-dev libvulkan-dev libfontconfig1-dev \
    libxcb1-dev libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev
  ```
- Note: `rfd` uses the `xdg-portal` backend on Linux — GTK3 headers are **not** required.

## Building & Testing

```bash
# Headless core tests (no GPU / display server needed)
cargo test -p imgpui-core

# Full workspace check & tests
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo check --no-default-features
```

## License

`imgpui` is licensed under the **GNU General Public License v3.0 or later (`GPL-3.0-or-later`)**. See [LICENSE](./LICENSE).
