use super::{ctx, resolve::Selection, script, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{env, fs, io, io::Write, path::Path};

const ID_LEN: usize = 24;

#[derive(Deserialize, Serialize)]
struct Failure {
    name: String,
    directory: Option<String>,
    visible: String,
    selection: Selection,
    error: String,
}

pub fn record(name: &str, visible: &Path, selection: Selection, error: String) -> Result<String> {
    let failure = Failure {
        name: name.to_owned(),
        directory: env::current_dir()
            .ok()
            .map(|path| path.to_string_lossy().into_owned()),
        visible: visible.to_string_lossy().into_owned(),
        selection,
        error,
    };
    // Identical failures reuse the record. A later failure with different
    // details gets a new ID, so an earlier notice still resolves correctly.
    let contents = serde_json::to_vec(&failure)?;
    let digest = format!("{:x}", Sha256::digest(&contents));
    let id = &digest[..ID_LEN];
    let dir = script::cache_root()?.join(script::ATTEMPTS_DIR);
    ctx(fs::create_dir_all(&dir), || {
        format!("creating directory {}", dir.display())
    })?;
    let path = dir.join(id);
    let existing = match fs::read(&path) {
        Ok(existing) => existing,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let mut file = ctx(tempfile::NamedTempFile::new_in(&dir), || {
                format!("creating temporary file in {}", dir.display())
            })?;
            ctx(file.write_all(&contents), || {
                format!("writing temporary file in {}", dir.display())
            })?;
            match file.persist_noclobber(&path) {
                Ok(_) => return Ok(id.to_owned()),
                Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
                    ctx(fs::read(&path), || format!("reading {}", path.display()))?
                }
                Err(error) => {
                    return ctx(Err(error), || format!("writing {}", path.display()));
                }
            }
        }
        Err(error) => return ctx(Err(error), || format!("reading {}", path.display())),
    };
    if existing != contents {
        return Err("failure attempt ID already in use".into());
    }
    // A recurring failure keeps its record alive past the cache pruning age.
    script::touch_if_old(&path);
    Ok(id.to_owned())
}

pub fn diagnose(out: &mut impl Write, id: &str) -> Result<()> {
    if id.len() != ID_LEN
        || !id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err("invalid failure attempt ID".into());
    }
    let path = script::cache_root()?.join(script::ATTEMPTS_DIR).join(id);
    let contents = match fs::read(&path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(format!("no recorded failure for attempt {id}").into());
        }
        Err(error) => return ctx(Err(error), || format!("reading {}", path.display())),
    };
    let failure: Failure = serde_json::from_slice(&contents)?;
    let s = &failure.selection;
    writeln!(
        out,
        "Completion for {} ({}@{}, {})",
        failure.name, s.canonical, s.version, s.shell
    )?;
    if let Some(directory) = failure.directory {
        writeln!(out, "Directory: \"{directory}\"")?;
    }
    writeln!(out, "Executable: \"{}\"", failure.visible)?;
    writeln!(out, "Installation: \"{}\"", s.root.display())?;
    script::describe_recipe(out, s)?;
    if let Some(helper) = &s.helper {
        writeln!(out, "Helper: \"{}\"", helper.display())?;
    }
    writeln!(out, "Failure: {}", failure.error)?;
    Ok(())
}
