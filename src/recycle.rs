//! deleting a file to the Windows Recycle Bin; if Windows cannot recycle it, it stays

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use windows_sys::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetDriveTypeW, GetVolumeNameForVolumeMountPointW, GetVolumePathNameW,
};
use windows_sys::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoUninitialize,
};
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows_sys::Win32::UI::Shell::SHCreateItemFromParsingName;
use windows_sys::core::{GUID, HRESULT};

const CLSID_FILE_OPERATION: GUID = GUID::from_u128(0x3ad05575_8857_4850_9277_11b85bdb8e09);
const IID_IFILE_OPERATION: GUID = GUID::from_u128(0x947aab5f_0a5c_4c13_b4d6_4bf7836fc9f8);
const IID_ISHELL_ITEM: GUID = GUID::from_u128(0x43826d1e_e718_42ee_bc55_a1e261c37bfe);

const DRIVE_FIXED: u32 = 3;
const FOF_SILENT: u32 = 0x0004;
const FOF_NOCONFIRMATION: u32 = 0x0010;
const FOF_NOERRORUI: u32 = 0x0400;
const FOF_WANTNUKEWARNING: u32 = 0x4000;
const FOFX_RECYCLEONDELETE: u32 = 0x0008_0000;
const FOFX_EARLYFAILURE: u32 = 0x0010_0000;
const TSF_DELETE_RECYCLE_IF_POSSIBLE: u32 = 0x80;
const S_OK: HRESULT = 0;
const E_ABORT: HRESULT = 0x8000_4004u32 as i32;
const E_NOINTERFACE: HRESULT = 0x8000_4002u32 as i32;
const IID_IUNKNOWN: GUID = GUID::from_u128(0x00000000_0000_0000_c000_000000000046);
const IID_PROGRESS_SINK: GUID = GUID::from_u128(0x04b0f1a7_9490_44bc_96e1_4296a31252e2);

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

fn wide(text: &str) -> Vec<u16> {
    std::ffi::OsStr::new(text)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// bytes of a file, or of everything in a folder, not following links
pub fn disk_size(path: &Path) -> std::io::Result<u64> {
    let meta = path.symlink_metadata()?;
    if !meta.is_dir() {
        return Ok(meta.len());
    }
    let mut total = 0u64;
    for entry in std::fs::read_dir(path)? {
        total = total.saturating_add(disk_size(&entry?.path())?);
    }
    Ok(total)
}

/// what the Recycle Bin of the drive holding a path takes
struct Bin {
    max_mb: Option<u32>,
    off: bool,
    drive: u64,
    fixed: bool,
}

fn bin_of(path: &str) -> Bin {
    let path = wide(path);
    let mut root = vec![0u16; path.len() + 50];
    let mut bin = Bin {
        max_mb: None,
        off: false,
        drive: 0,
        fixed: false,
    };
    // SAFETY: terminated input, output with its length
    if unsafe { GetVolumePathNameW(path.as_ptr(), root.as_mut_ptr(), root.len() as u32) } == 0 {
        return bin;
    }
    // SAFETY: root is terminated
    let fixed = |root: &[u16]| unsafe { GetDriveTypeW(root.as_ptr()) } == DRIVE_FIXED;
    // SAFETY: root is terminated and drive outlives the call
    unsafe {
        GetDiskFreeSpaceExW(
            root.as_ptr(),
            std::ptr::null_mut(),
            &mut bin.drive,
            std::ptr::null_mut(),
        )
    };
    let mut volume = [0u16; 64];
    // SAFETY: as above
    if unsafe { GetVolumeNameForVolumeMountPointW(root.as_ptr(), volume.as_mut_ptr(), 64) } == 0 {
        // a network path has no volume name
        bin.fixed = fixed(&root);
        return bin;
    }
    // asked of the volume, so that a folder it is mounted on counts as what it is
    bin.fixed = fixed(&volume);
    let volume = String::from_utf16_lossy(&volume);
    let (Some(from), Some(to)) = (volume.find('{'), volume.find('}')) else {
        return bin;
    };
    let key = wide(&format!(
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{}",
        &volume[from..=to]
    ));
    let read = |name: &str| {
        let (mut value, mut size) = (0u32, 4u32);
        // SAFETY: terminated strings and a four byte buffer for a number
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                wide(name).as_ptr(),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                (&mut value as *mut u32).cast(),
                &mut size,
            )
        };
        (status == 0).then_some(value)
    };
    bin.max_mb = read("MaxCapacity");
    bin.off = read("NukeOnDelete").is_some_and(|v| v != 0);
    bin
}

/// without a setting for the drive, a twentieth of it
fn limit(max_mb: Option<u32>, drive: u64) -> u64 {
    max_mb.map_or(drive / 20, |mb| u64::from(mb) << 20)
}

