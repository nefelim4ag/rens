//! Reads with a size limit and atomic private writes.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use tracing::warn;

use crate::{Error, Result};

pub fn home() -> PathBuf {
    std::env::home_dir().unwrap_or_default()
}

/// `~/.kube` as a full path.
pub fn expand(path: &str) -> PathBuf {
    match path.strip_prefix('~').filter(|rest| rest.is_empty() || rest.starts_with('/')) {
        Some(rest) => home().join(rest.trim_start_matches('/')),
        None => path.into(),
    }
}

pub fn read(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path).and_then(|f| f.take(limit + 1).read_to_end(&mut bytes)).map_err(|e| Error::Invalid(format!("cannot read {}: {e}", path.display())))?;
    if bytes.len() as u64 > limit {
        return Err(Error::Invalid(format!("{} is larger than {limit} bytes", path.display())));
    }
    Ok(bytes)
}

pub fn read_text(path: &Path, limit: u64) -> Result<String> {
    String::from_utf8(read(path, limit)?).map_err(|e| Error::Invalid(format!("cannot read {}: {e}", path.display())))
}

/// Replaces the file in one step, so a crash cannot leave half of it. Only the user can read it.
pub fn write_private(path: &Path, content: &[u8]) -> Result<()> {
    let folder = path.parent().ok_or_else(|| Error::Invalid(format!("{} has no folder", path.display())))?;
    fs::create_dir_all(folder)?;
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(format!(".{}.tmp", std::process::id()));
    let temp = folder.join(name);
    let written = (|| {
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&temp)?;
        file.write_all(content)?;
        file.sync_all()?;
        fs::rename(&temp, path)
    })();
    if written.is_err() {
        // The first error is the useful one. The temporary file may not exist.
        let _ = fs::remove_file(&temp);
    }
    Ok(written?)
}

/// Keeps other copies of Rens away from the state beside this file, as long as the answer lives.
pub fn lock(path: &Path) -> Result<Option<File>> {
    let open = || {
        path.parent().map_or(Ok(()), fs::create_dir_all)?;
        OpenOptions::new().write(true).create(true).truncate(false).open(path)
    };
    let error = match open().map(|file| (file.try_lock(), file)) {
        Ok((Ok(()), file)) => return Ok(Some(file)),
        Ok((Err(TryLockError::WouldBlock), _)) => return Err(Error::Invalid("Rens is already open. Two copies would write over the settings of each other.".into())),
        Ok((Err(TryLockError::Error(e)), _)) | Err(e) => e,
    };
    // Some network disks have no locks. That is no reason to stay closed.
    warn!(path = %path.display(), %error, "cannot lock the file");
    Ok(None)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A folder that is removed at the end of the test.
    pub struct TempDir(pub PathBuf);

    impl TempDir {
        pub fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("rens-{name}-{}", std::process::id()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_second_copy_gets_no_lock() {
        let dir = TempDir::new("lock");
        let path = dir.0.join("deep/state.lock");
        let first = lock(&path).unwrap();
        assert!(first.is_some());
        assert!(lock(&path).unwrap_err().to_string().contains("already open"));
        drop(first);
        // Another test can start a program at this moment. That program has a copy of the open file until it runs, and the copy keeps the lock.
        let free = (0..100).any(|_| lock(&path).is_ok_and(|file| file.is_some()) || {
            std::thread::sleep(std::time::Duration::from_millis(20));
            false
        });
        assert!(free);
        // A place without locks does not stop the app.
        assert!(lock(&dir.0).unwrap().is_none());
    }

    #[test]
    fn private_write_and_limited_read() {
        let dir = TempDir::new("files");
        let path = dir.0.join("deep/state.json");
        write_private(&path, b"one").unwrap();
        write_private(&path, b"two").unwrap();
        assert_eq!(read_text(&path, 3).unwrap(), "two");
        assert!(read_text(&path, 2).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
        assert_eq!(expand("~/.kube"), home().join(".kube"));
        assert_eq!(expand("~other/x"), PathBuf::from("~other/x"));
    }
}
