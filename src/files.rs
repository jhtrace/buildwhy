//! Reading the files buildwhy looks at.
//!
//! A build directory isn't always one's own (it can come out of a CI run or
//! a downloaded tree), so a file in it can be anything: huge, a symlink to
//! /dev/zero, or a named pipe that never ends. `read` only reads regular
//! files, and only up to `MAX_BYTES`.

use std::fs::File;
use std::io::{self, ErrorKind, Read};
use std::path::Path;

/// No file of a real build gets anywhere near this.
pub const MAX_BYTES: u64 = 256 * 1024 * 1024;

/// The text of the file at `path`. Bytes that aren't UTF-8 are replaced, so
/// one odd file name doesn't stop everything.
pub fn read(path: &Path) -> io::Result<String> {
    read_at_most(path, MAX_BYTES)
}

fn read_at_most(path: &Path, max_bytes: u64) -> io::Result<String> {
    if !path.metadata()?.is_file() {
        return Err(io::Error::new(ErrorKind::InvalidInput, "not a regular file"));
    }
    let mut bytes = Vec::new();
    // Read one byte more than allowed to tell a file that is too big.
    File::open(path)?.take(max_bytes + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max_bytes {
        return Err(io::Error::new(
            ErrorKind::FileTooLarge,
            format!("bigger than {} MB", max_bytes / 1024 / 1024),
        ));
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_regular_files_only() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, b"ok \xff").unwrap();
        assert_eq!(read(&file).unwrap(), "ok \u{fffd}");
        assert!(read(dir.path()).is_err());
        assert!(read(&dir.path().join("missing")).is_err());
        assert_eq!(read_at_most(&file, 4).unwrap(), "ok \u{fffd}");
        assert!(read_at_most(&file, 3).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn does_not_read_devices() {
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join(".ninja_log");
        std::os::unix::fs::symlink("/dev/zero", &link).unwrap();
        assert!(read(&link).is_err());
    }
}
