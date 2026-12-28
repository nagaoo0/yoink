//! first-frame thumbnails of video files through the Windows shell

use std::ffi::c_void;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use image::RgbaImage;
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, GetDIBits, GetObjectW, HBITMAP,
};
use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows_sys::Win32::UI::Shell::SHCreateItemFromParsingName;
use windows_sys::core::{GUID, HRESULT};

const IID_ISHELL_ITEM: GUID = GUID::from_u128(0x43826d1e_e718_42ee_bc55_a1e261c37bfe);
const IID_ISHELL_ITEM_IMAGE_FACTORY: GUID = GUID::from_u128(0xbcc18b79_ba16_442f_80c4_8a59c30c463b);

const SIIGBF_RESIZETOFIT: u32 = 0x0;
const SIIGBF_THUMBNAILONLY: u32 = 0x8;

const WANTED: i32 = 512;

#[repr(C)]
struct UnknownVtbl {
    query_interface:
        unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

#[repr(C)]
struct Size {
    cx: i32,
    cy: i32,
}

#[repr(C)]
struct ImageFactoryVtbl {
    query_interface:
        unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    get_image: unsafe extern "system" fn(*mut c_void, Size, u32, *mut HBITMAP) -> HRESULT,
}

pub fn thumbnail(path: &Path) -> Result<RgbaImage, String> {
    let mut initialized = false;
    // SAFETY: standard COM initialization on this worker thread
    let hr = unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) };
    if hr >= 0 {
        initialized = true;
    } else if hr != 0x8001_0106u32 as i32 {
        return Err("Windows could not start the video reader".into());
    }
    let result = read(path);
    if initialized {
        // SAFETY: balances the successful CoInitializeEx above
        unsafe { CoUninitialize() };
    }
    result
}

fn read(path: &Path) -> Result<RgbaImage, String> {
    // the shell wants plain backslashes, whatever the caller's path looks like
    let text = path.to_string_lossy().replace('/', "\\");
    let wide: Vec<u16> = std::ffi::OsStr::new(&text)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut item: *mut c_void = std::ptr::null_mut();
    // SAFETY: wide is terminated and item receives a shell item
    let hr = unsafe {
        SHCreateItemFromParsingName(
            wide.as_ptr(),
            std::ptr::null_mut(),
            &IID_ISHELL_ITEM,
            &mut item,
        )
    };
    if hr < 0 || item.is_null() {
        return Err(format!(
            "Windows cannot read this video file ({hr:#x}) {}",
            path.display()
        ));
    }
    let mut factory: *mut c_void = std::ptr::null_mut();
    // SAFETY: item is a live shell item; the factory is released below
    let item_vtbl = unsafe { *(item as *const *const UnknownVtbl) };
    let hr = unsafe {
        ((*item_vtbl).query_interface)(item, &IID_ISHELL_ITEM_IMAGE_FACTORY, &mut factory)
    };
    // SAFETY: balances the reference held by item
    unsafe { ((*item_vtbl).release)(item) };
    if hr < 0 || factory.is_null() {
        return Err("Windows has no thumbnail reader for this file".into());
    }
    let vtbl = unsafe { *(factory as *const *const ImageFactoryVtbl) };
    let mut bitmap: HBITMAP = std::ptr::null_mut();
    // SAFETY: factory is live, bitmap receives the picture
    let hr = unsafe {
        ((*vtbl).get_image)(
            factory,
            Size {
                cx: WANTED,
                cy: WANTED,
            },
            SIIGBF_RESIZETOFIT | SIIGBF_THUMBNAILONLY,
            &mut bitmap,
        )
    };
    // SAFETY: balances the reference from QueryInterface
    unsafe { ((*vtbl).release)(factory) };
    if hr < 0 || bitmap.is_null() {
        return Err("no video frame could be read".into());
    }
    let picture = bitmap_to_rgba(bitmap);
    // SAFETY: bitmap is owned here
    unsafe { DeleteObject(bitmap as _) };
    picture
}

fn bitmap_to_rgba(bitmap: HBITMAP) -> Result<RgbaImage, String> {
    // SAFETY: bitmap is live and BITMAP is plain data
    let mut info: BITMAP = unsafe { std::mem::zeroed() };
    let got = unsafe {
        GetObjectW(
            bitmap as _,
            size_of::<BITMAP>() as i32,
            (&mut info as *mut BITMAP).cast(),
        )
    };
    if got == 0 || info.bmWidth <= 0 || info.bmHeight == 0 {
        return Err("the video thumbnail is empty".into());
    }
    let (w, h) = (info.bmWidth, info.bmHeight.abs());
    // SAFETY: creates a memory device context to read the bitmap pixels
    let dc = unsafe { CreateCompatibleDC(std::ptr::null_mut()) };
    if dc.is_null() {
        return Err("cannot read the video thumbnail".into());
    }
    // SAFETY: BITMAPINFO with one colour table entry, as BI_RGB needs
    let mut bmi: BITMAPINFO = unsafe { std::mem::zeroed() };
    bmi.bmiHeader = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: w,
        biHeight: -h,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB,
        ..unsafe { std::mem::zeroed() }
    };
    let mut pixels = vec![0u8; (w * h * 4) as usize];
    // SAFETY: the buffer is w*h*4 bytes and dc is a live memory context
    let lines = unsafe {
        GetDIBits(
            dc,
            bitmap,
            0,
            h as u32,
            pixels.as_mut_ptr().cast(),
            &mut bmi,
            DIB_RGB_COLORS,
        )
    };
    // SAFETY: dc is no longer needed
    unsafe { DeleteDC(dc) };
    if lines == 0 {
        return Err("cannot decode the video thumbnail".into());
    }
    // a thumbnail without alpha comes back with alpha zero; the shell always gives opaque pictures
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
        pixel[3] = 255;
    }
    Ok(RgbaImage::from_raw(w as u32, h as u32, pixels).expect("buffer size matches"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_intro_video_makes_a_picture() {
        let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/yoink-intro.mp4");
        let picture = thumbnail(&file).unwrap();
        assert!(picture.width() > 0 && picture.height() > 0);
        assert!(picture.width() <= WANTED as u32 && picture.height() <= WANTED as u32);
    }
}
