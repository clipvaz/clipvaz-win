//! Per-session single-instance mutex and graceful stop event on Windows.
//! The `Local\` kernel namespace isolates instances per logon session.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;

use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, OpenEventW, SetEvent,
};

#[derive(Debug, PartialEq, Eq)]
pub enum InstanceError {
    AlreadyRunning,
    InvalidName,
    OsError(u32),
}

pub struct InstanceGuard {
    mutex: HANDLE,
    stop_event: HANDLE,
}

impl InstanceGuard {
    /// Acquires the single-instance mutex and creates a manual-reset stop event.
    /// Returns `AlreadyRunning` without altering the active daemon.
    pub fn acquire(name: &str) -> Result<Self, InstanceError> {
        let mutex_name = wide_name("Local\\clipvaz-daemon-", name)?;
        let event_name = wide_name("Local\\clipvaz-daemon-stop-", name)?;

        // SAFETY: Both names are NUL-terminated UTF-16 buffers valid for the call.
        let mutex = unsafe { CreateMutexW(std::ptr::null(), 0, mutex_name.as_ptr()) };
        if mutex.is_null() {
            return Err(InstanceError::OsError(unsafe { GetLastError() }));
        }
        let last_err = unsafe { GetLastError() };
        if last_err == ERROR_ALREADY_EXISTS {
            unsafe { CloseHandle(mutex) };
            return Err(InstanceError::AlreadyRunning);
        }

        // SAFETY: Manual-reset, initially non-signaled event for orderly shutdown.
        let stop_event = unsafe { CreateEventW(std::ptr::null(), 1, 0, event_name.as_ptr()) };
        if stop_event.is_null() {
            let err = unsafe { GetLastError() };
            unsafe { CloseHandle(mutex) };
            return Err(InstanceError::OsError(err));
        }

        Ok(Self { mutex, stop_event })
    }

    /// Blocks until the stop event is signaled.
    #[cfg(test)]
    pub fn wait_for_stop(&self) -> Result<(), InstanceError> {
        use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
        use windows_sys::Win32::System::Threading::{INFINITE, WaitForSingleObject};
        // SAFETY: `self.stop_event` is an owned valid event handle.
        let result = unsafe { WaitForSingleObject(self.stop_event, INFINITE) };
        if result == WAIT_OBJECT_0 {
            return Ok(());
        }
        Err(InstanceError::OsError(unsafe { GetLastError() }))
    }

    /// Exposes the borrowed stop event handle for `WaitForMultipleObjects`.
    pub fn stop_event(&self) -> HANDLE {
        self.stop_event
    }

    /// Signals an already-running daemon instance to exit gracefully.
    pub fn signal_stop(name: &str) -> Result<(), InstanceError> {
        let event_name = wide_name("Local\\clipvaz-daemon-stop-", name)?;
        // SAFETY: `event_name` is NUL-terminated UTF-16; handle is closed before return.
        let handle = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, event_name.as_ptr()) };
        if handle.is_null() {
            return Err(InstanceError::OsError(unsafe { GetLastError() }));
        }
        let ok = unsafe { SetEvent(handle) };
        let err = if ok == 0 {
            Some(unsafe { GetLastError() })
        } else {
            None
        };
        unsafe { CloseHandle(handle) };
        match err {
            Some(code) => Err(InstanceError::OsError(code)),
            None => Ok(()),
        }
    }
}

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        // SAFETY: Both handles are uniquely owned by this guard.
        unsafe {
            CloseHandle(self.stop_event);
            CloseHandle(self.mutex);
        }
    }
}

fn wide_name(prefix: &str, name: &str) -> Result<Vec<u16>, InstanceError> {
    if name.is_empty()
        || name.len() > 64
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(InstanceError::InvalidName);
    }
    let full = format!("{prefix}{name}");
    Ok(OsStr::new(&full)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn unique_name(tag: &str) -> String {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        format!("test-{tag}-{}-{id}", std::process::id())
    }

    #[test]
    fn rejects_second_instance_and_allows_reacquire_after_drop() {
        let name = unique_name("single");
        let first = InstanceGuard::acquire(&name).expect("first instance");
        assert!(matches!(
            InstanceGuard::acquire(&name),
            Err(InstanceError::AlreadyRunning)
        ));
        drop(first);
        let reacquired = InstanceGuard::acquire(&name).expect("reacquire after drop");
        drop(reacquired);
    }

    #[test]
    fn stop_event_wakes_running_instance() {
        let name = unique_name("stop");
        let guard = InstanceGuard::acquire(&name).expect("instance");
        InstanceGuard::signal_stop(&name).expect("signal stop");
        guard.wait_for_stop().expect("wait returns immediately");
    }

    #[test]
    fn rejects_invalid_instance_name() {
        assert_eq!(
            InstanceGuard::acquire("").err(),
            Some(InstanceError::InvalidName)
        );
        assert_eq!(
            InstanceGuard::acquire(r"bad\name").err(),
            Some(InstanceError::InvalidName)
        );
    }
}
