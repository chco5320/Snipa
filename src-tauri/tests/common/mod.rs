//! Shared helpers for integration tests that touch the real desktop.
#![allow(dead_code)]

use windows::core::w;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject, INFINITE};

/// Exclusive use of the physical desktop (cursor, foreground window, screen pixels) across every
/// test process on this machine. Hold the guard for the whole test: tests that create visible
/// windows, move the cursor, send input or assert on captured pixels would otherwise trample
/// each other when several test binaries run at once.
pub struct DesktopLock(HANDLE);

pub fn desktop_lock() -> DesktopLock {
    unsafe {
        let handle = CreateMutexW(None, false, w!("Local\\SnipaDesktopTestLock")).expect("create desktop test mutex");
        // WAIT_ABANDONED also grants ownership; either way we hold it now.
        WaitForSingleObject(handle, INFINITE);
        DesktopLock(handle)
    }
}

impl Drop for DesktopLock {
    fn drop(&mut self) {
        unsafe {
            let _ = ReleaseMutex(self.0);
            let _ = CloseHandle(self.0);
        }
    }
}
