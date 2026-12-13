//! Headless domain engine for `imgpui`.
//!
//! Strictly free of GPUI / windowing dependencies (`REQ-ARCH-001`) so every
//! domain invariant, math model, and file/network contract is unit-testable
//! under `cargo test -p imgpui-core` in headless CI.

pub mod actions;
pub mod animation;
pub mod cache;
pub mod config;
pub mod decode;
pub mod error;
pub mod file_ops;
pub mod folder;
pub mod formatters;
pub mod network;
pub mod platform;
pub mod slideshow;
pub mod viewport;