fn check(size: u64, bin: &Bin) -> Result<(), String> {
    if !bin.fixed {
        return Err("it is not on a fixed drive, so it was left alone".into());
    }
    if bin.off {
        return Err("the Recycle Bin is off for this drive, so it was left alone".into());
    }
    if size > limit(bin.max_mb, bin.drive) {
        return Err("it is too big for the Recycle Bin, so it was left alone".into());
    }
    Ok(())
}

fn check_bin_size(path: &str) -> Result<(), String> {
    let size = disk_size(Path::new(path))
        .map_err(|e| format!("its size cannot be read ({e}), so it was left alone"))?;
    check(size, &bin_of(path))
}

type This = *mut c_void;
type Item = *mut c_void;
type Name = *const u16;

/// IFileOperationProgressSink, in the order of ShObjIdl_core.h
#[repr(C)]
struct SinkVtbl {
    unknown: UnknownVtbl,
    start_operations: unsafe extern "system" fn(This) -> HRESULT,
    finish_operations: unsafe extern "system" fn(This, HRESULT) -> HRESULT,
    pre_rename_item: unsafe extern "system" fn(This, u32, Item, Name) -> HRESULT,
    post_rename_item: unsafe extern "system" fn(This, u32, Item, Name, HRESULT, Item) -> HRESULT,
    pre_move_item: unsafe extern "system" fn(This, u32, Item, Item, Name) -> HRESULT,
    post_move_item:
        unsafe extern "system" fn(This, u32, Item, Item, Name, HRESULT, Item) -> HRESULT,
    pre_copy_item: unsafe extern "system" fn(This, u32, Item, Item, Name) -> HRESULT,
    post_copy_item:
        unsafe extern "system" fn(This, u32, Item, Item, Name, HRESULT, Item) -> HRESULT,
    pre_delete_item: unsafe extern "system" fn(This, u32, Item) -> HRESULT,
    post_delete_item: unsafe extern "system" fn(This, u32, Item, HRESULT, Item) -> HRESULT,
    pre_new_item: unsafe extern "system" fn(This, u32, Item, Name) -> HRESULT,
    post_new_item:
        unsafe extern "system" fn(This, u32, Item, Name, Name, u32, HRESULT, Item) -> HRESULT,
    update_progress: unsafe extern "system" fn(This, u32, u32) -> HRESULT,
    reset_timer: unsafe extern "system" fn(This) -> HRESULT,
    pause_timer: unsafe extern "system" fn(This) -> HRESULT,
    resume_timer: unsafe extern "system" fn(This) -> HRESULT,
}

/// stops Windows from destroying what it cannot recycle, which
/// FOF_NOCONFIRMATION would otherwise agree to. lives on the caller's stack
#[repr(C)]
struct Sink {
    vtbl: *const SinkVtbl,
    refused: AtomicBool,
}

unsafe extern "system" fn query_interface(
    this: This,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    // SAFETY: COM passes a valid iid and out pointer
    unsafe {
        let iid = &*iid;
        let same = |other: &GUID| {
            (iid.data1, iid.data2, iid.data3, iid.data4)
                == (other.data1, other.data2, other.data3, other.data4)
        };
        if same(&IID_IUNKNOWN) || same(&IID_PROGRESS_SINK) {
            *out = this;
            S_OK
        } else {
            *out = std::ptr::null_mut();
            E_NOINTERFACE
        }
    }
}

unsafe extern "system" fn keep_alive(_: This) -> u32 {
    1
}

unsafe extern "system" fn pre_delete_item(this: This, flags: u32, _: Item) -> HRESULT {
    if flags & TSF_DELETE_RECYCLE_IF_POSSIBLE != 0 {
        return S_OK;
    }
    // SAFETY: this is the Sink handed to DeleteItem, alive until the operation is released
    unsafe { &*(this as *const Sink) }
        .refused
        .store(true, Ordering::Relaxed);
    E_ABORT
}

macro_rules! fine {
    ($name:ident $(, $arg:ty)*) => {
        unsafe extern "system" fn $name(_: This $(, _: $arg)*) -> HRESULT {
            S_OK
        }
    };
}
fine!(plain);
fine!(finish, HRESULT);
fine!(pre_rename, u32, Item, Name);
fine!(post_rename, u32, Item, Name, HRESULT, Item);
fine!(pre_transfer, u32, Item, Item, Name);
fine!(post_transfer, u32, Item, Item, Name, HRESULT, Item);
fine!(post_delete, u32, Item, HRESULT, Item);
fine!(post_new, u32, Item, Name, Name, u32, HRESULT, Item);
fine!(progress, u32, u32);

