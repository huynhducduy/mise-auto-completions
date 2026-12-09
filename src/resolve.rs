use super::{ctx, registry, Result, Shell};
use rustix::fs::{accessat, Access, AtFlags, CWD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{btree_map::Entry, BTreeMap, BTreeSet},
    env, fmt,
    io::{self, Read, Seek, Write},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::OnceLock,
    thread,
    time::{Duration, Instant},
};

// mise runs on the prompt path, so a hung mise must not freeze the shell.
const MISE_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const POLL_INTERVAL: Duration = Duration::from_millis(10);
const POLL_START: Duration = Duration::from_micros(500);
const OUTPUT_LIMIT: u64 = 64 * 1024 * 1024;

/// Sleep length for a child-wait loop: short at first so a fast child is noticed
/// promptly, doubling up to `POLL_INTERVAL` so a slow child costs no more CPU.
pub(crate) struct Backoff(Duration);

impl Backoff {
    pub(crate) fn new() -> Self {
        Self(POLL_START)
    }

    /// The next sleep, clamped to `remaining` so it cannot pass the deadline.
    pub(crate) fn next(&mut self, remaining: Duration) -> Duration {
        let step = self.0.min(remaining);
        self.0 = (self.0 * 2).min(POLL_INTERVAL);
        step
    }
}

/// Run `cmd` to completion, killing it once `timeout` passes. The child stays in
/// this process's group so a terminal Ctrl-C reaches it too.
/// Output goes to temporary files so neither stream can block the child.
fn run_with_timeout(cmd: &mut Command, timeout: Duration) -> io::Result<Output> {
    let describe = |cmd: &Command| {
        let mut text = cmd.get_program().to_string_lossy().into_owned();
        for arg in cmd.get_args() {
            text.push(' ');
            text.push_str(&arg.to_string_lossy());
        }
        text
    };
    let mut stdout = tempfile::tempfile()?;
    let mut stderr = tempfile::tempfile()?;
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(stdout.try_clone()?)
        .stderr(stderr.try_clone()?)
        .spawn()?;
    let deadline = Instant::now() + timeout;
    let mut backoff = Backoff::new();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!(
                    "`{}` timed out after {} seconds",
                    describe(cmd),
                    timeout.as_secs_f64()
                ),
            ));
        };
        thread::sleep(backoff.next(remaining));
    };
    let read = |file: &mut std::fs::File| -> io::Result<Vec<u8>> {
        file.rewind()?;
        let mut bytes = Vec::new();
        file.take(OUTPUT_LIMIT).read_to_end(&mut bytes)?;
        Ok(bytes)
    };
    Ok(Output {
        status,
        stdout: read(&mut stdout)?,
        stderr: read(&mut stderr)?,
    })
}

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
    #[serde(deserialize_with = "command_name")]
    pub canonical: String,
    pub root: PathBuf,
    pub version: String,
    pub source: PathBuf,
    pub generator: Option<registry::Generator>,
    pub helper: Option<PathBuf>,
}

fn command_name<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<String, D::Error> {
    let name = String::deserialize(deserializer)?;
    if registry::valid_command_name(&name) {
        Ok(name)
    } else {
        Err(serde::de::Error::custom(format_args!(
            "invalid completion command name {name:?}"
        )))
    }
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

/// The first executable called `name` in `dirs`, in order.
fn find_in_dirs(name: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    dirs.iter()
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|path| executable(path))
}

/// Every active tool's bin directory from one `mise bin-paths` call, so a plan
/// resolves its shims without a `mise which` spawn per name. A failure yields
/// no directories and each name falls back to `mise which`.
fn bin_dirs(mise: &Path) -> &'static [PathBuf] {
    static DIRS: OnceLock<Vec<PathBuf>> = OnceLock::new();
    DIRS.get_or_init(|| {
        run_with_timeout(
            Command::new(mise).args(["--dry-run", "bin-paths"]),
            MISE_TIMEOUT,
        )
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map(|text| text.lines().map(PathBuf::from).collect())
        .unwrap_or_default()
    })
}

