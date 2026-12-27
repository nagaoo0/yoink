//! deleting a file to the Windows Recycle Bin; if Windows cannot recycle it, it stays

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows_sys::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoUninitialize,
};
use windows_sys::Win32::UI::Shell::SHCreateItemFromParsingName;
use windows_sys::core::{GUID, HRESULT};

const CLSID_FILE_OPERATION: GUID = GUID::from_u128(0x3ad05575_8857_4850_9277_11b85bdb8e09);
const IID_IFILE_OPERATION: GUID = GUID::from_u128(0x947aab5f_0a5c_4c13_b4d6_4bf7836fc9f8);
const IID_ISHELL_ITEM: GUID = GUID::from_u128(0x43826d1e_e718_42ee_bc55_a1e261c37bfe);

const FOF_SILENT: u32 = 0x0004;
const FOF_NOCONFIRMATION: u32 = 0x0010;
const FOF_NOERRORUI: u32 = 0x0400;
const FOFX_RECYCLEONDELETE: u32 = 0x0008_0000;
const FOFX_EARLYFAILURE: u32 = 0x0010_0000;

#[repr(C)]
struct UnknownVtbl {
    query_interface:
        unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

#[repr(C)]
struct FileOperationVtbl {
    query_interface:
        unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    advise: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut u32) -> HRESULT,
    unadvise: unsafe extern "system" fn(*mut c_void, u32) -> HRESULT,
    set_operation_flags: unsafe extern "system" fn(*mut c_void, u32) -> HRESULT,
    set_progress_message: unsafe extern "system" fn(*mut c_void, *const u16) -> HRESULT,
    set_progress_dialog: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
    set_properties: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
    set_owner_window: unsafe extern "system" fn(*mut c_void, isize) -> HRESULT,
    apply_properties_to_item: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
    apply_properties_to_items: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
    rename_item:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *const u16, *mut c_void) -> HRESULT,
    rename_items: unsafe extern "system" fn(*mut c_void, *mut c_void, *const u16) -> HRESULT,
    move_item: unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        *mut c_void,
        *const u16,
        *mut c_void,
    ) -> HRESULT,
    move_items: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> HRESULT,
    copy_item: unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        *mut c_void,
        *const u16,
        *mut c_void,
    ) -> HRESULT,
    copy_items: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> HRESULT,
    delete_item: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> HRESULT,
    delete_items: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> HRESULT,
    new_item:
        unsafe extern "system" fn(*mut c_void, *const u16, u32, *const u16, *mut c_void) -> HRESULT,
    perform_operations: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    get_any_operations_aborted: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT,
}

/// puts one file or folder in the Recycle Bin. refuses to delete permanently
pub fn delete_to_recycle_bin(path: &str) -> Result<(), String> {
    if !Path::new(path).exists() {
        return Err("it is already gone".into());
    }
    let mut initialized = false;
    // SAFETY: standard COM initialization on the calling thread
    let hr = unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) };
    if hr >= 0 {
        initialized = true;
    } else if hr != 0x8001_0106u32 as i32 {
        // RPC_E_CHANGED_MODE means COM is already usable on this thread
        return Err(format!("Windows could not start the delete ({hr:#x})"));
    }
    let result = delete_inner(path);
    if initialized {
        // SAFETY: balances the successful CoInitializeEx above
        unsafe { CoUninitialize() };
    }
    result
}

fn delete_inner(path: &str) -> Result<(), String> {
    let mut operation: *mut c_void = std::ptr::null_mut();
    // SAFETY: all pointers are valid and COM is initialized
    let hr = unsafe {
        CoCreateInstance(
            &CLSID_FILE_OPERATION,
            std::ptr::null_mut(),
            CLSCTX_INPROC_SERVER,
            &IID_IFILE_OPERATION,
            &mut operation,
        )
    };
    if hr < 0 || operation.is_null() {
        return Err(format!(
            "Windows could not start the recycle operation ({hr:#x})"
        ));
    }
    // SAFETY: operation is a live IFileOperation
    let vtbl = unsafe { *(operation as *const *const FileOperationVtbl) };
    let result = (|| -> Result<(), String> {
        // SAFETY: vtbl comes from the live object
        let hr = unsafe {
            ((*vtbl).set_operation_flags)(
                operation,
                FOF_SILENT
                    | FOF_NOCONFIRMATION
                    | FOF_NOERRORUI
                    | FOFX_RECYCLEONDELETE
                    | FOFX_EARLYFAILURE,
            )
        };
        if hr < 0 {
            return Err(format!("Windows refused the recycle flags ({hr:#x})"));
        }
        let wide: Vec<u16> = std::ffi::OsStr::new(path)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut item: *mut c_void = std::ptr::null_mut();
        // SAFETY: wide is null terminated and item receives an IShellItem
        let hr = unsafe {
            SHCreateItemFromParsingName(
                wide.as_ptr(),
                std::ptr::null_mut(),
                &IID_ISHELL_ITEM,
                &mut item,
            )
        };
        if hr < 0 || item.is_null() {
            return Err(format!("Windows cannot find a shell item for it ({hr:#x})"));
        }
        // SAFETY: item is a live IShellItem
        let item_vtbl = unsafe { *(item as *const *const UnknownVtbl) };
        // SAFETY: vtbl comes from the live operation
        let queued = unsafe { ((*vtbl).delete_item)(operation, item, std::ptr::null_mut()) };
        // SAFETY: balances the reference held by item
        unsafe { ((*item_vtbl).release)(item) };
        if queued < 0 {
            return Err(format!(
                "Windows refused to queue it for the Recycle Bin ({queued:#x})"
            ));
        }
        // SAFETY: vtbl comes from the live operation
        let hr = unsafe { ((*vtbl).perform_operations)(operation) };
        if hr < 0 {
            return Err(format!(
                "Windows could not put it in the Recycle Bin ({hr:#x})"
            ));
        }
        let mut aborted = 0i32;
        // SAFETY: operation is live
        let hr = unsafe { ((*vtbl).get_any_operations_aborted)(operation, &mut aborted) };
        if hr < 0 || aborted != 0 {
            return Err("Windows stopped before putting it in the Recycle Bin".into());
        }
        if Path::new(path).exists() {
            return Err("Windows left it where it was".into());
        }
        Ok(())
    })();
    // SAFETY: balances the reference from CoCreateInstance
    unsafe { ((*vtbl).release)(operation) };
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    /// not run by default: it puts a file in the real Recycle Bin
    #[test]
    #[ignore = "puts a file in the real Recycle Bin"]
    fn a_throwaway_file_goes_to_the_recycle_bin() {
        let file =
            std::env::temp_dir().join(format!("yoink-recycle-test-{}.txt", std::process::id()));
        std::fs::write(&file, "throwaway").unwrap();
        let path = file.to_string_lossy().into_owned();
        delete_to_recycle_bin(&path).unwrap();
        assert!(!file.exists());
    }
}
