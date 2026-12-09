use crate::{registry, trust};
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

/// Hash the candidates up to and including the first one that exists, and
/// return that file.
fn update_registry_paths(
    state: &mut Sha256,
    paths: impl Iterator<Item = PathBuf>,
) -> Option<PathBuf> {
    for path in paths {
        update_bytes(state, path.as_os_str().as_bytes());
        let metadata = update_metadata(state, &path);
        // Match the loader's lookup order. Changes to a shadowed file cannot
        // affect the selected registry.
        if !matches!(metadata, Err(io::ErrorKind::NotFound)) {
            return Some(path);
        }
    }
    None
}

/// Hash only the first candidate that exists, and return it. Absent
/// candidates contribute nothing, so the result does not depend on how many
/// there were or where they were. Use this when the candidate list varies with
/// the working directory.
fn update_selected_path(
    state: &mut Sha256,
    paths: impl Iterator<Item = PathBuf>,
) -> Option<PathBuf> {
    for path in paths {
        let mut candidate = state.clone();
        update_bytes(&mut candidate, path.as_os_str().as_bytes());
        // As in `update_registry_paths`, any error but NotFound selects the file.
        if !matches!(
            update_metadata(&mut candidate, &path),
            Err(io::ErrorKind::NotFound)
        ) {
            *state = candidate;
            return Some(path);
        }
    }
    None
}

/// Fingerprint the user-wide candidates, the nearest project file and its trust
/// record. `record_for` locates the trust record of a project file.
fn registry_paths_fingerprint(
    custom: impl Iterator<Item = PathBuf>,
    project: impl Iterator<Item = PathBuf>,
    record_for: impl Fn(&Path) -> Option<PathBuf>,
) -> u64 {
    let mut state = Sha256::new();
    update_registry_paths(&mut state, custom);
    // Granting or revoking trust changes the record, not the file.
    if let Some(record) =
        update_selected_path(&mut state, project).and_then(|file| record_for(&file))
    {
        update_bytes(&mut state, record.as_os_str().as_bytes());
        let _ = update_metadata(&mut state, &record);
    }
    finish(state)
}

/// Watch PATH directories for changes, following symlinks to their targets.
pub fn fingerprint() -> u64 {
    path_fingerprint(&env::var_os("PATH").unwrap_or_default())
}