fn which_with_mise(name: &str, mise: &Path) -> Option<PathBuf> {
    let out = run_with_timeout(
        Command::new(mise).args(["--dry-run", "which", name]),
        MISE_TIMEOUT,
    )
    .ok()?;
    if !out.status.success() {
        return None;
    }
    let target = PathBuf::from(std::str::from_utf8(&out.stdout).ok()?.trim_end());
    (target.is_absolute() && executable(&target)).then_some(target)
}

fn lookup(
    name: &str,
    mise: &Path,
    resolve_shim: impl FnOnce() -> Option<PathBuf>,
) -> std::result::Result<PathBuf, LookupError> {
    let path = which(name).ok_or(LookupError::Missing)?;
    if name != "mise" && path.canonicalize().is_ok_and(|p| p == mise) {
        return resolve_shim().ok_or(LookupError::Shim(path));
    }
    Ok(path)
}

fn selected_binary(name: &str, mise: &Path) -> std::result::Result<PathBuf, LookupError> {
    lookup(name, mise, || {
        find_in_dirs(name, bin_dirs(mise)).or_else(|| which_with_mise(name, mise))
    })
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
        // One name on Tab: a single `mise which` beats listing every bin dir.
        && lookup(name, &mise, || which_with_mise(name, &mise)).is_ok_and(|p| belongs(&p, root))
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
        .filter_map(std::result::Result::ok)
        .find(|e| e.file_name() == filename && e.path().is_file())
        .map(walkdir::DirEntry::into_path)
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

fn skip(
    out: &mut impl Write,
    explain: bool,
    name: &str,
    tool: &str,
    reason: &SkipReason<'_>,
) -> io::Result<()> {
    if explain {
        writeln!(out, "skip {name} ({tool}): {reason}")?;
    }
    Ok(())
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
    let mise = which("mise").ok_or("mise is missing from PATH")?;
    let mise = ctx(mise.canonicalize(), || {
        format!("resolving {}", mise.display())
    })?;
    let output = run_with_timeout(
        Command::new(&mise).args(["--dry-run", "ls", "--installed", "--json", "--current"]),
        MISE_TIMEOUT,
    )?;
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
    NonUtf8Path,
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
            Self::NonUtf8Path => f.write_str("path is not valid UTF-8"),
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
            // Registry validation guarantees a program; an empty one is skipped.
            let program = generator.program().unwrap_or_default();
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
    out: &mut impl Write,
    offers: &mut BTreeMap<&'a str, Offer<'a>>,
    explain: bool,
    name: &'a str,
    next: Offer<'a>,
) -> io::Result<()> {
    match offers.entry(name) {
        Entry::Vacant(offer) => {
            offer.insert(next);
        }
        Entry::Occupied(mut offer) => {
            if next.rank < offer.get().rank {
                let loser = offer.get().tool;
                skip(
                    out,
                    explain,
                    name,
                    loser,
                    &SkipReason::Superseded(next.tool),
                )?;
                offer.insert(next);
            } else {
                let winner = offer.get().tool;
                skip(
                    out,
                    explain,
                    name,
                    next.tool,
                    &SkipReason::Superseded(winner),
                )?;
            }
        }
    }
    Ok(())
}

fn offers<'a>(
    out: &mut impl Write,
    shell: Shell,
    explain: bool,
    mise: &Path,
    inventory: &Inventory,
    registry: &'a registry::Registry,
) -> io::Result<BTreeMap<&'a str, Offer<'a>>> {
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
                skip(out, explain, name, tool, &SkipReason::NoRecipe(shell))?;
            }
            continue;
        };
        let helper = match &entry.requires {
            Some(required) => match selected_binary(required, mise) {
                Ok(path) => Some(path),
                Err(err) => {
                    let reason = SkipReason::HelperUnavailable { required, err };
                    for name in names() {
                        skip(out, explain, name, tool, &reason)?;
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
                    skip(out, explain, name, tool, &SkipReason::Lookup(err))?;
                    continue;
                }
            };
            let Some(install) = active.iter().find(|i| belongs(&binary, &i.install_path)) else {
                skip(
                    out,
                    explain,
                    name,
                    tool,
                    &SkipReason::OutsideInstall(&binary),
                )?;
                continue;
            };
            let (source, generator) =
                match select_source(&recipe, &binary, install, helper.as_deref(), mise) {
                    Ok(selected) => selected,
                    Err(reason) => {
                        skip(out, explain, name, tool, &reason)?;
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
            insert_offer(out, &mut offers, explain, name, next)?;
        }
    }
    Ok(offers)
}

pub fn completion(shell: Shell, name: &str) -> Result<(String, Selection)> {
    let (mise, inventory) = inventory()?;
    let registry = registry::load()?;
    let offer = offers(&mut io::sink(), shell, false, &mise, &inventory, &registry)?
        .remove(name)
        .ok_or_else(|| {
            format!("no {shell} recipe selected for {name}; run plan --explain {shell}")
        })?;
    Ok((offer.tool.to_owned(), offer.selection))
}

fn render_offer(
    shell: Shell,
    explain: bool,
    name: &str,
    tool: &str,
    selection: &Selection,
    origin: &str,
) -> serde_json::Result<String> {
    let json = serde_json::to_string(selection)?;
    if explain {
        let kind = if selection.generator.is_some() {
            "generator"
        } else {
            "bundled completion"
        };
        Ok(format!(
            "use {name} ({tool}@{}): {kind} {}{origin}",
            selection.version,
            selection.source.display()
        ))
    } else {
        Ok(format!(
            "__mise_auto_completions_offer {} {} {}",
            shell.quote(name),
            shell.quote(&selection.canonical),
            shell.quote(&json)
        ))
    }
}

/// What a registry registers for one tool and shell: the fields that decide
/// the offer, and the active installs it applies to.
#[derive(PartialEq, Eq)]
struct Registration<'a> {
    /// `Recipe` has no `PartialEq` and lives in `registry.rs`, so the expanded
    /// recipe is compared through its `Debug` text. Its maps are ordered, so
    /// the text is deterministic.
    recipe: String,
    canonical: &'a str,
    aliases: BTreeSet<&'a str>,
    provided_by: Option<&'a str>,
    requires: Option<&'a str>,
    installs: BTreeSet<(&'a Path, &'a str)>,
}

