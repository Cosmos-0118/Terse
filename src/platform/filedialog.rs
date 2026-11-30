//! The standard "Open file" dialog.

use std::path::PathBuf;

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH};
use windows_core::{HSTRING, PCWSTR};

/// Asks for one file. `filter` is `(label, "*.png;*.jpg")`. `None` when cancelled or on error.
pub fn pick_file(owner: isize, title: &str, filter: (&str, &str)) -> Option<PathBuf> {
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let name = HSTRING::from(filter.0);
        let spec = HSTRING::from(filter.1);
        let all_name = HSTRING::from("All files");
        let all_spec = HSTRING::from("*.*");
        let types = [
            COMDLG_FILTERSPEC { pszName: PCWSTR(name.as_ptr()), pszSpec: PCWSTR(spec.as_ptr()) },
            COMDLG_FILTERSPEC { pszName: PCWSTR(all_name.as_ptr()), pszSpec: PCWSTR(all_spec.as_ptr()) },
        ];
        dialog.SetFileTypes(&types).ok()?;
        dialog.SetTitle(&HSTRING::from(title)).ok()?;
        dialog.SetOptions(dialog.GetOptions().ok()? | FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM).ok()?;
        dialog.Show(Some(HWND(owner as *mut _))).ok()?;
        let item = dialog.GetResult().ok()?;
        let raw = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = PathBuf::from(raw.to_string().ok()?);
        CoTaskMemFree(Some(raw.0 as *const _));
        Some(path)
    }
}
