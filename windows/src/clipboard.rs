//! The clipboard, for plugins (the passwords plugin copies passwords).
//! On Windows what's copied is marked to stay out of the clipboard's
//! history, the cloud clipboard and clipboard watchers, and is cleared
//! after 45 seconds if it's still there.

#[cfg(windows)]
pub fn set(text: &str) {
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardSequenceNumber, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
    };
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    use windows_sys::Win32::System::Ole::CF_UNICODETEXT;

    unsafe fn put(format: u32, bytes: &[u8]) {
        unsafe {
            let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
            if h.is_null() {
                return;
            }
            let p = GlobalLock(h) as *mut u8;
            if p.is_null() {
                GlobalFree(h);
                return;
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
            GlobalUnlock(h);
            if SetClipboardData(format, h).is_null() {
                GlobalFree(h);
            }
        }
    }
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    let text_bytes: Vec<u8> = wide(text).iter().flat_map(|c| c.to_le_bytes()).collect();
    let sequence = unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return;
        }
        EmptyClipboard();
        put(CF_UNICODETEXT as u32, &text_bytes);
        for (name, value) in [
            ("ExcludeClipboardContentFromMonitorProcessing", 0u32),
            ("CanIncludeInClipboardHistory", 0u32),
            ("CanUploadToCloudClipboard", 0u32),
        ] {
            let format = RegisterClipboardFormatW(wide(name).as_ptr());
            if format != 0 {
                put(format, &value.to_le_bytes());
            }
        }
        CloseClipboard();
        GetClipboardSequenceNumber()
    };
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(45));
        unsafe {
            // Only if nothing else was copied since.
            if GetClipboardSequenceNumber() == sequence && OpenClipboard(std::ptr::null_mut()) != 0 {
                EmptyClipboard();
                CloseClipboard();
            }
        }
    });
}

#[cfg(not(windows))]
pub fn set(_text: &str) {}
