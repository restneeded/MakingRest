//! `.lnk` shortcuts, created with `IShellLinkW` (no PowerShell dependency).

use makingrest_wbcore::TypedFailure;
use std::path::Path;

/// Creates a shortcut at `lnk` pointing at `target` with `args`.
pub fn create_shortcut(
    lnk: &Path,
    target: &Path,
    args: &str,
    description: &str,
) -> Result<(), TypedFailure> {
    if let Some(parent) = lnk.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            TypedFailure::new(
                "ShortcutFailed",
                format!("could not create {}: {e}", parent.display()),
                "check that the Start Menu and Startup folders are writable",
            )
        })?;
    }
    #[cfg(windows)]
    {
        use windows::Win32::System::Com::{
            CLSCTX_INPROC_SERVER, CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile,
        };
        use windows::Win32::UI::Shell::IShellLinkW;
        use windows::core::{GUID, Interface, PCWSTR};
        // CLSID_ShellLink {00021401-0000-0000-C000-000000000046}
        let clsid = GUID::from_u128(0x0002_1401_0000_0000_c000_0000_0000_0046);
        let init =
            unsafe { CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) };
        let need_uninit = init.is_ok();
        let result = (|| -> windows::core::Result<()> {
            let link: IShellLinkW =
                unsafe { CoCreateInstance(&clsid, None, CLSCTX_INPROC_SERVER) }?;
            let target_w = wide(&target.to_string_lossy());
            unsafe { link.SetPath(PCWSTR(target_w.as_ptr())) }?;
            let args_w = wide(args);
            unsafe { link.SetArguments(PCWSTR(args_w.as_ptr())) }?;
            let desc_w = wide(description);
            unsafe { link.SetDescription(PCWSTR(desc_w.as_ptr())) }?;
            let persist: IPersistFile = link.cast()?;
            let lnk_w = wide(&lnk.to_string_lossy());
            unsafe { persist.Save(PCWSTR(lnk_w.as_ptr()), true) }?;
            Ok(())
        })();
        if need_uninit {
            unsafe { CoUninitialize() };
        }
        result.map_err(|e| {
            TypedFailure::new(
                "ShortcutFailed",
                format!("could not create shortcut {}: {e}", lnk.display()),
                "check that the destination folder is writable",
            )
        })
    }
    #[cfg(not(windows))]
    {
        // Non-Windows test hosts get a small deterministic placeholder file.
        std::fs::write(
            lnk,
            format!(
                "target={}\nargs={}\ndescription={description}\n",
                target.display(),
                args
            ),
        )
        .map_err(|e| {
            TypedFailure::new(
                "ShortcutFailed",
                format!("could not write {}: {e}", lnk.display()),
                "check that the destination folder is writable",
            )
        })
    }
}

#[cfg(windows)]
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}
