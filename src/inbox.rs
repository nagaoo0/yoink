//! new downloads, looked into where they are and moved into the library once the user says so

mod advice;
mod carry;
mod watch;

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::sync::Arc;

use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::UI::Shell::{FOLDERID_Downloads, SHGetKnownFolderPath};

use crate::library::{File, Kind};

pub use advice::advise;
pub use carry::carry_out;
pub(crate) use carry::check_name;
pub use watch::Watch;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum What {
    File,
    Folder,
    /// a zip, rar or 7z, which is unpacked
    Archive,
}

/// one file or folder at the top of the downloads folder
#[derive(Debug)]
pub struct Download {
    pub path: String,
    pub what: What,
    /// itself, or what is in it. in an archive as the library names packed files
    pub files: Vec<Arc<File>>,
    /// on disk, so an archive counts as packed
    pub size: u64,
    /// what to call it in the library, for a file with its extension
    pub name: String,
    /// the page it came from, as windows noted it
    pub from: Option<String>,
    /// why it cannot be looked into
    pub note: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    pub folder: String,
    /// in words for the user
    pub why: String,
}

/// the best place first
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Advice {
    pub places: Vec<Place>,
    pub tags: Vec<String>,
}

/// what the user said yes to
#[derive(Clone, Debug)]
pub struct Order {
    pub download: Arc<Download>,
    /// in the library
    pub folder: String,
    pub name: String,
    /// put the zip in the Recycle Bin once all of it is unpacked
    pub recycle: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Moved {
    /// the new file or folder
    pub path: String,
    /// every file moved
    pub files: Vec<String>,
    /// what did not go as asked, for the user
    pub note: Option<String>,
}

/// a file worth keeping in an asset library
fn asset(kind: Kind) -> bool {
    !matches!(
        kind,
        Kind::Document | Kind::Archive | Kind::Code | Kind::Other
    )
}

/// the user's downloads folder, wherever windows has it
pub fn downloads_folder() -> Option<PathBuf> {
    let mut text = std::ptr::null_mut();
    // SAFETY: a known id and a place for the string windows makes
    let result =
        unsafe { SHGetKnownFolderPath(&FOLDERID_Downloads, 0, std::ptr::null_mut(), &mut text) };
    let path = (result == 0 && !text.is_null()).then(|| {
        // SAFETY: the string windows made is terminated
        let wide = unsafe {
            let length = (0..).take_while(|&i| *text.add(i) != 0).count();
            std::slice::from_raw_parts(text, length)
        };
        PathBuf::from(OsString::from_wide(wide))
    });
    // SAFETY: to be freed whether or not it worked, and null is fine
    unsafe { CoTaskMemFree(text as *const _) };
    path
}

#[cfg(test)]
mod testing {
    use std::fs;
    use std::io::Write;
    use std::path::{Path, PathBuf};

    pub struct Temp(pub PathBuf);

    impl Temp {
        pub fn new() -> Temp {
            let name = format!("yoink-inbox-{:x}", crate::export::unique());
            let folder = std::env::temp_dir().join(name);
            fs::create_dir_all(&folder).unwrap();
            Temp(folder)
        }

        pub fn path(&self, below: &str) -> String {
            self.0.join(below).to_str().unwrap().to_owned()
        }

        pub fn file(&self, below: &str, content: &str) -> String {
            let path = self.path(below);
            fs::create_dir_all(Path::new(&path).parent().unwrap()).unwrap();
            fs::write(&path, content).unwrap();
            path
        }

        pub fn zip(&self, below: &str, files: &[(&str, &str)]) -> String {
            let path = self.path(below);
            fs::create_dir_all(Path::new(&path).parent().unwrap()).unwrap();
            let mut out = zip::ZipWriter::new(fs::File::create(&path).unwrap());
            for (name, content) in files {
                let options = zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Stored);
                out.start_file(*name, options).unwrap();
                out.write_all(content.as_bytes()).unwrap();
            }
            out.finish().unwrap();
            path
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}
