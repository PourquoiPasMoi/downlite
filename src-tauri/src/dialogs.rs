//! Native Windows "Open" and "Save as" dialogs (comdlg32), without an extra crate.

use std::path::PathBuf;

/// Show the dialog and return the chosen file, or `None` when it was
/// cancelled. Blocks until the dialog closes, so call it off the UI thread.
/// `owner` is the window handle the dialog belongs to (0 for none).
#[cfg(windows)]
pub fn pick_file(owner: isize, save: bool, title: &str, default_name: &str) -> Result<Option<PathBuf>, String> {
    pick(owner, save, title, default_name, ["DownLite backup (*.json)", "*.json"], "json")
}

/// "Open" for a program file (yt-dlp.exe).
#[cfg(windows)]
pub fn pick_exe(owner: isize, title: &str) -> Result<Option<PathBuf>, String> {
    pick(owner, false, title, "", ["Programs (*.exe)", "*.exe"], "exe")
}

#[cfg(windows)]
fn pick(owner: isize, save: bool, title: &str, default_name: &str, kind: [&str; 2], def_ext: &str) -> Result<Option<PathBuf>, String> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::UI::Controls::Dialogs::{
        CommDlgExtendedError, GetOpenFileNameW, GetSaveFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY,
        OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    // "JSON files\0*.json\0All files\0*.*\0\0"
    let mut filter: Vec<u16> = Vec::new();
    for part in [kind[0], kind[1], "All files", "*.*"] {
        filter.extend(part.encode_utf16());
        filter.push(0);
    }
    filter.push(0);

    let mut file = vec![0u16; 2048];
    for (slot, ch) in file.iter_mut().zip(default_name.encode_utf16().take(260)) {
        *slot = ch;
    }
    let title = wide(title);
    let ext = wide(def_ext);

    // SAFETY: every pointer in the struct outlives the call, and the struct
    // is zero-initialised before the fields we use are set.
    unsafe {
        let mut ofn: OPENFILENAMEW = std::mem::zeroed();
        ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
        ofn.hwndOwner = owner as _;
        ofn.lpstrFilter = filter.as_ptr();
        ofn.nFilterIndex = 1;
        ofn.lpstrFile = file.as_mut_ptr();
        ofn.nMaxFile = file.len() as u32;
        ofn.lpstrTitle = title.as_ptr();
        ofn.lpstrDefExt = ext.as_ptr();
        ofn.Flags = OFN_EXPLORER
            | OFN_NOCHANGEDIR
            | OFN_HIDEREADONLY
            | OFN_PATHMUSTEXIST
            | if save { OFN_OVERWRITEPROMPT } else { OFN_FILEMUSTEXIST };
        let ok = if save { GetSaveFileNameW(&mut ofn) } else { GetOpenFileNameW(&mut ofn) };
        if ok == 0 {
            // 0 from CommDlgExtendedError means the person cancelled.
            return match CommDlgExtendedError() {
                0 => Ok(None),
                code => Err(format!("The file dialog failed (error {code})")),
            };
        }
    }
    let len = file.iter().position(|&c| c == 0).unwrap_or(file.len());
    Ok(Some(PathBuf::from(std::ffi::OsString::from_wide(&file[..len]))))
}

#[cfg(not(windows))]
pub fn pick_exe(_owner: isize, _title: &str) -> Result<Option<PathBuf>, String> {
    Err("File dialogs are only available on Windows".into())
}

#[cfg(not(windows))]
pub fn pick_file(_owner: isize, _save: bool, _title: &str, _default_name: &str) -> Result<Option<PathBuf>, String> {
    Err("File dialogs are only available on Windows".into())
}
