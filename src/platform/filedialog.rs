//! Standard Windows file/folder dialogs and shell-open helpers.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FOS_DONTADDTORECENT, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST,
    FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows_core::{HSTRING, PCWSTR};

/// Asks for one file. `filter` is `(label, "*.png;*.jpg")`. `None` when cancelled or on error.
pub fn pick_file(owner: isize, title: &str, filter: (&str, &str)) -> Option<PathBuf> {
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let name = HSTRING::from(filter.0);
        let spec = HSTRING::from(filter.1);
        let all_name = HSTRING::from("All files");
        let all_spec = HSTRING::from("*.*");
        let types = [
            COMDLG_FILTERSPEC {
                pszName: PCWSTR(name.as_ptr()),
                pszSpec: PCWSTR(spec.as_ptr()),
            },
            COMDLG_FILTERSPEC {
                pszName: PCWSTR(all_name.as_ptr()),
                pszSpec: PCWSTR(all_spec.as_ptr()),
            },
        ];
        dialog.SetFileTypes(&types).ok()?;
        dialog.SetTitle(&HSTRING::from(title)).ok()?;
        let mut opts = dialog.GetOptions().ok()? | FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM;
        if crate::model::storage::is_incognito() {
            opts |= FOS_DONTADDTORECENT;
        }
        dialog.SetOptions(opts).ok()?;
        dialog.Show(Some(HWND(owner as *mut _))).ok()?;
        let item = dialog.GetResult().ok()?;
        let raw = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = PathBuf::from(raw.to_string().ok()?);
        CoTaskMemFree(Some(raw.0 as *const _));
        Some(path)
    }
}

/// Asks for one filesystem folder. `None` when cancelled or on error.
pub fn pick_folder(owner: isize, title: &str) -> Option<PathBuf> {
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        dialog.SetTitle(&HSTRING::from(title)).ok()?;
        let mut opts = dialog.GetOptions().ok()?
            | FOS_PICKFOLDERS
            | FOS_PATHMUSTEXIST
            | FOS_FORCEFILESYSTEM;
        if crate::model::storage::is_incognito() {
            opts |= FOS_DONTADDTORECENT;
        }
        dialog.SetOptions(opts).ok()?;
        dialog.Show(Some(HWND(owner as *mut _))).ok()?;
        let item = dialog.GetResult().ok()?;
        let raw = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = PathBuf::from(raw.to_string().ok()?);
        CoTaskMemFree(Some(raw.0 as *const _));
        Some(path)
    }
}

/// Opens a file with its default Windows application.
pub fn open_file(path: &str) {
    if path.is_empty() || !Path::new(path).exists() {
        return;
    }
    let verb = HSTRING::from("open");
    let target = HSTRING::from(path);
    unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(target.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

/// Opens Windows Explorer with `path` selected (or its parent folder if the file is gone).
pub fn show_in_folder(path: &str) {
    let p = Path::new(path);
    if p.exists() {
        let safe = path.replace('"', "");
        let _ = std::process::Command::new("explorer")
            .raw_arg(format!("/select,\"{safe}\""))
            .spawn();
    } else if let Some(parent) = p.parent()
        && parent.exists()
    {
        let _ = std::process::Command::new("explorer").arg(parent).spawn();
    }
}

/// Opens a folder in Windows Explorer, creating it first if needed.
pub fn open_folder(path: &Path) {
    let _ = std::fs::create_dir_all(path);
    let _ = std::process::Command::new("explorer").arg(path).spawn();
}
