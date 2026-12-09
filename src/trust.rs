//! Trust records for project registry files.
//!
//! A project registry sets generator arguments and environment variables, so a
//! cloned repository must not be able to apply one without the user's consent.
//! A record ties a file's path to the digest of the content the user approved.
//! Editing the file revokes trust until it is approved again.

use super::{registry, Result};
use sha2::{Digest, Sha256};
use std::{
    env, fs, io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

fn store_dir() -> Option<PathBuf> {
    env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| env::home_dir().map(|path| path.join(".local/state")))
        .map(|path| path.join("mise-auto-completions/trusted"))
}

fn record_path_in(store: &Path, file: &Path) -> PathBuf {
    store.join(format!("{:x}", Sha256::digest(file.as_os_str().as_bytes())))
}

/// Where the approval for `file` is recorded.
pub fn record_path(file: &Path) -> Option<PathBuf> {
    store_dir().map(|store| record_path_in(&store, file))
}

fn digest(content: &[u8]) -> String {
    format!("{:x}", Sha256::digest(content))
}

fn is_trusted_in(store: &Path, file: &Path, content: &[u8]) -> bool {
    fs::read_to_string(record_path_in(store, file))
        .is_ok_and(|approved| approved.trim() == digest(content))
}

/// Whether the user approved exactly this content for `file`.
pub fn is_trusted(file: &Path, content: &[u8]) -> bool {
    store_dir().is_some_and(|store| is_trusted_in(&store, file, content))
}

fn is_recorded_in(store: &Path, file: &Path) -> bool {
    record_path_in(store, file).exists()
}

/// Whether the user approved some content for `file` earlier. When
/// `is_trusted` is false, this tells an edited file from one never approved.
pub fn is_recorded(file: &Path) -> bool {
    store_dir().is_some_and(|store| is_recorded_in(&store, file))
}

/// Record approval of `content` for `file` and return its SHA-256 digest.
fn trust_in(store: &Path, file: &Path, content: &[u8]) -> Result<String> {
    let record = record_path_in(store, file);
    fs::create_dir_all(store).map_err(|error| format!("{}: {error}", store.display()))?;
    // Replace atomically so a concurrent prompt never reads a partial record.
    let mut temporary = NamedTempFile::new_in(store)?;
    let digest = digest(content);
    io::Write::write_all(&mut temporary, digest.as_bytes())?;
    temporary
        .persist(&record)
        .map_err(|error| format!("{}: {}", record.display(), error.error))?;
    Ok(digest)
}

/// Approve the current content of `file` and return its SHA-256 digest. A file
/// that could not be loaded as a project registry is refused, because trusting
/// it would make every plan below it fail. The record holds the digest of the
/// bytes that were validated, which are read once.
pub fn trust(file: &Path) -> Result<String> {
    let refuse = |error: &dyn std::fmt::Display| format!("refusing to trust {error}");
    let content = registry::read_project_file(file)
        .map_err(|error| refuse(&format_args!("{}: {error}", file.display())))?;
    registry::validate_project_file(file, &content).map_err(|error| refuse(&error))?;
    let store = store_dir().ok_or("cannot locate a home directory for trust records")?;
    trust_in(&store, file, content.as_bytes())
}

fn untrust_in(store: &Path, file: &Path) -> Result<()> {
    let record = record_path_in(store, file);
    match fs::remove_file(&record) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            Err(format!("{}: {error}", record.display()).into())
        }
        _ => Ok(()),
    }
}

/// Revoke approval for `file`. Succeeds when none was recorded.
pub fn untrust(file: &Path) -> Result<()> {
    store_dir().map_or(Ok(()), |store| untrust_in(&store, file))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_marks_a_file_as_approved_before_even_after_an_edit() {
        let store = tempfile::tempdir().unwrap();
        let file = Path::new("/project/.mise-auto-completions.toml");
        assert!(!is_recorded_in(store.path(), file));
        trust_in(store.path(), file, b"one").unwrap();
        assert!(is_recorded_in(store.path(), file));
        assert!(!is_trusted_in(store.path(), file, b"two"));
        assert!(is_recorded_in(store.path(), file));
        untrust_in(store.path(), file).unwrap();
        assert!(!is_recorded_in(store.path(), file));
    }

    #[test]
    fn digest_distinguishes_content() {
        assert_eq!(digest(b"a"), digest(b"a"));
        assert_ne!(digest(b"a"), digest(b"b"));
    }

    #[test]
    fn digest_is_the_sha256_hex_of_the_content() {
        assert_eq!(
            digest(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn record_path_depends_on_the_file_path_only() {
        let store = Path::new("/state/trusted");
        let record = record_path_in(store, Path::new("/a/.mise-auto-completions.toml"));
        assert_eq!(record.parent(), Some(store));
        assert_eq!(record.file_name().unwrap().len(), 64);
        assert_eq!(
            record,
            record_path_in(store, Path::new("/a/.mise-auto-completions.toml"))
        );
        assert_ne!(
            record,
            record_path_in(store, Path::new("/b/.mise-auto-completions.toml"))
        );
    }

    #[test]
    fn nothing_is_trusted_without_a_record() {
        let store = tempfile::tempdir().unwrap();
        assert!(!is_trusted_in(store.path(), Path::new("/a/file"), b"x"));
    }

    #[test]
    fn trust_approves_exact_content_for_that_path() {
        let store = tempfile::tempdir().unwrap();
        let (file, other) = (Path::new("/a/file"), Path::new("/b/file"));
        let approved = trust_in(store.path(), file, b"one").unwrap();
        assert_eq!(approved, digest(b"one"));
        assert_eq!(
            fs::read_to_string(record_path_in(store.path(), file)).unwrap(),
            approved
        );
        assert!(is_trusted_in(store.path(), file, b"one"));
        assert!(!is_trusted_in(store.path(), file, b"two"));
        assert!(!is_trusted_in(store.path(), other, b"one"));
    }

    #[test]
    fn trust_again_replaces_the_approved_content() {
        let store = tempfile::tempdir().unwrap();
        let file = Path::new("/a/file");
        trust_in(store.path(), file, b"one").unwrap();
        trust_in(store.path(), file, b"two").unwrap();
        assert!(!is_trusted_in(store.path(), file, b"one"));
        assert!(is_trusted_in(store.path(), file, b"two"));
    }

    #[test]
    fn untrust_revokes_one_path_and_is_idempotent() {
        let store = tempfile::tempdir().unwrap();
        let (file, other) = (Path::new("/a/file"), Path::new("/b/file"));
        untrust_in(&store.path().join("missing"), file).unwrap();
        trust_in(store.path(), file, b"one").unwrap();
        trust_in(store.path(), other, b"one").unwrap();
        untrust_in(store.path(), file).unwrap();
        untrust_in(store.path(), file).unwrap();
        assert!(!is_trusted_in(store.path(), file, b"one"));
        assert!(is_trusted_in(store.path(), other, b"one"));
    }
}
