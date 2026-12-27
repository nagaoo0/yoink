//! Git LFS stand-in files: small text pointers with the real file kept on a server

use std::fs::File;
use std::io::Read;
use std::path::Path;

/// the real size of the file when this is a Git LFS pointer, otherwise None
pub fn stand_in(path: &Path) -> Option<u64> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > 1024 {
        return None;
    }
    let mut bytes = Vec::new();
    File::open(path)
        .ok()?
        .take(1024)
        .read_to_end(&mut bytes)
        .ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let mut lines = text.lines();
    if !lines
        .next()?
        .starts_with("version https://git-lfs.github.com/spec/")
    {
        return None;
    }
    Some(
        lines
            .find_map(|line| {
                line.strip_prefix("size ")
                    .and_then(|n| n.trim().parse::<u64>().ok())
            })
            .unwrap_or(meta.len()),
    )
}
