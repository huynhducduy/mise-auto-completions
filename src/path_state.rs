use crate::registry;
use sha2::{Digest, Sha256};
use std::{
    env,
    ffi::OsStr,
    fs, io,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
};

/// Feed a length-prefixed byte string so adjacent fields cannot collide.
fn update_bytes(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

fn update_metadata(hasher: &mut Sha256, path: &Path) -> Result<(), io::ErrorKind> {
    match fs::metadata(path) {
        Ok(m) => {
            hasher.update([0u8]);
            hasher.update(m.dev().to_le_bytes());
            hasher.update(m.ino().to_le_bytes());
            hasher.update(m.mode().to_le_bytes());
            hasher.update(m.mtime().to_le_bytes());
            hasher.update(m.mtime_nsec().to_le_bytes());
            hasher.update(m.ctime().to_le_bytes());
            hasher.update(m.ctime_nsec().to_le_bytes());
            Ok(())
        }
        Err(error) => {
            let kind = error.kind();
            hasher.update([if kind == io::ErrorKind::NotFound {
                1u8
            } else {
                2
            }]);
            Err(kind)
        }
    }
}

/// Take the first 8 bytes of the digest as a big-endian integer.
fn finish(hasher: Sha256) -> u64 {
    let digest = hasher.finalize();
    u64::from_be_bytes(digest[..8].try_into().expect("SHA-256 digest is 32 bytes"))
}

fn path_fingerprint(path: &OsStr) -> u64 {
    let mut state = Sha256::new();
    update_bytes(&mut state, path.as_bytes());
    for directory in env::split_paths(path) {
        let directory = if directory.as_os_str().is_empty() {
            Path::new(".")
        } else {
            &directory
        };
        let _ = update_metadata(&mut state, directory);
    }
    finish(state)
}

fn registry_paths_fingerprint(paths: impl Iterator<Item = PathBuf>) -> u64 {
    let mut state = Sha256::new();
    for path in paths {
        update_bytes(&mut state, path.as_os_str().as_bytes());
        let metadata = update_metadata(&mut state, &path);
        // Match the loader's lookup order. Changes to a shadowed file cannot
        // affect the selected registry.
        if !matches!(metadata, Err(io::ErrorKind::NotFound)) {
            break;
        }
    }
    finish(state)
}

/// Watch PATH directories for changes, following symlinks to their targets.
pub fn fingerprint() -> u64 {
    path_fingerprint(&env::var_os("PATH").unwrap_or_default())
}

/// Track the registry independently so PATH changes do not retry an invalid file.
pub fn registry_fingerprint() -> u64 {
    registry_paths_fingerprint(registry::custom_paths())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn set_mode(path: &Path, mode: u32) {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn fingerprint_is_stable() {
        let dir = tempfile::tempdir().unwrap();
        let path = env::join_paths([dir.path()]).unwrap();
        assert_eq!(path_fingerprint(&path), path_fingerprint(&path));
    }

    #[test]
    fn fingerprint_changes_with_path() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let one = env::join_paths([first.path()]).unwrap();
        let two = env::join_paths([first.path(), second.path()]).unwrap();
        assert_ne!(path_fingerprint(&one), path_fingerprint(&two));
    }

    #[test]
    fn fingerprint_changes_with_directory_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let path = env::join_paths([dir.path()]).unwrap();
        set_mode(dir.path(), 0o700);
        let before = path_fingerprint(&path);
        set_mode(dir.path(), 0o755);
        assert_ne!(before, path_fingerprint(&path));
    }

    #[test]
    fn fingerprint_changes_when_directory_appears() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("bin");
        let path = env::join_paths([&missing]).unwrap();
        let before = path_fingerprint(&path);
        fs::create_dir(&missing).unwrap();
        assert_ne!(before, path_fingerprint(&path));
    }

    #[test]
    fn registry_fingerprint_is_stable_and_tracks_first_existing_path() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first.toml");
        let second = dir.path().join("second.toml");
        let paths = || vec![first.clone(), second.clone()].into_iter();

        let both_missing = registry_paths_fingerprint(paths());
        assert_eq!(both_missing, registry_paths_fingerprint(paths()));

        fs::write(&second, "a").unwrap();
        let second_only = registry_paths_fingerprint(paths());
        assert_ne!(both_missing, second_only);

        // A file that shadows the second path changes the fingerprint, and the
        // shadowed file no longer affects it.
        fs::write(&first, "a").unwrap();
        let shadowed = registry_paths_fingerprint(paths());
        assert_ne!(second_only, shadowed);
        set_mode(&second, 0o600);
        assert_eq!(shadowed, registry_paths_fingerprint(paths()));
    }
}
