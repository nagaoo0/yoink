//! the small json files of settings in the data folder

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde::de::DeserializeOwned;

fn beside(file: &Path, ending: &str) -> PathBuf {
    let mut name = OsString::from(file);
    name.push(ending);
    name.into()
}

/// the defaults if it is missing or unreadable. a damaged one is kept as .bad,
/// so that the next save does not destroy it
pub fn load<T: DeserializeOwned + Default>(file: &Path) -> T {
    let Ok(bytes) = fs::read(file) else {
        return T::default();
    };
    // notepad likes to add a byte order mark
    let text = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    serde_json::from_slice(text).unwrap_or_else(|_| {
        let _ = fs::rename(file, beside(file, ".bad"));
        T::default()
    })
}

/// written beside and then swapped in, so a crash can't leave half a file
pub fn save<T: Serialize>(file: &Path, value: &T) -> io::Result<()> {
    let new = beside(file, ".new");
    let mut out = File::create(&new)?;
    out.write_all(&serde_json::to_vec_pretty(value)?)?;
    out.sync_all()?;
    drop(out);
    fs::rename(new, file)
}
