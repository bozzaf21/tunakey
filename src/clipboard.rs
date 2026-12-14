use std::ptr::copy_nonoverlapping;
use std::thread;
use std::time::Duration;
use windows_sys::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData,
    GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};
use windows_sys::Win32::System::Ole::{
    CF_BITMAP, CF_DIB, CF_DIBV5, CF_ENHMETAFILE, CF_GDIOBJFIRST, CF_GDIOBJLAST, CF_HDROP,
    CF_LOCALE, CF_METAFILEPICT, CF_OEMTEXT, CF_OWNERDISPLAY, CF_PALETTE, CF_PRIVATEFIRST,
    CF_PRIVATELAST, CF_TEXT, CF_UNICODETEXT,
};

const OPEN_CLIPBOARD_RETRIES: usize = 10;
const OPEN_CLIPBOARD_DELAY_MS: u64 = 10;

/// RAII clipboard lock guaranteeing `CloseClipboard()` on every exit path.
pub struct ClipboardGuard;

impl ClipboardGuard {
    pub fn open(hwnd: HWND) -> Result<Self, String> {
        for attempt in 0..OPEN_CLIPBOARD_RETRIES {
            let ok = unsafe { OpenClipboard(hwnd) };
            if ok != 0 {
                return Ok(Self);
            }
            if attempt + 1 < OPEN_CLIPBOARD_RETRIES {
                thread::sleep(Duration::from_millis(OPEN_CLIPBOARD_DELAY_MS));
            }
        }
        Err("Failed to open clipboard after 10 attempts".to_string())
    }
}

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        unsafe {
            CloseClipboard();
        }
    }
}

struct GlobalLockGuard {
    handle: HGLOBAL,
    ptr: *mut core::ffi::c_void,
}

impl GlobalLockGuard {
    unsafe fn lock(handle: HGLOBAL) -> Option<Self> {
        if handle.is_null() {
            return None;
        }
        let ptr = GlobalLock(handle);
        if ptr.is_null() {
            return None;
        }
        Some(Self { handle, ptr })
    }
}

