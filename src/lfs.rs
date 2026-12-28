//! Git LFS stand-in files: small text pointers with the real file kept on a server

use std::fs::File;
use std::io::Read;
use std::path::Path;

/// the real size of the file when this is a Git LFS pointer, otherwise None.
/// `size` is the size on disk, so that large files are never opened
pub fn stand_in(path: &Path, size: u64) -> Option<u64> {
    if size > 1024 {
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
            .unwrap_or(size),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pointer_reports_its_real_size_and_a_plain_file_is_none() {
        let dir = std::env::temp_dir().join(format!("yoink-lfs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pointer = dir.join("big.fbx");
        std::fs::write(
            &pointer,
            "version https://git-lfs.github.com/spec/v1
oid sha256:abc
size 600000000
",
        )
        .unwrap();
        assert_eq!(stand_in(&pointer, 100), Some(600_000_000));
        // too large to be a pointer, so it isn't even read
        assert_eq!(stand_in(&pointer, 1025), None);
        let plain = dir.join("plain.fbx");
        std::fs::write(&plain, "hello").unwrap();
        assert_eq!(stand_in(&plain, 5), None);
        let _ = std::fs::remove_dir_all(dir);
    }
}