impl<'a> Registration<'a> {
    /// `None` when `registry` registers nothing for `tool` in `shell`: no
    /// entry, no recipe for the shell, or no active install. Only the entries
    /// and the inventory are read, so a registry from an untrusted file is
    /// never probed.
    fn of(
        shell: Shell,
        tool: &'a str,
        inventory: &'a Inventory,
        registry: &'a registry::Registry,
    ) -> Option<Self> {
        let entry = registry.entries.get(tool)?;
        let recipe = entry.recipe(shell, tool)?;
        let installs: BTreeSet<_> = active_installs(tool, entry, inventory, registry)
            .into_iter()
            .map(|install| (install.install_path.as_path(), install.version.as_str()))
            .collect();
        if installs.is_empty() {
            return None;
        }
        Some(Self {
            recipe: format!("{recipe:?}"),
            canonical: entry.completion_name.as_deref().unwrap_or(tool),
            aliases: entry.aliases.iter().map(String::as_str).collect(),
            provided_by: entry.provided_by.as_deref(),
            requires: entry.requires.as_deref(),
            installs,
        })
    }

    fn names(&self) -> impl Iterator<Item = &'a str> + '_ {
        std::iter::once(self.canonical).chain(self.aliases.iter().copied())
    }
}

/// Commands whose registration would differ if the skipped project registry
/// were trusted.
///
/// This compares the two registries' entries and mise's active tools, all
/// already in memory. It must not call `offers`, `selected_binary`, `which`,
/// `find_in_dirs`, `bundled_source` or `select_source` for `if_trusted`: those
/// look up PATH, spawn `mise which` and scan install directories, and the names
/// they would use (a generator program, `requires`, aliases, a bundled path)
/// come from a file the user has not approved. The comparison cannot tell that
/// a command's binary or bundled completion turns out to be unavailable, so it
/// can name a command that the file would not register after all.
fn untrusted_effects(
    shell: Shell,
    inventory: &Inventory,
    registry: &registry::Registry,
) -> Vec<String> {
    let Some(if_trusted) = registry
        .untrusted
        .as_ref()
        .and_then(|untrusted| untrusted.if_trusted.as_deref())
    else {
        return Vec::new();
    };
    // A disabled tool has no entry, so it needs no key of its own. Disabling
    // or adding an exact entry changes which installs another tool's entry
    // applies to, and `Registration::installs` records that.
    let tools: BTreeSet<&str> = registry
        .entries
        .keys()
        .chain(if_trusted.entries.keys())
        .map(String::as_str)
        .collect();
    let mut names = BTreeSet::new();
    for tool in tools {
        let current = Registration::of(shell, tool, inventory, registry);
        let proposed = Registration::of(shell, tool, inventory, if_trusted);
        if current != proposed {
            names.extend(
                [&current, &proposed]
                    .into_iter()
                    .flatten()
                    .flat_map(Registration::names)
                    .map(str::to_owned),
            );
        }
    }
    names.into_iter().collect()
}

