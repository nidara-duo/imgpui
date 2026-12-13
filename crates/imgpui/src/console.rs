//! Console plumbing for the Windows GUI subsystem binary (`REQ-WIN-001`).
//!
//! The Windows build is linked as a `WINDOWS` subsystem executable so launching it from
//! Explorer or the Start menu shortcut never flashes an empty console window. Such a
//! process owns no console, so `--help`, `-V` and usage errors would be written to a
//! stream nobody reads. [`attach_parent_console`] re-attaches to the console of the shell
//! that started us, and only from those CLI-output paths: a normal GUI launch stays
//! detached from the terminal.

use std::os::windows::io::AsRawHandle;

use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_DISK, FILE_TYPE_PIPE, GetFileType};
use windows_sys::Win32::System::Console::{
    ATTACH_PARENT_PROCESS, AttachConsole, GetConsoleMode, GetStdHandle, STD_ERROR_HANDLE,
    STD_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle,
};

fn std_handle(stream: STD_HANDLE) -> Option<HANDLE> {
    let handle = unsafe { GetStdHandle(stream) };
    (!handle.is_null() && handle != INVALID_HANDLE_VALUE).then_some(handle)
}

/// `true` when the stream already accepts output — an attached console, or a file/pipe the
/// parent shell redirected us to.
fn writable(stream: STD_HANDLE) -> bool {
    let Some(handle) = std_handle(stream) else {
        return false;
    };
    let mut mode = 0;
    if unsafe { GetConsoleMode(handle, &mut mode) } != 0 {
        return true;
    }
    matches!(
        unsafe { GetFileType(handle) },
        FILE_TYPE_DISK | FILE_TYPE_PIPE
    )
}

fn rebind_to_console(stream: STD_HANDLE) {
    let Ok(console) = std::fs::OpenOptions::new().write(true).open("CONOUT$") else {
        return;
    };
    unsafe { SetStdHandle(stream, console.as_raw_handle() as HANDLE) };
    // `std` resolves the standard handles lazily; the handle has to outlive this call.
    std::mem::forget(console);
}

/// Re-binds `stdout`/`stderr` to the console of the starting shell.
///
/// No-op when that shell has no console (Explorer, Start menu) or when both streams are
/// redirected to a file or pipe.
pub fn attach_parent_console() {
    let pending = [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE].map(|stream| !writable(stream));
    if pending.iter().all(|pending| !pending) {
        return;
    }
    // Fails with `ERROR_ACCESS_DENIED` when the parent process has no console.
    if unsafe { AttachConsole(ATTACH_PARENT_PROCESS) } == 0 {
        return;
    }
    for (stream, pending) in [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE]
        .into_iter()
        .zip(pending)
    {
        // Handles inherited from the parent console become usable again by the attach
        // above; only streams that are still unbound need a fresh `CONOUT$` handle.
        if pending && !writable(stream) {
            rebind_to_console(stream);
        }
    }
}
