use super::{registry, Result, Shell};
use rustix::fs::{accessat, Access, AtFlags, CWD};
use serde::{Deserialize, Serialize};
use std::{
    collections::{btree_map::Entry, BTreeMap},
    env, fmt,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Deserialize)]
struct Installation {
    version: String,
    install_path: PathBuf,
    installed: Option<bool>,
    active: Option<bool>,
}

type Inventory = BTreeMap<String, Vec<Installation>>;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub shell: Shell,
    pub canonical: String,
    pub root: PathBuf,
    pub version: String,
    pub source: PathBuf,
    pub generator: Option<registry::Generator>,
    pub helper: Option<PathBuf>,
}

fn short_name(id: &str) -> &str {
    let Some((_, package)) = id.split_once(':') else {
        return id;
    };
    let mut parts = package.rsplit('/');
    let last = parts.next().unwrap_or(package);
    let version = last.strip_prefix('v').unwrap_or(last);
    if last == "latest"
        || (!version.is_empty() && version.bytes().all(|b| b.is_ascii_digit() || b == b'.'))
    {
        return parts.next().unwrap_or(last);
    }
    last
}

fn versions<'a>(
    inventory: &'a Inventory,
    name: &'a str,
) -> impl Iterator<Item = (&'a str, &'a Installation)> {
    inventory
        .iter()
        .filter(move |(id, _)| tool_names_match(id, name))
        .flat_map(|(id, versions)| versions.iter().map(move |version| (id.as_str(), version)))
        .filter(|(_, version)| installed_and_active(version))
}

fn executable(path: &Path) -> bool {
    path.is_file() && accessat(CWD, path, Access::EXEC_OK, AtFlags::EACCESS).is_ok()
}

fn which(name: &str) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    env::split_paths(&path)
        .map(|p| p.join(name))
        .find(|p| executable(p))
        .and_then(|p| std::path::absolute(p).ok())
}

// Some backends symlink a binary out of its install directory. Others expose
// the same install through a version alias or a linked installation.
fn belongs(binary: &Path, root: &Path) -> bool {
    let Ok(root) = root.canonicalize() else {
        return false;
    };
    binary
        .parent()
        .and_then(|p| p.canonicalize().ok())
        .is_some_and(|p| p.starts_with(&root))
        || binary.canonicalize().is_ok_and(|p| p.starts_with(&root))
}

#[derive(Debug)]
enum LookupError {
    Missing,
    Shim(PathBuf),
}

impl fmt::Display for LookupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => write!(f, "no executable on PATH"),
            Self::Shim(path) => write!(f, "mise could not resolve shim {}", path.display()),
        }
    }
}

fn selected_binary(name: &str, mise: &Path) -> std::result::Result<PathBuf, LookupError> {
    let path = which(name).ok_or(LookupError::Missing)?;
    if name != "mise" && path.canonicalize().is_ok_and(|p| p == mise) {
        let resolve = || {
            let out = Command::new(mise)
                .args(["--dry-run", "which", name])
                .output()
                .ok()?;
            if !out.status.success() {
                return None;
            }
            let target = PathBuf::from(std::str::from_utf8(&out.stdout).ok()?.trim_end());
            (target.is_absolute() && executable(&target)).then_some(target)
        };
        return resolve().ok_or(LookupError::Shim(path));
    }
    Ok(path)
}

/// Recheck the shell's command path on Tab, including a mise shim whose target
/// can change independently of its inode.
pub fn still_selected(name: &str, visible: &Path, root: &Path) -> bool {
    if executable(visible) && belongs(visible, root) {
        return true;
    }
    let Some(mise) = which("mise").and_then(|p| p.canonicalize().ok()) else {
        return false;
    };
    visible.canonicalize().is_ok_and(|p| p == mise)
        && selected_binary(name, &mise).is_ok_and(|p| belongs(&p, root))
}

fn bundled_source(root: &Path, source: &registry::Bundled) -> Option<PathBuf> {
    // Follow a linked installation root, without following directory symlink cycles.
    let root = root.canonicalize().ok()?;
    if let Some(path) = source.path.as_ref().map(|path| root.join(path)) {
        if path.is_file() {
            return Some(path);
        }
    }
    let filename = std::ffi::OsStr::new(source.filename.as_deref()?);
    walkdir::WalkDir::new(root)
        .sort_by_file_name()
        .into_iter()
        .filter_map(|e| e.ok())
        .find(|e| e.file_name() == filename && e.path().is_file())
        .map(|e| e.into_path())
}

