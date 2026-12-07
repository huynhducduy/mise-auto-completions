use crate::registry;
use std::{
    collections::hash_map::DefaultHasher,
    env, fs,
    hash::{Hash, Hasher},
    io,
    os::unix::fs::MetadataExt,
    path::Path,
};

fn metadata(path: &Path) -> Result<impl Hash, io::ErrorKind> {
    fs::metadata(path)
        .map(|m| {
            (
                m.dev(),
                m.ino(),
                m.mode(),
                m.mtime(),
                m.mtime_nsec(),
                m.ctime(),
                m.ctime_nsec(),
            )
        })
        .map_err(|e| e.kind())
}

/// Watch PATH directories for changes, following symlinks to their targets.
pub fn fingerprint() -> u64 {
    let mut state = DefaultHasher::new();
    let path = env::var_os("PATH").unwrap_or_default();
    path.hash(&mut state);
    for directory in env::split_paths(&path) {
        let directory = if directory.as_os_str().is_empty() {
            Path::new(".")
        } else {
            &directory
        };
        metadata(directory).hash(&mut state);
    }
    state.finish()
}

/// Track the registry independently so PATH changes do not retry an invalid file.
pub fn registry_fingerprint() -> u64 {
    let mut state = DefaultHasher::new();
    for path in registry::custom_paths() {
        let metadata = metadata(&path);
        path.hash(&mut state);
        metadata.hash(&mut state);
        // Match the loader's lookup order. Changes to a shadowed file cannot
        // affect the selected registry.
        if !matches!(metadata, Err(io::ErrorKind::NotFound)) {
            break;
        }
    }
    state.finish()
}
