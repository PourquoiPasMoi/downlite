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

/// The Explorer-style "Select folder" dialog (IFileOpenDialog with
/// FOS_PICKFOLDERS), opened at `start` when that folder exists. Returns the
/// chosen folder, or `None` when cancelled. Blocks: call it off the UI thread.
///
/// windows-sys has no COM wrappers, so the two interfaces are called through
/// their vtables by slot number (the order in shobjidl_core.h).
#[cfg(windows)]
pub fn pick_folder(owner: isize, title: &str, start: &str) -> Result<Option<PathBuf>, String> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::core::GUID;
    use windows_sys::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
        COINIT_DISABLE_OLE1DDE,
    };
    use windows_sys::Win32::UI::Shell::SHCreateItemFromParsingName;

    const CLSID_FILE_OPEN_DIALOG: GUID = GUID::from_u128(0xdc1c5a9c_e88a_4dde_a5a1_60f82a20aef7);
    const IID_IFILE_OPEN_DIALOG: GUID = GUID::from_u128(0xd57c7288_d4ad_4768_be02_9d969532d960);
    const IID_ISHELL_ITEM: GUID = GUID::from_u128(0x43826d1e_e718_42ee_bc55_a1e261c37bfe);
    const FOS_PICKFOLDERS: u32 = 0x20;
    const FOS_FORCEFILESYSTEM: u32 = 0x40;
    const FOS_PATHMUSTEXIST: u32 = 0x800;
    const SIGDN_FILESYSPATH: i32 = 0x8005_8000u32 as i32;
    const ERROR_CANCELLED_HR: i32 = 0x8007_04C7u32 as i32;

    type Vtbl = *const *const c_void;
    type Release = unsafe extern "system" fn(*mut c_void) -> u32;
    type Show = unsafe extern "system" fn(*mut c_void, isize) -> i32;
    type GetU32 = unsafe extern "system" fn(*mut c_void, *mut u32) -> i32;
    type SetU32 = unsafe extern "system" fn(*mut c_void, u32) -> i32;
    type SetItem = unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32;
    type SetStr = unsafe extern "system" fn(*mut c_void, *const u16) -> i32;
    type GetItem = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> i32;
    type DisplayName = unsafe extern "system" fn(*mut c_void, i32, *mut *mut u16) -> i32;

    // SAFETY: `obj` is a live COM object; slot `n` of its vtable has type F.
    unsafe fn slot<F: Copy>(obj: *mut c_void, n: usize) -> F {
        let vtbl = *(obj as *const Vtbl);
        std::mem::transmute_copy(&*vtbl.add(n))
    }
    unsafe fn release(obj: *mut c_void) {
        if !obj.is_null() {
            slot::<Release>(obj, 2)(obj);
        }
    }
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    // SAFETY: COM is initialised for this thread for the whole call, every
    // object is released once, and strings outlive the calls that use them.
    unsafe {
        let init = CoInitializeEx(std::ptr::null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32);
        let result = (|| {
            let mut dlg: *mut c_void = std::ptr::null_mut();
            let hr = CoCreateInstance(&CLSID_FILE_OPEN_DIALOG, std::ptr::null_mut(), CLSCTX_INPROC_SERVER, &IID_IFILE_OPEN_DIALOG, &mut dlg);
            if hr < 0 || dlg.is_null() {
                return Err(format!("The folder dialog could not open (0x{:08X})", hr as u32));
            }
            let mut opts = 0u32;
            slot::<GetU32>(dlg, 10)(dlg, &mut opts);
            slot::<SetU32>(dlg, 9)(dlg, opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST);
            let t = wide(title);
            slot::<SetStr>(dlg, 17)(dlg, t.as_ptr());
            if !start.is_empty() && std::path::Path::new(start).is_dir() {
                let s = wide(start);
                let mut item: *mut c_void = std::ptr::null_mut();
                if SHCreateItemFromParsingName(s.as_ptr(), std::ptr::null_mut(), &IID_ISHELL_ITEM, &mut item) >= 0 {
                    slot::<SetItem>(dlg, 12)(dlg, item); // SetFolder
                    release(item);
                }
            }
            let hr = slot::<Show>(dlg, 3)(dlg, owner);
            if hr == ERROR_CANCELLED_HR {
                release(dlg);
                return Ok(None);
            }
            if hr < 0 {
                release(dlg);
                return Err(format!("The folder dialog failed (0x{:08X})", hr as u32));
            }
            let mut item: *mut c_void = std::ptr::null_mut();
            let hr = slot::<GetItem>(dlg, 20)(dlg, &mut item); // GetResult
            release(dlg);
            if hr < 0 || item.is_null() {
                return Err(format!("The folder dialog gave no folder (0x{:08X})", hr as u32));
            }
            let mut name: *mut u16 = std::ptr::null_mut();
            let hr = slot::<DisplayName>(item, 5)(item, SIGDN_FILESYSPATH, &mut name);
            release(item);
            if hr < 0 || name.is_null() {
                return Err("That folder is not on a drive DownLite can save to".into());
            }
            let len = (0..).take_while(|&i| *name.add(i) != 0).count();
            let path = PathBuf::from(std::ffi::OsString::from_wide(std::slice::from_raw_parts(name, len)));
            CoTaskMemFree(name as *const c_void);
            Ok(Some(path))
        })();
        if init >= 0 {
            CoUninitialize();
        }
        result
    }
}

#[cfg(not(windows))]
pub fn pick_folder(_owner: isize, _title: &str, _start: &str) -> Result<Option<PathBuf>, String> {
    Err("Folder dialogs are only available on Windows".into())
}

#[cfg(not(windows))]
pub fn pick_exe(_owner: isize, _title: &str) -> Result<Option<PathBuf>, String> {
    Err("File dialogs are only available on Windows".into())
}

#[cfg(not(windows))]
pub fn pick_file(_owner: isize, _save: bool, _title: &str, _default_name: &str) -> Result<Option<PathBuf>, String> {
    Err("File dialogs are only available on Windows".into())
}