impl Drop for GlobalLockGuard {
    fn drop(&mut self) {
        unsafe {
            GlobalUnlock(self.handle);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedFormat {
    pub format: u32,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClipboardSnapshot {
    pub formats: Vec<SavedFormat>,
}

/// Returns true ONLY for HGLOBAL-backed clipboard formats that can be safely
/// duplicated via `GlobalSize` + `GlobalLock` + `memcpy`.
/// Explicitly skips GDI/metafile/owner-display/private handle formats.
pub fn is_hglobal_clipboard_format(format: u32) -> bool {
    if format == CF_BITMAP as u32
        || format == CF_ENHMETAFILE as u32
        || format == CF_METAFILEPICT as u32
        || format == CF_PALETTE as u32
        || format == CF_OWNERDISPLAY as u32
        || (CF_GDIOBJFIRST as u32..=CF_GDIOBJLAST as u32).contains(&format)
        || (CF_PRIVATEFIRST as u32..=CF_PRIVATELAST as u32).contains(&format)
    {
        return false;
    }

    if format == CF_UNICODETEXT as u32
        || format == CF_TEXT as u32
        || format == CF_OEMTEXT as u32
        || format == CF_DIB as u32
        || format == CF_DIBV5 as u32
        || format == CF_HDROP as u32
        || format == CF_LOCALE as u32
    {
        return true;
    }

    // Registered clipboard formats (0xC000..=0xFFFF) are HGLOBAL-backed when GlobalSize > 0.
    (0xC000..=0xFFFF).contains(&format)
}

pub fn sequence_number() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

pub fn capture_snapshot(hwnd: HWND) -> Result<ClipboardSnapshot, String> {
    let _guard = ClipboardGuard::open(hwnd)?;
    let mut formats = Vec::new();
    let mut fmt = unsafe { EnumClipboardFormats(0) };

    while fmt != 0 {
        if is_hglobal_clipboard_format(fmt) {
            let handle: HANDLE = unsafe { GetClipboardData(fmt) };
            if !handle.is_null() {
                let size = unsafe { GlobalSize(handle as HGLOBAL) };
                if size > 0 {
                    if let Some(lock) = unsafe { GlobalLockGuard::lock(handle as HGLOBAL) } {
                        let bytes =
                            unsafe { std::slice::from_raw_parts(lock.ptr as *const u8, size) };
                        formats.push(SavedFormat {
                            format: fmt,
                            data: bytes.to_vec(),
                        });
                    }
                }
            }
        }
        fmt = unsafe { EnumClipboardFormats(fmt) };
    }

    Ok(ClipboardSnapshot { formats })
}

pub fn restore_snapshot(hwnd: HWND, snapshot: &ClipboardSnapshot) -> Result<(), String> {
    let _guard = ClipboardGuard::open(hwnd)?;
    if unsafe { EmptyClipboard() } == 0 {
        return Err("EmptyClipboard failed during restore".to_string());
    }

    for item in &snapshot.formats {
        if item.data.is_empty() {
            continue;
        }
        let hmem = unsafe { GlobalAlloc(GMEM_MOVEABLE, item.data.len()) };
        if hmem.is_null() {
            continue;
        }

        let locked_ok = if let Some(lock) = unsafe { GlobalLockGuard::lock(hmem) } {
            unsafe {
                copy_nonoverlapping(item.data.as_ptr(), lock.ptr as *mut u8, item.data.len());
            }
            true
        } else {
            false
        };

        if !locked_ok {
            unsafe {
                GlobalFree(hmem);
            }
            continue;
        }

        let res = unsafe { SetClipboardData(item.format, hmem as HANDLE) };
        if res.is_null() {
            // System only takes ownership when SetClipboardData succeeds.
            unsafe {
                GlobalFree(hmem);
            }
        }
    }

    Ok(())
}

pub fn read_unicode_text(hwnd: HWND) -> Result<Option<String>, String> {
    let _guard = ClipboardGuard::open(hwnd)?;
    if unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT as u32) } == 0 {
        return Ok(None);
    }

    let handle = unsafe { GetClipboardData(CF_UNICODETEXT as u32) };
    if handle.is_null() {
        return Ok(None);
    }

    let size = unsafe { GlobalSize(handle as HGLOBAL) };
    if size < 2 {
        return Ok(Some(String::new()));
    }

    let Some(lock) = (unsafe { GlobalLockGuard::lock(handle as HGLOBAL) }) else {
        return Err("GlobalLock failed reading CF_UNICODETEXT".to_string());
    };

    let max_u16 = size / 2;
    let slice = unsafe { std::slice::from_raw_parts(lock.ptr as *const u16, max_u16) };
    let nul_pos = slice.iter().position(|&ch| ch == 0).unwrap_or(slice.len());
    Ok(Some(String::from_utf16_lossy(&slice[..nul_pos])))
}

pub fn write_unicode_text(hwnd: HWND, text: &str) -> Result<(), String> {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let byte_len = wide.len() * std::mem::size_of::<u16>();

    let _guard = ClipboardGuard::open(hwnd)?;
    if unsafe { EmptyClipboard() } == 0 {
        return Err("EmptyClipboard failed before writing text".to_string());
    }

    let hmem = unsafe { GlobalAlloc(GMEM_MOVEABLE, byte_len) };
    if hmem.is_null() {
        return Err("GlobalAlloc failed writing CF_UNICODETEXT".to_string());
    }

    let copied = if let Some(lock) = unsafe { GlobalLockGuard::lock(hmem) } {
        unsafe {
            copy_nonoverlapping(wide.as_ptr() as *const u8, lock.ptr as *mut u8, byte_len);
        }
        true
    } else {
        false
    };

    if !copied {
        unsafe {
            GlobalFree(hmem);
        }
        return Err("GlobalLock failed writing CF_UNICODETEXT".to_string());
    }

    let res = unsafe { SetClipboardData(CF_UNICODETEXT as u32, hmem as HANDLE) };
    if res.is_null() {
        unsafe {
            GlobalFree(hmem);
        }
        return Err("SetClipboardData(CF_UNICODETEXT) failed".to_string());
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hglobal_filter_allows_standard_and_registered_formats() {
        assert!(is_hglobal_clipboard_format(CF_UNICODETEXT as u32));
        assert!(is_hglobal_clipboard_format(CF_TEXT as u32));
        assert!(is_hglobal_clipboard_format(CF_OEMTEXT as u32));
        assert!(is_hglobal_clipboard_format(CF_DIB as u32));
        assert!(is_hglobal_clipboard_format(CF_DIBV5 as u32));
        assert!(is_hglobal_clipboard_format(CF_HDROP as u32));
        assert!(is_hglobal_clipboard_format(CF_LOCALE as u32));
        assert!(is_hglobal_clipboard_format(0xC000));
        assert!(is_hglobal_clipboard_format(0xC123));
        assert!(is_hglobal_clipboard_format(0xFFFF));
    }

    #[test]
    fn hglobal_filter_rejects_gdi_owner_and_private_formats() {
        assert!(!is_hglobal_clipboard_format(CF_BITMAP as u32));
        assert!(!is_hglobal_clipboard_format(CF_ENHMETAFILE as u32));
        assert!(!is_hglobal_clipboard_format(CF_METAFILEPICT as u32));
        assert!(!is_hglobal_clipboard_format(CF_PALETTE as u32));
        assert!(!is_hglobal_clipboard_format(CF_OWNERDISPLAY as u32));
        assert!(!is_hglobal_clipboard_format(CF_GDIOBJFIRST as u32));
        assert!(!is_hglobal_clipboard_format(CF_GDIOBJLAST as u32));
        assert!(!is_hglobal_clipboard_format(CF_PRIVATEFIRST as u32));
        assert!(!is_hglobal_clipboard_format(CF_PRIVATELAST as u32));
        assert!(!is_hglobal_clipboard_format(0x10000));
    }
}