static SINK_VTBL: SinkVtbl = SinkVtbl {
    unknown: UnknownVtbl {
        query_interface,
        add_ref: keep_alive,
        release: keep_alive,
    },
    start_operations: plain,
    finish_operations: finish,
    pre_rename_item: pre_rename,
    post_rename_item: post_rename,
    pre_move_item: pre_transfer,
    post_move_item: post_transfer,
    pre_copy_item: pre_transfer,
    post_copy_item: post_transfer,
    pre_delete_item,
    post_delete_item: post_delete,
    pre_new_item: pre_rename,
    post_new_item: post_new,
    update_progress: progress,
    reset_timer: plain,
    pause_timer: plain,
    resume_timer: plain,
};

/// puts one file or folder in the Recycle Bin. refuses to delete permanently
pub fn delete_to_recycle_bin(path: &str) -> Result<(), String> {
    if !Path::new(path).exists() {
        return Err("it is already gone".into());
    }
    // before windows is asked: it can destroy what is larger than the bin and still call it recycled
    check_bin_size(path)?;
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
    let mut sink = Sink {
        vtbl: &SINK_VTBL,
        refused: AtomicBool::new(false),
    };
    let sink_ptr = &mut sink as *mut Sink as *mut c_void;
    let result = (|| -> Result<(), String> {
        // SAFETY: vtbl comes from the live object
        let hr = unsafe {
            ((*vtbl).set_operation_flags)(
                operation,
                FOF_SILENT
                    | FOF_NOCONFIRMATION
                    | FOF_NOERRORUI
                    | FOF_WANTNUKEWARNING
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
        let queued = unsafe { ((*vtbl).delete_item)(operation, item, sink_ptr) };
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
    if sink.refused.load(Ordering::Relaxed) && Path::new(path).exists() {
        return Err("it cannot go to the Recycle Bin, so it was left alone".into());
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn throwaway(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("yoink-recycle-{name}-{}", std::process::id()))
    }

    #[test]
    fn nothing_larger_than_the_bin_is_let_through() {
        let bin = |max_mb, off| Bin {
            max_mb,
            off,
            drive: 100 << 20,
            fixed: true,
        };
        assert!(check(10 << 20, &bin(Some(10), false)).is_ok());
        assert!(check((10 << 20) + 1, &bin(Some(10), false)).is_err());
        assert!(check(1, &bin(Some(10), true)).is_err());
        assert!(check(5 << 20, &bin(None, false)).is_ok());
        assert!(check((5 << 20) + 1, &bin(None, false)).is_err());
    }

    #[test]
    fn only_fixed_drives_are_used() {
        let temp = std::env::temp_dir().to_string_lossy().into_owned();
        assert!(bin_of(&temp).fixed);
        let share = bin_of(r"\\localhost\C$\Windows");
        assert!(!share.fixed);
        let error = check(1, &share).unwrap_err();
        assert!(error.contains("fixed drive"), "{error}");
    }

    /// only the check before Windows is asked: this file must never reach a delete call
    #[test]
    fn a_folder_larger_than_the_bin_is_refused_before_windows_is_asked() {
        let dir = throwaway("big");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("._sparse");
        std::fs::File::create(&file).unwrap();
        let sparse = std::process::Command::new("fsutil")
            .args(["sparse", "setflag"])
            .arg(&file)
            .status()
            .unwrap();
        assert!(sparse.success());
        let bin = bin_of(&dir.to_string_lossy());
        let size = limit(bin.max_mb, bin.drive) + (1 << 20);
        std::fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_len(size)
            .unwrap();
        let answer = check_bin_size(&dir.to_string_lossy());
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(answer.unwrap_err().contains("Recycle Bin"));
    }

    // not run by default: these put throwaway files in the real Recycle Bin

    #[test]
    #[ignore = "puts a file in the real Recycle Bin"]
    fn a_throwaway_file_goes_to_the_recycle_bin() {
        let file = throwaway("file.txt");
        std::fs::write(&file, "throwaway").unwrap();
        delete_to_recycle_bin(&file.to_string_lossy()).unwrap();
        assert!(!file.exists());
    }

    #[test]
    #[ignore = "puts a folder in the real Recycle Bin"]
    fn a_throwaway_folder_goes_to_the_recycle_bin() {
        let dir = throwaway("dir");
        std::fs::create_dir_all(dir.join("inner")).unwrap();
        std::fs::write(dir.join("inner/a.txt"), "throwaway").unwrap();
        delete_to_recycle_bin(&dir.to_string_lossy()).unwrap();
        assert!(!dir.exists());
    }

    #[test]
    #[ignore = "needs the C$ admin share of this PC"]
    fn a_file_windows_cannot_recycle_stays() {
        let file = throwaway("share.txt");
        std::fs::write(&file, "throwaway").unwrap();
        let shared = file.to_string_lossy().replacen("C:", r"\\localhost\C$", 1);
        assert!(
            std::path::Path::new(&shared).exists(),
            "{shared} cannot be reached, so this proves nothing"
        );
        let error = delete_to_recycle_bin(&shared).unwrap_err();
        assert!(file.exists());
        assert!(error.contains("fixed drive"), "{error}");
        std::fs::remove_file(file).unwrap();
    }
}