/// `text` with every control and invisible formatting character, and every
/// backslash, written as an escape sequence, so an escape in the output is
/// never ambiguous. A project directory name is attacker-controlled, so it must
/// not reach a plan line, which the fish hook splits at newlines, or a terminal
/// as raw bytes. Other characters, such as non-ASCII letters, stay as they are.
fn printable(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        // Bidirectional controls, zero-width characters and the byte order mark
        // are format characters, not control characters, but can disguise text.
        let invisible = matches!(
            c,
            '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}'
        );
        if c.is_control() || invisible || c == '\\' {
            escaped.extend(c.escape_default());
        } else {
            escaped.push(c);
        }
    }
    escaped
}

/// The plan line that reports a skipped project registry. Each hook defines
/// `__mise_auto_completions_untrusted`, but a shell that sourced an older copy
/// of the hook does not, so the call is guarded and a missing function is
/// ignored without output. The guard is an `if` with no `else`, which succeeds
/// when it skips the call, so `set -e` in a user's shell does not trip on it.
/// zsh and bash evaluate the whole plan as one string, so their `if` spans
/// three lines and the call keeps a line that starts with the function name.
/// Fish evaluates the plan one line at a time, so its `if` fits on one line.
fn untrusted_line(shell: Shell, key: &str, message: &str) -> String {
    let call = format!(
        "__mise_auto_completions_untrusted {key} {}",
        shell.quote(message)
    );
    match shell {
        Shell::Zsh => {
            format!("if (( $+functions[__mise_auto_completions_untrusted] )); then\n{call}\nfi")
        }
        Shell::Bash => {
            format!("if declare -F __mise_auto_completions_untrusted >/dev/null; then\n{call}\nfi")
        }
        Shell::Fish => {
            format!("if functions -q __mise_auto_completions_untrusted; {call}; end")
        }
    }
}

