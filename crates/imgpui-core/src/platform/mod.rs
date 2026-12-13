//! OS platform abstractions (`01-architecture.md §5`).

use std::path::Path;

/// Platform capability flags evaluated at startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlatformCapabilities {
    /// `false` on Linux Wayland where client-requested always-on-top is forbidden (`REQ-WIN-012`).
    pub supports_always_on_top: bool,
}

impl PlatformCapabilities {
    pub fn detect() -> Self {
        #[cfg(target_os = "linux")]
        {
            let is_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some()
                && std::env::var("XDG_SESSION_TYPE")
                    .map(|s| s.eq_ignore_ascii_case("wayland"))
                    .unwrap_or(true);
            Self {
                supports_always_on_top: !is_wayland,
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            Self {
                supports_always_on_top: true,
            }
        }
    }
}

/// Returns `true` if `path` is hidden according to OS conventions (`REQ-CORE-024`):
/// - Windows: `FILE_ATTRIBUTE_HIDDEN` (`0x2`)
/// - Unix/Linux: filename starts with `.`
pub fn is_hidden_file(path: &Path) -> bool {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
        if let Ok(meta) = std::fs::metadata(path) {
            return (meta.file_attributes() & FILE_ATTRIBUTE_HIDDEN) != 0;
        }
        false
    }
    #[cfg(not(target_os = "windows"))]
    {
        path.file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|name| name.starts_with('.'))
    }
}

/// Checks whether OS process `pid` is currently alive (`01-architecture.md §5`, `REQ-NET-003`).
pub fn is_process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    if pid == std::process::id() {
        return true;
    }

    #[cfg(target_os = "windows")]
    {
        win32_is_process_alive(pid)
    }
    #[cfg(target_os = "linux")]
    {
        Path::new("/proc").join(pid.to_string()).exists()
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        let _ = pid;
        false
    }
}

#[cfg(target_os = "windows")]
fn win32_is_process_alive(pid: u32) -> bool {
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const STILL_ACTIVE: u32 = 259;

    unsafe extern "system" {
        fn OpenProcess(
            desired_access: u32,
            inherit_handle: i32,
            process_id: u32,
        ) -> *mut core::ffi::c_void;
        fn GetExitCodeProcess(process: *mut core::ffi::c_void, exit_code: *mut u32) -> i32;
        fn CloseHandle(object: *mut core::ffi::c_void) -> i32;
    }

    // SAFETY: Standard Win32 handle lifecycle; non-null handle is closed before returning.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return false;
        }
        let mut exit_code: u32 = 0;
        let ok = GetExitCodeProcess(handle, &mut exit_code);
        CloseHandle(handle);
        ok != 0 && exit_code == STILL_ACTIVE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_process_is_reported_alive() {
        assert!(is_process_alive(std::process::id()));
        assert!(!is_process_alive(0));
    }
}