fn generator_path(
    program: &str,
    binary: &Path,
    root: &Path,
    helper: Option<&Path>,
    mise: &Path,
) -> Option<PathBuf> {
    if let Some(path) = helper.filter(|p| p.ends_with(program)) {
        return Some(path.to_owned());
    }
    // An alias may win PATH while its canonical name is shadowed.
    let sibling = binary.with_file_name(program);
    if executable(&sibling) && belongs(&sibling, root) {
        return Some(sibling);
    }
    selected_binary(program, mise)
        .ok()
        .filter(|p| belongs(p, root))
}

fn skip(explain: bool, name: &str, tool: &str, reason: &SkipReason<'_>) {
    if explain {
        println!("skip {name} ({tool}): {reason}");
    }
}

fn installed_and_active(install: &Installation) -> bool {
    install.active != Some(false)
        && install.installed != Some(false)
        && install.install_path.is_absolute()
        && install.version != "system"
}

fn tool_names_match(id: &str, name: &str) -> bool {
    id == name || (!name.contains(':') && short_name(id) == name)
}

struct Offer<'a> {
    rank: (bool, bool),
    tool: &'a str,
    selection: Selection,
}

fn inventory() -> Result<(PathBuf, Inventory)> {
    let mise = which("mise")
        .ok_or("mise is missing from PATH")?
        .canonicalize()?;
    let output = Command::new(&mise)
        .args(["--dry-run", "ls", "--installed", "--json", "--current"])
        .output()?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr)
            .trim()
            .to_string()
            .into());
    }
    Ok((mise, serde_json::from_slice(&output.stdout)?))
}

enum SkipReason<'a> {
    NoRecipe(Shell),
    HelperUnavailable {
        required: &'a str,
        err: LookupError,
    },
    Lookup(LookupError),
    OutsideInstall(&'a Path),
    BundledMissing {
        bundled: &'a registry::Bundled,
        root: &'a Path,
    },
    GeneratorUnavailable {
        program: &'a str,
        root: &'a Path,
    },
    Superseded(&'a str),
}

impl fmt::Display for SkipReason<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoRecipe(shell) => write!(f, "no recipe for {shell}"),
            Self::HelperUnavailable { required, err } => {
                write!(f, "required helper '{required}' unavailable ({err})")
            }
            Self::Lookup(err) => write!(f, "{err}"),
            Self::OutsideInstall(binary) => write!(
                f,
                "PATH resolves to {} outside its active install directories",
                binary.display()
            ),
            Self::BundledMissing { bundled, root } => {
                let searched = bundled
                    .path
                    .iter()
                    .map(|p| p.display().to_string())
                    .chain(
                        bundled
                            .filename
                            .iter()
                            .map(|f| format!("any file named {f}")),
                    )
                    .collect::<Vec<_>>()
                    .join(" or ");
                write!(
                    f,
                    "bundled completion missing under {} (looked for {searched})",
                    root.display()
                )
            }
            Self::GeneratorUnavailable { program, root } => {
                write!(f, "generator '{program}' unavailable in {}", root.display())
            }
            Self::Superseded(winner) => write!(f, "recipe for '{winner}' takes precedence"),
        }
    }
}

fn active_installs<'a>(
    tool: &'a str,
    entry: &'a registry::Entry,
    inventory: &'a Inventory,
    registry: &registry::Registry,
) -> Vec<&'a Installation> {
    versions(inventory, tool)
        .chain(
            entry
                .provided_by
                .iter()
                .flat_map(|provider| versions(inventory, provider)),
        )
        .filter_map(|(id, install)| {
            // An exact entry replaces the short-name entry for this
            // installation. Independent companion entries can still use it.
            let shadowed = id != tool
                && tool_names_match(id, tool)
                && (registry.entries.contains_key(id) || registry.disabled.contains(id));
            (!shadowed).then_some(install)
        })
        .collect()
}

fn select_source<'a>(
    recipe: &'a registry::Recipe,
    binary: &Path,
    install: &'a Installation,
    helper: Option<&Path>,
    mise: &Path,
) -> std::result::Result<(PathBuf, Option<registry::Generator>), SkipReason<'a>> {
    match recipe {
        registry::Recipe::Bundled(bundled) => bundled_source(&install.install_path, bundled)
            .map(|source| (source, None))
            .ok_or(SkipReason::BundledMissing {
                bundled,
                root: &install.install_path,
            }),
        registry::Recipe::Generate(generator) => {
            let program = &generator.argv[0];
            generator_path(program, binary, &install.install_path, helper, mise)
                .map(|source| (source, Some(generator.clone())))
                .ok_or(SkipReason::GeneratorUnavailable {
                    program,
                    root: &install.install_path,
                })
        }
    }
}