pub fn plan(out: &mut impl Write, shell: Shell, explain: bool) -> Result<()> {
    let registry = registry::load()?;
    let (mise, inventory) = inventory()?;
    if explain {
        write!(out, "registry: built-in")?;
        for path in &registry.custom_paths {
            write!(out, " + {}", path.display())?;
        }
        writeln!(out)?;
        if let Some((path, reason)) = &registry.unreadable_project {
            let path = printable(&path.to_string_lossy());
            writeln!(out, "skip {path}: {}", printable(reason))?;
        }
    }
    if let Some(untrusted) = &registry.untrusted {
        let affected = untrusted_effects(shell, &inventory, &registry);
        let path = printable(&untrusted.path.to_string_lossy());
        let status = if untrusted.changed {
            "changed since you trusted it"
        } else {
            "not trusted"
        };
        if explain {
            write!(out, "skip {path}: {status}")?;
            if !affected.is_empty() {
                write!(
                    out,
                    "; would change completions for {}",
                    printable(&affected.join(", "))
                )?;
            }
            writeln!(out)?;
        } else if !affected.is_empty() {
            // The hook shows this once per shell session for each distinct
            // set of affected commands, so it speaks up when mise's active
            // tools change what the file would do, not at every prompt.
            let mut key = Sha256::new();
            key.update(untrusted.path.as_os_str().as_bytes());
            // An edit after approval is a new event even when it affects the
            // same commands as before.
            key.update([u8::from(untrusted.changed)]);
            for name in &affected {
                key.update([0]);
                key.update(name.as_bytes());
            }
            let message = format!(
                "mise-auto-completions: skipped {path}: {status}. It would change completions for {}. Review it, then run `mise-auto-completions trust`.",
                printable(&affected.join(", "))
            );
            writeln!(
                out,
                "{}",
                untrusted_line(shell, &format!("{:x}", key.finalize()), &message)
            )?;
        }
    }
    let offers = offers(out, shell, explain, &mise, &inventory, &registry)?;
    if explain {
        for (id, versions) in &inventory {
            if !versions.iter().any(installed_and_active) {
                continue;
            }
            if registry.disabled.contains(id)
                || (!registry.entries.contains_key(id)
                    && registry.disabled.contains(short_name(id)))
            {
                writeln!(out, "skip {id}: disabled by custom registry")?;
            } else if !registry.entries.iter().any(|(tool, entry)| {
                tool_names_match(id, tool)
                    || entry
                        .provided_by
                        .as_ref()
                        .is_some_and(|p| tool_names_match(id, p))
            }) {
                writeln!(out, "skip {id}: no registry entry")?;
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
        let origin = if explain {
            registry
                .describe_origin(tool)
                .map_or_else(String::new, |origin| format!(" [{origin}]"))
        } else {
            String::new()
        };
        match render_offer(shell, explain, name, tool, &selection, &origin) {
            Ok(line) => writeln!(out, "{line}")?,
            Err(_) => skip(out, explain, name, tool, &SkipReason::NonUtf8Path)?,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn printable_escapes_controls_and_keeps_text() {
        assert_eq!(
            printable("a\nb\r\x1b[0m\u{9b}\\n\u{202e}"),
            "a\\nb\\r\\u{1b}[0m\\u{9b}\\\\n\\u{202e}"
        );
        assert_eq!(
            printable("caf\u{e9} \u{4e2d}\u{6587} 'q' $(x)"),
            "caf\u{e9} \u{4e2d}\u{6587} 'q' $(x)"
        );
    }

    #[test]
    fn backoff_doubles_to_the_cap_and_respects_the_deadline() {
        let mut backoff = Backoff::new();
        let far = Duration::from_secs(60);
        let steps: Vec<_> = (0..8).map(|_| backoff.next(far)).collect();
        let micros: Vec<_> = steps.iter().map(Duration::as_micros).collect();
        assert_eq!(
            micros,
            [500, 1000, 2000, 4000, 8000, 10_000, 10_000, 10_000]
        );
        let left = Duration::from_micros(300);
        assert_eq!(backoff.next(left), left);
        assert_eq!(backoff.next(Duration::ZERO), Duration::ZERO);
    }

    fn installation(version: &str, path: &str) -> Installation {
        Installation {
            version: version.into(),
            install_path: PathBuf::from(path),
            installed: None,
            active: None,
        }
    }

    #[test]
    fn short_name_returns_id_without_backend() {
        assert_eq!(short_name("yq"), "yq");
    }

    #[test]
    fn short_name_strips_aqua_owner() {
        assert_eq!(short_name("aqua:mikefarah/yq"), "yq");
    }

    #[test]
    fn short_name_strips_github_owner() {
        assert_eq!(short_name("github:owner/repo"), "repo");
    }

    #[test]
    fn short_name_keeps_backend_package_without_owner() {
        assert_eq!(short_name("cargo:ripgrep"), "ripgrep");
    }

    #[test]
    fn short_name_drops_numeric_version_suffix() {
        assert_eq!(short_name("pipx:foo/1.2.3"), "foo");
    }

    #[test]
    fn short_name_drops_v_prefixed_version_suffix() {
        assert_eq!(short_name("pipx:foo/v1.2"), "foo");
    }

    #[test]
    fn short_name_drops_latest_suffix() {
        assert_eq!(short_name("pipx:foo/latest"), "foo");
    }

    #[test]
    fn short_name_keeps_name_that_only_starts_with_v() {
        assert_eq!(short_name("github:owner/vim"), "vim");
    }

    #[test]
    fn short_name_keeps_name_with_digits_and_letters() {
        assert_eq!(short_name("github:owner/k9s"), "k9s");
    }

    #[test]
    fn short_name_keeps_lone_version_like_package() {
        assert_eq!(short_name("cargo:1.2.3"), "1.2.3");
    }

    #[test]
    fn short_name_uses_last_segment_of_scoped_npm_package() {
        assert_eq!(short_name("npm:@scope/pkg"), "pkg");
    }

    #[test]
    fn tool_names_match_accepts_identical_ids() {
        assert!(tool_names_match("aqua:mikefarah/yq", "aqua:mikefarah/yq"));
        assert!(tool_names_match("yq", "yq"));
    }

    #[test]
    fn tool_names_match_accepts_short_name_for_backend_id() {
        assert!(tool_names_match("aqua:mikefarah/yq", "yq"));
        assert!(tool_names_match("github:owner/repo", "repo"));
    }

    #[test]
    fn tool_names_match_accepts_short_name_ignoring_version_suffix() {
        assert!(tool_names_match("pipx:foo/1.2.3", "foo"));
    }

    #[test]
    fn tool_names_match_rejects_different_short_name() {
        assert!(!tool_names_match("aqua:mikefarah/yq", "jq"));
    }

    #[test]
    fn tool_names_match_rejects_owner_as_name() {
        assert!(!tool_names_match("aqua:mikefarah/yq", "mikefarah"));
    }

    #[test]
    fn tool_names_match_rejects_partial_name() {
        assert!(!tool_names_match("aqua:mikefarah/yq", "y"));
    }

    #[test]
    fn tool_names_match_requires_exact_id_for_backend_qualified_name() {
        assert!(!tool_names_match(
            "aqua:mikefarah/yq",
            "github:mikefarah/yq"
        ));
        assert!(!tool_names_match("aqua:mikefarah/yq", "aqua:other/yq"));
    }

    #[test]
    fn installed_and_active_accepts_unspecified_flags() {
        assert!(installed_and_active(&installation("1.0.0", "/opt/tool")));
    }

    #[test]
    fn installed_and_active_accepts_explicitly_true_flags() {
        let mut install = installation("1.0.0", "/opt/tool");
        install.installed = Some(true);
        install.active = Some(true);
        assert!(installed_and_active(&install));
    }

    #[test]
    fn installed_and_active_rejects_inactive() {
        let mut install = installation("1.0.0", "/opt/tool");
        install.active = Some(false);
        assert!(!installed_and_active(&install));
    }

    #[test]
    fn installed_and_active_rejects_not_installed() {
        let mut install = installation("1.0.0", "/opt/tool");
        install.installed = Some(false);
        assert!(!installed_and_active(&install));
    }

    #[test]
    fn installed_and_active_rejects_relative_install_path() {
        assert!(!installed_and_active(&installation("1.0.0", "tool")));
        assert!(!installed_and_active(&installation("1.0.0", "")));
    }

    #[test]
    fn installed_and_active_rejects_system_version() {
        assert!(!installed_and_active(&installation("system", "/opt/tool")));
    }

    fn exe(dir: &Path, name: &str, mode: u32) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(&path, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        path
    }

    #[test]
    fn find_in_dirs_returns_first_directory_with_the_executable() {
        let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        exe(one.path(), "other", 0o755);
        let wanted = exe(two.path(), "tool", 0o755);
        exe(two.path(), "other", 0o755);
        let dirs = [one.path().to_owned(), two.path().to_owned()];
        assert_eq!(find_in_dirs("tool", &dirs), Some(wanted));
        assert_eq!(find_in_dirs("other", &dirs), Some(one.path().join("other")));
    }

    #[test]
    fn find_in_dirs_skips_non_executable_and_missing_entries() {
        let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        exe(one.path(), "tool", 0o644);
        std::fs::create_dir(one.path().join("dir")).unwrap();
        let wanted = exe(two.path(), "tool", 0o755);
        let dirs = [
            one.path().join("missing"),
            one.path().to_owned(),
            two.path().to_owned(),
        ];
        assert_eq!(find_in_dirs("tool", &dirs), Some(wanted));
        assert_eq!(find_in_dirs("dir", &dirs), None);
        assert_eq!(find_in_dirs("absent", &dirs), None);
    }
}

#[cfg(all(test, unix))]
mod render_offer_tests {
    use super::*;
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    fn selection(root: PathBuf) -> Selection {
        Selection {
            shell: Shell::Bash,
            canonical: "tool".into(),
            source: root.join("tool.bash"),
            root,
            version: "1.0.0".into(),
            generator: None,
            helper: None,
        }
    }

    #[test]
    fn non_utf8_path_skips_only_that_offer() {
        let bad = selection(PathBuf::from(OsStr::from_bytes(b"/opt/\xff/tool")));
        let good = selection(PathBuf::from("/opt/tool"));
        for explain in [false, true] {
            assert!(render_offer(Shell::Bash, explain, "bad", "bad", &bad, "").is_err());
            let line = render_offer(Shell::Bash, explain, "good", "good", &good, "").unwrap();
            assert!(line.starts_with(if explain {
                "use good"
            } else {
                "__mise_auto_completions_offer"
            }));
        }
    }
}

#[cfg(test)]
mod run_with_timeout_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn script(dir: &Path, body: &str) -> PathBuf {
        let path = dir.join("mise");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[test]
    fn hung_command_times_out_and_is_killed() {
        let dir = tempfile::tempdir().unwrap();
        let fake = script(dir.path(), "exec sleep 30");
        let started = Instant::now();
        let err = run_with_timeout(
            Command::new(&fake).args(["--dry-run", "ls"]),
            Duration::from_millis(200),
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        let message = err.to_string();
        assert!(message.contains("mise --dry-run ls"), "{message}");
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn completed_command_returns_output_and_status() {
        let dir = tempfile::tempdir().unwrap();
        let fake = script(dir.path(), "echo out; echo err >&2; exit 3");
        let output = run_with_timeout(&mut Command::new(&fake), Duration::from_secs(5)).unwrap();
        assert_eq!(output.status.code(), Some(3));
        assert_eq!(output.stdout, b"out\n");
        assert_eq!(output.stderr, b"err\n");
    }
}

#[cfg(test)]
mod selection_tests {
    use super::*;
    use serde_json::json;

    fn selection(canonical: &str, argv: serde_json::Value) -> String {
        json!({
            "shell": "zsh",
            "canonical": canonical,
            "root": "/root",
            "version": "1",
            "source": "/root/tool",
            "generator": {"argv": argv, "env": {}},
            "helper": null,
        })
        .to_string()
    }

    #[test]
    fn selection_rejects_empty_argv() {
        let parsed: Selection =
            serde_json::from_str(&selection("tool", json!(["tool", "completion"]))).unwrap();
        assert_eq!(parsed.generator.unwrap().program(), Some("tool"));

        let error = serde_json::from_str::<Selection>(&selection("tool", json!([])))
            .unwrap_err()
            .to_string();
        assert!(error.contains("first argv element"), "{error}");
    }

    #[test]
    fn selection_rejects_unsafe_canonical_names() {
        for name in ["", "-tool", ".", "..", "../tool", "a/b", "a b"] {
            let error = serde_json::from_str::<Selection>(&selection(name, json!(["tool"])))
                .unwrap_err()
                .to_string();
            assert!(error.contains("invalid completion command name"), "{error}");
        }
    }
}