/// Track the user-wide and project registries independently so PATH changes do not retry an invalid file.
pub fn registry_fingerprint() -> u64 {
    registry_paths_fingerprint(
        registry::custom_paths(),
        registry::project_paths(),
        trust::record_path,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{iter, os::unix::fs::PermissionsExt};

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

    fn no_record(_: &Path) -> Option<PathBuf> {
        None
    }

    #[test]
    fn registry_fingerprint_is_stable_and_tracks_first_existing_path() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first.toml");
        let second = dir.path().join("second.toml");
        let paths = || vec![first.clone(), second.clone()].into_iter();
        let fingerprint = || registry_paths_fingerprint(paths(), iter::empty(), no_record);

        let both_missing = fingerprint();
        assert_eq!(both_missing, fingerprint());

        fs::write(&second, "a").unwrap();
        let second_only = fingerprint();
        assert_ne!(both_missing, second_only);

        // A file that shadows the second path changes the fingerprint, and the
        // shadowed file no longer affects it.
        fs::write(&first, "a").unwrap();
        let shadowed = fingerprint();
        assert_ne!(second_only, shadowed);
        set_mode(&second, 0o600);
        assert_eq!(shadowed, fingerprint());

        // Removing the files returns to the starting value.
        fs::remove_file(&first).unwrap();
        fs::remove_file(&second).unwrap();
        assert_eq!(both_missing, fingerprint());
    }

    /// The project candidates for `cwd`, nearest first, as the loader builds them.
    fn candidates(cwd: &Path) -> Vec<PathBuf> {
        cwd.ancestors()
            .map(|dir| dir.join(registry::PROJECT_FILE))
            .collect()
    }

    fn project_fingerprint(
        project: Vec<PathBuf>,
        record_for: impl Fn(&Path) -> Option<PathBuf>,
    ) -> u64 {
        registry_paths_fingerprint(iter::empty(), project.into_iter(), record_for)
    }

    #[test]
    fn absent_project_candidates_contribute_nothing() {
        // An empty list is what an unavailable working directory produces.
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b/c");
        let nothing = project_fingerprint(Vec::new(), no_record);
        for cwd in [&a, &b, dir.path(), Path::new("/")] {
            assert_eq!(nothing, project_fingerprint(candidates(cwd), no_record));
        }
    }

    #[test]
    fn absent_project_candidates_do_not_change_the_user_wide_part() {
        let dir = tempfile::tempdir().unwrap();
        let custom = || vec![dir.path().join("registry.toml")].into_iter();
        let at = |cwd: &Path| {
            registry_paths_fingerprint(custom(), candidates(cwd).into_iter(), no_record)
        };
        assert_eq!(at(&dir.path().join("x")), at(&dir.path().join("y/z")));
        fs::write(dir.path().join("registry.toml"), "a").unwrap();
        let with_custom = at(&dir.path().join("x"));
        assert_eq!(with_custom, at(&dir.path().join("y/z")));
        assert_ne!(with_custom, project_fingerprint(Vec::new(), no_record));
    }

    #[test]
    fn nearest_project_file_is_selected_and_tracked() {
        let dir = tempfile::tempdir().unwrap();
        let outer = dir.path().join(registry::PROJECT_FILE);
        let cwd = dir.path().join("packages/app");
        let inner = cwd.parent().unwrap().join(registry::PROJECT_FILE);
        fs::create_dir_all(&cwd).unwrap();
        let fingerprint = |cwd: &Path| project_fingerprint(candidates(cwd), no_record);

        let absent = fingerprint(&cwd);
        fs::write(&outer, "outer").unwrap();
        let outer_only = fingerprint(&cwd);
        assert_ne!(absent, outer_only);
        // The same file selected from any directory below it gives one value.
        assert_eq!(outer_only, fingerprint(dir.path()));
        assert_eq!(
            outer_only,
            fingerprint(&cwd.parent().unwrap().join("other"))
        );

        // A nearer file appearing changes the selection.
        fs::write(&inner, "inner").unwrap();
        let nearest = fingerprint(&cwd);
        assert_ne!(outer_only, nearest);
        // The shadowed farther file no longer matters.
        set_mode(&outer, 0o600);
        fs::write(&outer, "changed").unwrap();
        assert_eq!(nearest, fingerprint(&cwd));
        // The farther file still applies to directories outside the nearer one.
        assert_ne!(nearest, fingerprint(dir.path()));

        // Editing the nearest file changes the value.
        set_mode(&inner, 0o600);
        fs::write(&inner, "edited and longer").unwrap();
        let edited = fingerprint(&cwd);
        assert_ne!(nearest, edited);

        // Removing it falls back to the farther file, then to nothing.
        fs::remove_file(&inner).unwrap();
        assert_eq!(fingerprint(&cwd), fingerprint(dir.path()));
        assert_ne!(edited, fingerprint(&cwd));
        fs::remove_file(&outer).unwrap();
        assert_eq!(absent, fingerprint(&cwd));
    }

    #[test]
    fn trust_record_changes_are_tracked_for_the_selected_file_only() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(registry::PROJECT_FILE);
        let cwd = dir.path().join("sub");
        fs::create_dir(&cwd).unwrap();
        let records = dir.path().join("records");
        let record = records.join("record");
        let lookup = |path: &Path| path.starts_with(dir.path()).then(|| record.clone());
        let fingerprint = || project_fingerprint(candidates(&cwd), lookup);

        // Without a project file the lookup is never consulted.
        let absent = fingerprint();
        assert_eq!(absent, project_fingerprint(candidates(&cwd), no_record));

        fs::write(&file, "a").unwrap();
        let untrusted = fingerprint();
        fs::create_dir(&records).unwrap();
        assert_eq!(untrusted, fingerprint());
        fs::write(&record, "digest").unwrap();
        let trusted = fingerprint();
        assert_ne!(untrusted, trusted);
        fs::write(&record, "another digest").unwrap();
        set_mode(&record, 0o600);
        assert_ne!(trusted, fingerprint());
        fs::remove_file(&record).unwrap();
        assert_eq!(untrusted, fingerprint());
    }

    #[test]
    fn project_file_that_cannot_be_inspected_is_still_selected() {
        let dir = tempfile::tempdir().unwrap();
        let blocked = dir.path().join("blocked");
        fs::create_dir(&blocked).unwrap();
        let file = blocked.join(registry::PROJECT_FILE);
        let fallback = dir.path().join(registry::PROJECT_FILE);
        fs::write(&fallback, "a").unwrap();
        let fingerprint = || project_fingerprint(vec![file.clone(), fallback.clone()], no_record);
        let fallback_only = fingerprint();

        // A directory in place of the file is selected, not skipped.
        fs::create_dir(&file).unwrap();
        let as_directory = fingerprint();
        assert_ne!(fallback_only, as_directory);
        fs::remove_dir(&file).unwrap();

        // So is a file whose stat fails for a reason other than NotFound. This
        // check needs a user that directory permissions apply to.
        set_mode(&blocked, 0o000);
        let denied = fingerprint();
        let applies = fs::metadata(&file).is_err_and(|e| e.kind() != io::ErrorKind::NotFound);
        set_mode(&blocked, 0o755);
        if applies {
            assert_ne!(fallback_only, denied);
            assert_ne!(as_directory, denied);
        }
    }
}