fn insert_offer<'a>(
    offers: &mut BTreeMap<&'a str, Offer<'a>>,
    explain: bool,
    name: &'a str,
    next: Offer<'a>,
) {
    match offers.entry(name) {
        Entry::Vacant(offer) => {
            offer.insert(next);
        }
        Entry::Occupied(mut offer) => {
            if next.rank < offer.get().rank {
                let loser = offer.get().tool;
                skip(explain, name, loser, &SkipReason::Superseded(next.tool));
                offer.insert(next);
            } else {
                let winner = offer.get().tool;
                skip(explain, name, next.tool, &SkipReason::Superseded(winner));
            }
        }
    }
}

fn offers<'a>(
    shell: Shell,
    explain: bool,
    mise: &Path,
    inventory: &Inventory,
    registry: &'a registry::Registry,
) -> BTreeMap<&'a str, Offer<'a>> {
    let mut offers = BTreeMap::new();
    for (tool, entry) in &registry.entries {
        let active = active_installs(tool, entry, inventory, registry);
        if active.is_empty() {
            continue;
        }
        let canonical = entry.completion_name.as_ref().unwrap_or(tool);
        let names = || std::iter::once(canonical).chain(&entry.aliases);
        let Some(recipe) = entry.recipe(shell, tool) else {
            for name in names() {
                skip(explain, name, tool, &SkipReason::NoRecipe(shell));
            }
            continue;
        };
        let helper = match &entry.requires {
            Some(required) => match selected_binary(required, mise) {
                Ok(path) => Some(path),
                Err(err) => {
                    let reason = SkipReason::HelperUnavailable { required, err };
                    for name in names() {
                        skip(explain, name, tool, &reason);
                    }
                    continue;
                }
            },
            None => None,
        };
        for name in names() {
            let binary = match selected_binary(name, mise) {
                Ok(path) => path,
                Err(err) => {
                    skip(explain, name, tool, &SkipReason::Lookup(err));
                    continue;
                }
            };
            let Some(install) = active.iter().find(|i| belongs(&binary, &i.install_path)) else {
                skip(explain, name, tool, &SkipReason::OutsideInstall(&binary));
                continue;
            };
            let (source, generator) =
                match select_source(&recipe, &binary, install, helper.as_deref(), mise) {
                    Ok(selected) => selected,
                    Err(reason) => {
                        skip(explain, name, tool, &reason);
                        continue;
                    }
                };
            let selection = Selection {
                shell,
                canonical: canonical.clone(),
                root: install.install_path.clone(),
                version: install.version.clone(),
                source,
                generator,
                helper: helper.clone(),
            };
            // Canonical command entries take priority over another tool's alias.
            let next = Offer {
                rank: (name != canonical, tool != name),
                tool,
                selection,
            };
            insert_offer(&mut offers, explain, name, next);
        }
    }
    offers
}

pub fn completion(shell: Shell, name: &str) -> Result<(String, Selection)> {
    let (mise, inventory) = inventory()?;
    let registry = registry::load()?;
    let offer = offers(shell, false, &mise, &inventory, &registry)
        .remove(name)
        .ok_or_else(|| {
            format!("no {shell} recipe selected for {name}; run plan --explain {shell}")
        })?;
    Ok((offer.tool.to_owned(), offer.selection))
}

pub fn plan(shell: Shell, explain: bool) -> Result<()> {
    let registry = registry::load()?;
    let (mise, inventory) = inventory()?;
    if explain {
        match &registry.custom_path {
            Some(path) => println!("registry: built-in + {}", path.display()),
            None => println!("registry: built-in"),
        }
    }
    let offers = offers(shell, explain, &mise, &inventory, &registry);
    if explain {
        for (id, versions) in &inventory {
            if !versions.iter().any(installed_and_active) {
                continue;
            }
            if registry.disabled.contains(id)
                || (!registry.entries.contains_key(id)
                    && registry.disabled.contains(short_name(id)))
            {
                println!("skip {id}: disabled by custom registry");
            } else if !registry.entries.iter().any(|(tool, entry)| {
                tool_names_match(id, tool)
                    || entry
                        .provided_by
                        .as_ref()
                        .is_some_and(|p| tool_names_match(id, p))
            }) {
                println!("skip {id}: no registry entry");
            }
        }
    }
    for (
        name,
        Offer {
            tool, selection, ..
        },
    ) in offers
    {
        if explain {
            let kind = if selection.generator.is_some() {
                "generator"
            } else {
                "bundled completion"
            };
            let origin = registry
                .describe_origin(tool)
                .map_or_else(String::new, |origin| format!(" [{origin}]"));
            println!(
                "use {name} ({tool}@{}): {kind} {}{origin}",
                selection.version,
                selection.source.display()
            );
        } else {
            println!(
                "__mac_offer {} {} {}",
                shell.quote(name),
                shell.quote(&selection.canonical),
                shell.quote(&serde_json::to_string(&selection)?)
            );
        }
    }
    Ok(())
}
