use super::{trust, Result, Shell};
use serde::{
    de::{self, Error as _, MapAccess, SeqAccess, Visitor},
    Deserialize, Deserializer, Serialize,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fmt, fs,
    io::{self, Read},
    marker::PhantomData,
    os::unix::fs::OpenOptionsExt,
    path::{Component, Path, PathBuf},
};

const SCHEMA_VERSION: u32 = 2;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(try_from = "GeneratorForm")]
pub struct Generator {
    pub argv: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
}

/// Wire form of a generator. Registry recipes convert it without a check so
/// that `Recipe::validate` can report an empty argv with the entry's context.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GeneratorForm {
    argv: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

impl GeneratorForm {
    fn unchecked(self) -> Generator {
        Generator {
            argv: self.argv,
            env: self.env,
        }
    }
}

impl TryFrom<GeneratorForm> for Generator {
    type Error = &'static str;

    fn try_from(form: GeneratorForm) -> std::result::Result<Self, Self::Error> {
        if form.argv.is_empty() {
            return Err("a generator needs an executable as the first argv element");
        }
        Ok(form.unchecked())
    }
}

impl Generator {
    pub fn program(&self) -> Option<&str> {
        self.argv.split_first().map(|(program, _)| program.as_str())
    }

    pub fn args(&self) -> &[String] {
        self.argv.split_first().map_or(&[], |(_, args)| args)
    }
}

/// Completion command names become shell bindings and cache file names.
pub fn valid_command_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && !matches!(name, "." | "..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.+@".contains(&b))
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bundled {
    pub path: Option<PathBuf>,
    pub filename: Option<String>,
}

#[derive(Clone, Debug)]
pub enum Recipe {
    Generate(Generator),
    Bundled(Bundled),
}

/// Dispatches on the shape of the value instead of `#[serde(untagged)]`, so
/// errors name the offending field or type rather than "did not match any variant".
impl<'de> Deserialize<'de> for Recipe {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct RecipeVisitor;

        impl<'de> Visitor<'de> for RecipeVisitor {
            type Value = Recipe;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a recipe: an argv array, a generator table, or a bundled table")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> std::result::Result<Recipe, A::Error> {
                let argv = Vec::deserialize(de::value::SeqAccessDeserializer::new(seq))?;
                Ok(Recipe::Generate(Generator {
                    argv,
                    env: BTreeMap::new(),
                }))
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> std::result::Result<Recipe, A::Error> {
                let table = toml::Table::deserialize(de::value::MapAccessDeserializer::new(map))?;
                let has = |keys: &[&str]| keys.iter().any(|key| table.contains_key(*key));
                if has(&["path", "filename"]) {
                    Bundled::deserialize(table)
                        .map(Recipe::Bundled)
                        .map_err(A::Error::custom)
                } else if has(&["argv", "env"]) {
                    GeneratorForm::deserialize(table)
                        .map(|form| Recipe::Generate(form.unchecked()))
                        .map_err(A::Error::custom)
                } else {
                    let found = table
                        .keys()
                        .map(|key| format!("`{key}`"))
                        .collect::<Vec<_>>();
                    Err(A::Error::custom(format!(
                        "recipe table has no recognized field (found {}), expected `argv` \
                         (optionally `env`) for a generator, or `path`/`filename` for a bundled file",
                        if found.is_empty() {
                            "none".to_string()
                        } else {
                            found.join(", ")
                        }
                    )))
                }
            }
        }

        deserializer.deserialize_any(RecipeVisitor)
    }
}

fn named_recipe<'de, D: Deserializer<'de>>(
    deserializer: D,
    shell: &str,
) -> std::result::Result<Option<Recipe>, D::Error> {
    Option::deserialize(deserializer).map_err(|error| D::Error::custom(format!("{shell}: {error}")))
}

fn zsh_recipe<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<Option<Recipe>, D::Error> {
    named_recipe(d, "zsh")
}

fn bash_recipe<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<Option<Recipe>, D::Error> {
    named_recipe(d, "bash")
}

fn fish_recipe<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<Option<Recipe>, D::Error> {
    named_recipe(d, "fish")
}

fn relative_path(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
}

impl Recipe {
    fn expand(&self, tool: &str) -> Self {
        let expand = |value: &String| value.replace("{}", tool);
        match self {
            Self::Generate(gen) => Self::Generate(Generator {
                argv: gen.argv.iter().map(expand).collect(),
                env: gen
                    .env
                    .iter()
                    .map(|(key, value)| (key.clone(), expand(value)))
                    .collect(),
            }),
            Self::Bundled(source) => Self::Bundled(source.clone()),
        }
    }

    fn validate(&self) -> Result<()> {
        match self {
            Self::Generate(gen) if gen.argv.first().is_none_or(String::is_empty) => {
                Err("a generator needs an executable as the first argv element".into())
            }
            Self::Bundled(source) => {
                if source.path.is_none() && source.filename.is_none() {
                    return Err("a bundled recipe needs path or filename".into());
                }
                if source
                    .path
                    .as_deref()
                    .is_some_and(|path| !relative_path(path))
                {
                    return Err("a bundled path must be relative to the install directory".into());
                }
                if source.filename.as_deref().is_some_and(|filename| {
                    let path = Path::new(filename);
                    !relative_path(path) || path.file_name().is_none_or(|part| part != filename)
                }) {
                    return Err("a bundled filename must be a single basename".into());
                }
                Ok(())
            }
            Self::Generate(_) => Ok(()),
        }
    }
}

#[derive(Clone, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Entry {
    #[serde(deserialize_with = "zsh_recipe")]
    zsh: Option<Recipe>,
    #[serde(deserialize_with = "bash_recipe")]
    bash: Option<Recipe>,
    #[serde(deserialize_with = "fish_recipe")]
    fish: Option<Recipe>,
    pub completion_name: Option<String>,
    pub aliases: Vec<String>,
    pub provided_by: Option<String>,
    pub requires: Option<String>,
    #[serde(skip)]
    origin: EntryOrigin,
}

/// The registry layer that supplied an entry or pattern. Later layers win.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Layer {
    #[default]
    BuiltIn,
    Custom,
    Project,
}

impl Layer {
    fn label(self) -> &'static str {
        match self {
            Self::BuiltIn => "built-in",
            Self::Custom => "custom",
            Self::Project => "project",
        }
    }
}

#[derive(Clone, Default)]
struct EntryOrigin {
    layer: Layer,
    pattern: Option<(String, Layer)>,
}

impl Entry {
    pub fn recipe(&self, shell: Shell, tool: &str) -> Option<Recipe> {
        match shell {
            Shell::Zsh => &self.zsh,
            Shell::Bash => &self.bash,
            Shell::Fish => &self.fish,
        }
        .as_ref()
        .map(|recipe| recipe.expand(tool))
    }

    fn validate(&self, tool: &str) -> Result<()> {
        let canonical = self.completion_name.as_deref().unwrap_or(tool);
        for name in std::iter::once(canonical).chain(self.aliases.iter().map(String::as_str)) {
            // Shell loaders use these names in completion bindings, and the
            // canonical name also becomes part of the cache file's name.
            if !valid_command_name(name) {
                return Err(format!("invalid completion command name {name:?}").into());
            }
        }
        self.validate_recipes()
    }

    fn validate_recipes(&self) -> Result<()> {
        for (shell, recipe) in [
            (Shell::Zsh, &self.zsh),
            (Shell::Bash, &self.bash),
            (Shell::Fish, &self.fish),
        ] {
            if let Some(recipe) = recipe {
                recipe
                    .validate()
                    .map_err(|error| format!("{shell}: {error}"))?;
            }
        }
        Ok(())
    }
}

#[derive(Clone)]
enum Definition {
    Pattern(String),
    Entry(Box<Entry>),
    Enabled(bool),
}

/// Dispatches on the shape of the value instead of `#[serde(untagged)]`, so
/// errors keep serde's `unknown field` / `invalid type` text.
impl<'de> Deserialize<'de> for Definition {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct DefinitionVisitor;

        impl<'de> Visitor<'de> for DefinitionVisitor {
            type Value = Definition;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a pattern name, a boolean, or a table of recipes")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> std::result::Result<Definition, E> {
                Ok(Definition::Pattern(value.to_owned()))
            }

            fn visit_bool<E: de::Error>(self, value: bool) -> std::result::Result<Definition, E> {
                Ok(Definition::Enabled(value))
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                map: A,
            ) -> std::result::Result<Definition, A::Error> {
                Entry::deserialize(de::value::MapAccessDeserializer::new(map))
                    .map(|entry| Definition::Entry(Box::new(entry)))
            }
        }

        deserializer.deserialize_any(DefinitionVisitor)
    }
}

/// Deserializes a table of values, prefixing errors with the offending key.
fn keyed_table<'de, D, T>(
    deserializer: D,
    kind: &'static str,
) -> std::result::Result<BTreeMap<String, T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct KeyedTable<T>(&'static str, PhantomData<T>);

    impl<'de, T: Deserialize<'de>> Visitor<'de> for KeyedTable<T> {
        type Value = BTreeMap<String, T>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "a table of {}s", self.0)
        }

        fn visit_map<A: MapAccess<'de>>(
            self,
            mut map: A,
        ) -> std::result::Result<Self::Value, A::Error> {
            let mut values = BTreeMap::new();
            while let Some(key) = map.next_key::<String>()? {
                let value = map
                    .next_value::<T>()
                    .map_err(|error| A::Error::custom(format!("{} {key:?}: {error}", self.0)))?;
                values.insert(key, value);
            }
            Ok(values)
        }
    }

    deserializer.deserialize_map(KeyedTable(kind, PhantomData))
}

fn patterns_table<'de, D: Deserializer<'de>>(
    d: D,
) -> std::result::Result<BTreeMap<String, Entry>, D::Error> {
    keyed_table(d, "pattern")
}

fn tools_table<'de, D: Deserializer<'de>>(
    d: D,
) -> std::result::Result<BTreeMap<String, Definition>, D::Error> {
    keyed_table(d, "tool")
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RegistryFile {
    schema_version: u32,
    #[serde(default, deserialize_with = "patterns_table")]
    patterns: BTreeMap<String, Entry>,
    #[serde(default, deserialize_with = "tools_table")]
    tools: BTreeMap<String, Definition>,
}

impl RegistryFile {
    fn parse(content: &str) -> Result<Self> {
        let file: Self = toml::from_str(content)?;
        if file.schema_version != SCHEMA_VERSION {
            return Err(format!(
                "unsupported registry schema_version {}, expected {SCHEMA_VERSION}",
                file.schema_version
            )
            .into());
        }
        for (name, pattern) in &file.patterns {
            pattern
                .validate_recipes()
                .map_err(|error| format!("pattern {name:?}: {error}"))?;
        }
        Ok(file)
    }

    /// Apply `layers` on top of this registry in order. A later layer replaces
    /// tools and patterns with the same key from earlier ones. The layers are
    /// only borrowed, so a failed attempt can be repeated with fewer of them.
    fn resolve<'a>(mut self, layers: impl IntoIterator<Item = &'a LayerFile>) -> Result<Registry> {
        let mut registry = Registry::default();
        let mut tool_layers = BTreeMap::new();
        let mut pattern_layers = BTreeMap::new();
        for LayerFile { layer, path, file } in layers {
            registry.custom_paths.push(path.clone());
            tool_layers.extend(file.tools.keys().map(|tool| (tool.clone(), *layer)));
            pattern_layers.extend(file.patterns.keys().map(|name| (name.clone(), *layer)));
            self.tools.extend(file.tools.clone());
            self.patterns.extend(file.patterns.clone());
        }

        for (tool, definition) in self.tools {
            let mut origin = EntryOrigin {
                layer: tool_layers.get(&tool).copied().unwrap_or_default(),
                pattern: None,
            };
            let mut entry = match definition {
                Definition::Entry(entry) => *entry,
                Definition::Pattern(pattern) => {
                    let entry = self
                        .patterns
                        .get(&pattern)
                        .ok_or_else(|| format!("{tool}: unknown pattern {pattern:?}"))?;
                    let layer = pattern_layers.get(&pattern).copied().unwrap_or_default();
                    origin.pattern = Some((pattern, layer));
                    entry.clone()
                }
                Definition::Enabled(false) => {
                    registry.disabled.insert(tool);
                    continue;
                }
                Definition::Enabled(true) => {
                    return Err(
                        format!("{tool}: use false to disable a tool or specify a recipe").into(),
                    );
                }
            };
            entry
                .validate(&tool)
                .map_err(|err| format!("{tool}: {err}"))?;
            entry.origin = origin;
            registry.entries.insert(tool, entry);
        }
        Ok(registry)
    }
}

/// A parsed registry file applied on top of the built-in registry.
struct LayerFile {
    layer: Layer,
    path: PathBuf,
    file: RegistryFile,
}

#[derive(Default)]
pub struct Registry {
    pub entries: BTreeMap<String, Entry>,
    pub disabled: BTreeSet<String>,
    /// Files applied on top of the built-in registry, lowest precedence first.
    pub custom_paths: Vec<PathBuf>,
    /// A project registry file that was skipped because the user has not
    /// approved its current content.
    pub untrusted: Option<Untrusted>,
    /// A project registry file that was skipped because it could not be read:
    /// its path and a short reason. It was neither trusted nor parsed.
    pub unreadable_project: Option<(PathBuf, String)>,
}

/// A skipped project registry file.
pub struct Untrusted {
    pub path: PathBuf,
    /// The user approved an earlier version of this file, so it changed since.
    pub changed: bool,
    /// The registry as it would be with the file applied. `None` when the file
    /// is invalid, so it could not take effect anyway.
    pub if_trusted: Option<Box<Registry>>,
}

impl Registry {
    pub fn describe_origin(&self, tool: &str) -> Option<String> {
        let origin = &self.entries.get(tool)?.origin;
        let layer = origin.layer.label();
        Some(match &origin.pattern {
            Some((name, pattern_layer)) => {
                let pattern_layer = pattern_layer.label();
                format!("{layer} entry, {pattern_layer} pattern {name:?}")
            }
            None => format!("{layer} entry"),
        })
    }
}

#[derive(Debug)]
pub struct CustomRegistryError {
    path: PathBuf,
    source: Box<dyn std::error::Error>,
}

impl CustomRegistryError {
    fn new(path: PathBuf, source: Box<dyn std::error::Error>) -> Self {
        Self { path, source }
    }
}

impl fmt::Display for CustomRegistryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.path.display(), self.source)
    }
}

impl std::error::Error for CustomRegistryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.source.as_ref())
    }
}

/// Candidate files for the user-wide registry, in precedence order. The first
/// one that exists is used.
pub fn custom_paths() -> impl Iterator<Item = PathBuf> {
    let alongside = env::current_exe()
        .ok()
        .and_then(|binary| binary.parent().map(|dir| dir.join("registry.toml")));
    let data_home = env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| env::home_dir().map(|path| path.join(".local/share")));
    alongside
        .into_iter()
        .chain(data_home.map(|path| path.join("mise-auto-completions/registry.toml")))
}

/// Name of the per-project registry file.
pub const PROJECT_FILE: &str = ".mise-auto-completions.toml";

/// Candidate files for the project registry: one per directory from the
/// working directory up to the home directory, nearest first. The first one
/// that exists is used. Outside the home directory the walk goes up to the root.
pub fn project_paths() -> impl Iterator<Item = PathBuf> {
    env::current_dir().ok().into_iter().flat_map(|cwd| {
        let home = env::home_dir();
        // The working directory is a physical path, so a symlinked home
        // directory only contains it under its resolved name.
        let home = home.filter(|home| home.is_absolute()).and_then(|home| {
            if cwd.starts_with(&home) {
                Some(home)
            } else {
                fs::canonicalize(home).ok()
            }
        });
        project_candidates(&cwd, home.as_deref())
    })
}

/// The project file candidates for `cwd`, nearest first. When `cwd` is inside
/// `home` (compared by path components), `home` is the last directory checked,
/// so directories above it, which are shared, cannot supply a file. Otherwise
/// every ancestor up to the root is checked.
fn project_candidates(cwd: &Path, home: Option<&Path>) -> Vec<PathBuf> {
    let top = home.filter(|home| cwd.starts_with(home));
    let mut candidates = Vec::new();
    for dir in cwd.ancestors() {
        candidates.push(dir.join(PROJECT_FILE));
        if Some(dir) == top {
            break;
        }
    }
    candidates
}

/// The project registry file that applies to the working directory. A file
/// that cannot be read still applies, as a skipped one, so this includes it.
pub fn find_project_file() -> Option<PathBuf> {
    project_paths().find(|path| fs::symlink_metadata(path).is_ok())
}

/// The largest project registry file that is read.
pub const MAX_PROJECT_FILE_BYTES: u64 = 1024 * 1024;

fn unreadable(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

/// Read a project registry file as UTF-8 text without trusting what the path
/// names. Anything but a regular file of at most `MAX_PROJECT_FILE_BYTES`
/// is an error, and a missing file is `ErrorKind::NotFound`.
pub fn read_project_file(path: &Path) -> io::Result<String> {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(if fs::symlink_metadata(path).is_ok() {
                unreadable("dangling symbolic link")
            } else {
                error
            });
        }
        Err(error) => return Err(error),
    };
    if !metadata.is_file() {
        return Err(unreadable("not a regular file"));
    }
    // Do not block on a FIFO that replaced the file after the check above.
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(unreadable("not a regular file"));
    }
    let mut content = Vec::new();
    file.take(MAX_PROJECT_FILE_BYTES + 1)
        .read_to_end(&mut content)?;
    if content.len() as u64 > MAX_PROJECT_FILE_BYTES {
        return Err(unreadable("larger than 1 MiB"));
    }
    String::from_utf8(content).map_err(|_| unreadable("not valid UTF-8"))
}

/// A registry file found among the candidates.
enum Found {
    File {
        path: PathBuf,
        /// Whether the user approved this content. Always true when trust is
        /// not required for the layer.
        trusted: bool,
        parsed: Result<RegistryFile>,
    },
    /// A project file that cannot be used, so it is skipped without a trust
    /// decision or a parse.
    Unreadable { path: PathBuf, reason: String },
}

/// Read the first existing file among `paths`. A project file is read under
/// `read_project_file`'s limits, a problem skips it instead of failing, and
/// the result reports whether the user approved its content.
fn read_layer(paths: impl Iterator<Item = PathBuf>, layer: Layer) -> Result<Option<Found>> {
    for path in paths {
        if layer == Layer::Project {
            let content = match read_project_file(&path) {
                Ok(content) => content,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => {
                    return Ok(Some(Found::Unreadable {
                        path,
                        reason: error.to_string(),
                    }))
                }
            };
            // Check the bytes that are parsed, so the file cannot change between the two.
            let trusted = trust::is_trusted(&path, content.as_bytes());
            let parsed = RegistryFile::parse(&content);
            return Ok(Some(Found::File {
                path,
                trusted,
                parsed,
            }));
        }
        let content = match fs::read(&path) {
            Ok(content) => content,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(CustomRegistryError::new(path, error.into()).into()),
        };
        let parsed = String::from_utf8(content)
            .map_err(Into::into)
            .and_then(|content| RegistryFile::parse(&content));
        return Ok(Some(Found::File {
            path,
            trusted: true,
            parsed,
        }));
    }
    Ok(None)
}

/// A parsed registry file as a layer. A parse error names `path`.
fn layer_file(layer: Layer, path: PathBuf, parsed: Result<RegistryFile>) -> Result<LayerFile> {
    match parsed {
        Ok(file) => Ok(LayerFile { layer, path, file }),
        Err(source) => Err(CustomRegistryError::new(path, source).into()),
    }
}

fn embedded_registry() -> Result<RegistryFile> {
    RegistryFile::parse(include_str!("../registry.toml"))
}

/// Apply `layers` on top of `embedded`. A failure names the file of the first
/// layer whose addition causes it, or none when the built-in registry is at
/// fault. The common case resolves once, consuming `embedded`; only a failure
/// builds the registry again, from `rebuild`, to locate the layer.
fn resolve_layers(
    embedded: RegistryFile,
    layers: &[LayerFile],
    rebuild: impl Fn() -> RegistryFile,
) -> Result<Registry> {
    let source = match embedded.resolve(layers) {
        Ok(registry) => return Ok(registry),
        Err(source) => source,
    };
    // `layers[..count]` ending in an error means `layers[count - 1]` caused it.
    for count in 0..layers.len() {
        if let Err(source) = rebuild().resolve(&layers[..count]) {
            return Err(match count.checked_sub(1) {
                Some(last) => CustomRegistryError::new(layers[last].path.clone(), source).into(),
                None => source,
            });
        }
    }
    Err(match layers.last() {
        Some(last) => CustomRegistryError::new(last.path.clone(), source).into(),
        None => source,
    })
}

/// Check that `content` would load as the project registry file `path`, on
/// top of the built-in registry and the selected custom registry.
pub fn validate_project_file(path: &Path, content: &str) -> Result<()> {
    let mut layers = Vec::new();
    if let Some(Found::File { path, parsed, .. }) = read_layer(custom_paths(), Layer::Custom)? {
        layers.push(layer_file(Layer::Custom, path, parsed)?);
    }
    layers.push(layer_file(
        Layer::Project,
        path.to_path_buf(),
        RegistryFile::parse(content),
    )?);
    resolve_layers(embedded_registry()?, &layers, rebuild_embedded)?;
    Ok(())
}

/// The built-in registry, which `embedded_registry` already parsed once.
fn rebuild_embedded() -> RegistryFile {
    embedded_registry().expect("the built-in registry parsed before")
}

pub fn load() -> Result<Registry> {
    let embedded = embedded_registry()?;
    let mut layers = Vec::new();
    let mut untrusted = None;
    let mut unreadable_project = None;
    for (layer, found) in [
        (Layer::Custom, read_layer(custom_paths(), Layer::Custom)?),
        (Layer::Project, read_layer(project_paths(), Layer::Project)?),
    ] {
        let (path, trusted, parsed) = match found {
            None => continue,
            Some(Found::Unreadable { path, reason }) => {
                unreadable_project = Some((path, reason));
                continue;
            }
            Some(Found::File {
                path,
                trusted,
                parsed,
            }) => (path, trusted, parsed),
        };
        if !trusted {
            // Apply nothing from this file. Keep the registry it would produce
            // so the caller can tell whether skipping it matters.
            let if_trusted = parsed.ok().and_then(|file| {
                let file = LayerFile {
                    layer,
                    path: path.clone(),
                    file,
                };
                let registry = embedded
                    .clone()
                    .resolve(layers.iter().chain([&file]))
                    .ok()?;
                Some(Box::new(registry))
            });
            untrusted = Some(Untrusted {
                changed: trust::is_recorded(&path),
                path,
                if_trusted,
            });
            continue;
        }
        layers.push(layer_file(layer, path, parsed)?);
    }
    let mut registry = resolve_layers(embedded, &layers, rebuild_embedded)?;
    registry.untrusted = untrusted;
    registry.unreadable_project = unreadable_project;
    Ok(registry)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_error(content: &str) -> String {
        RegistryFile::parse(content)
            .err()
            .expect("registry should be rejected")
            .to_string()
    }

    #[test]
    fn typos_in_custom_registry_name_the_tool_field_and_type() {
        let error = parse_error(
            "schema_version = 2\n[tools]\nfoo = { zhs = [\"foo\", \"completion\", \"zsh\"] }\n",
        );
        assert!(error.contains("tool \"foo\""), "{error}");
        assert!(error.contains("unknown field `zhs`"), "{error}");
        assert!(!error.contains("untagged"), "{error}");

        let error = parse_error("schema_version = 2\n[tools]\nfoo = { zsh = \"foo\" }\n");
        assert!(error.contains("tool \"foo\""), "{error}");
        assert!(error.contains("zsh:"), "{error}");
        assert!(error.contains("invalid type: string \"foo\""), "{error}");

        let error =
            parse_error("schema_version = 2\n[tools]\nfoo = { zsh = { argvs = [\"x\"] } }\n");
        assert!(error.contains("`argvs`"), "{error}");

        let error = parse_error("schema_version = 2\n[tools]\nfoo = 3\n");
        assert!(error.contains("tool \"foo\""), "{error}");
        assert!(error.contains("invalid type: integer"), "{error}");

        let error = parse_error(
            "schema_version = 2\n[tools]\nfoo = { bash = { argv = [\"foo\"], pth = \"x\" } }\n",
        );
        assert!(error.contains("unknown field `pth`"), "{error}");
    }

    #[test]
    fn registry_retains_arguments_environments_and_bundled_paths() {
        let entries = RegistryFile::parse(include_str!("../registry.toml"))
            .unwrap()
            .resolve([])
            .unwrap()
            .entries;
        let Recipe::Generate(restic) = entries["restic"].recipe(Shell::Zsh, "restic").unwrap()
        else {
            panic!("expected generator")
        };
        assert_eq!(restic.argv, ["restic", "generate", "--zsh-completion", "-"]);

        let Recipe::Generate(bun) = entries["bun"].recipe(Shell::Fish, "bun").unwrap() else {
            panic!("expected generator")
        };
        assert_eq!(bun.argv, ["bun", "completions"]);
        assert_eq!(bun.env["SHELL"], "fish");

        let Recipe::Generate(ipython) = entries["ipython"].recipe(Shell::Bash, "ipython").unwrap()
        else {
            panic!("expected generator")
        };
        assert_eq!(
            ipython.argv,
            ["register-python-argcomplete", "-s", "bash", "ipython"]
        );

        let Recipe::Bundled(tlrc) = entries["tlrc"].recipe(Shell::Zsh, "tlrc").unwrap() else {
            panic!("expected bundled recipe")
        };
        assert_eq!(tlrc.path.unwrap(), Path::new("completions/_tldr"));
        assert_eq!(tlrc.filename.as_deref(), Some("_tldr"));
    }

    fn bundled(path: Option<&str>, filename: Option<&str>) -> Recipe {
        Recipe::Bundled(Bundled {
            path: path.map(PathBuf::from),
            filename: filename.map(String::from),
        })
    }

    fn generate(argv: &[&str]) -> Recipe {
        Recipe::Generate(Generator {
            argv: argv.iter().map(|arg| arg.to_string()).collect(),
            env: BTreeMap::new(),
        })
    }

    fn named(name: &str) -> Entry {
        Entry {
            completion_name: Some(name.into()),
            ..Entry::default()
        }
    }

    #[test]
    fn recipe_accepts_relative_bundled_path() {
        assert!(bundled(Some("completions/_tldr"), None).validate().is_ok());
    }

    #[test]
    fn recipe_rejects_absolute_bundled_path() {
        assert!(bundled(Some("/etc/passwd"), None).validate().is_err());
    }

    #[test]
    fn recipe_rejects_parent_dir_in_bundled_path() {
        assert!(bundled(Some("../escape"), None).validate().is_err());
        assert!(bundled(Some("a/../../escape"), None).validate().is_err());
    }

    #[test]
    fn recipe_rejects_current_dir_in_bundled_path() {
        assert!(bundled(Some("./completions/_tldr"), None)
            .validate()
            .is_err());
    }

    #[test]
    fn recipe_rejects_empty_bundled_path() {
        assert!(bundled(Some(""), None).validate().is_err());
    }

    #[test]
    fn recipe_accepts_bundled_basename() {
        assert!(bundled(None, Some("_tldr")).validate().is_ok());
    }

    #[test]
    fn recipe_accepts_bundled_path_with_basename() {
        assert!(bundled(Some("completions"), Some("_tldr"))
            .validate()
            .is_ok());
    }

    #[test]
    fn recipe_rejects_bundled_filename_with_slash() {
        assert!(bundled(None, Some("dir/_tldr")).validate().is_err());
    }

    #[test]
    fn recipe_rejects_bundled_filename_with_trailing_slash() {
        assert!(bundled(None, Some("_tldr/")).validate().is_err());
    }

    #[test]
    fn recipe_rejects_absolute_bundled_filename() {
        assert!(bundled(None, Some("/_tldr")).validate().is_err());
    }

    #[test]
    fn recipe_rejects_dot_dot_bundled_filename() {
        assert!(bundled(None, Some("..")).validate().is_err());
    }

    #[test]
    fn recipe_rejects_empty_bundled_filename() {
        assert!(bundled(None, Some("")).validate().is_err());
    }

    #[test]
    fn recipe_rejects_bundled_without_path_or_filename() {
        assert!(bundled(None, None).validate().is_err());
    }

    #[test]
    fn recipe_accepts_generator_with_executable() {
        assert!(generate(&["tool", "completions"]).validate().is_ok());
    }

    #[test]
    fn recipe_rejects_generator_with_empty_argv() {
        assert!(generate(&[]).validate().is_err());
    }

    #[test]
    fn recipe_rejects_generator_with_empty_executable() {
        assert!(generate(&["", "completions"]).validate().is_err());
    }

    #[test]
    fn entry_accepts_name_with_allowed_characters() {
        assert!(named("a_B-c.d+e@f9").validate("tool").is_ok());
    }

    #[test]
    fn entry_falls_back_to_tool_name_when_no_completion_name() {
        assert!(Entry::default().validate("tool").is_ok());
        assert!(Entry::default().validate("-tool").is_err());
    }

    #[test]
    fn entry_rejects_empty_name() {
        assert!(named("").validate("tool").is_err());
    }

    #[test]
    fn entry_rejects_leading_dash_name() {
        assert!(named("-rf").validate("tool").is_err());
    }

    #[test]
    fn entry_rejects_dot_name() {
        assert!(named(".").validate("tool").is_err());
    }

    #[test]
    fn entry_rejects_dot_dot_name() {
        assert!(named("..").validate("tool").is_err());
    }

    #[test]
    fn entry_rejects_path_separator_in_name() {
        assert!(named("a/b").validate("tool").is_err());
    }

    #[test]
    fn entry_rejects_shell_metacharacters_in_name() {
        for name in ["a b", "a;b", "a$b", "a`b", "a'b", "a\"b", "a\nb", "a*b"] {
            assert!(named(name).validate("tool").is_err(), "{name:?}");
        }
    }

    #[test]
    fn entry_rejects_non_ascii_name() {
        assert!(named("caf\u{e9}").validate("tool").is_err());
    }

    #[test]
    fn entry_rejects_invalid_alias() {
        let entry = Entry {
            aliases: vec!["ok".into(), "-bad".into()],
            ..Entry::default()
        };
        assert!(entry.validate("tool").is_err());
    }

    #[test]
    fn entry_accepts_valid_alias() {
        let entry = Entry {
            aliases: vec!["ok".into(), "also.ok".into()],
            ..Entry::default()
        };
        assert!(entry.validate("tool").is_ok());
    }

    #[test]
    fn entry_rejects_invalid_recipe_and_names_the_shell() {
        let entry = Entry {
            fish: Some(generate(&[])),
            ..Entry::default()
        };
        let error = entry.validate("tool").unwrap_err().to_string();
        assert!(error.starts_with("fish: "), "{error}");
    }

    #[test]
    fn generator_wire_format_requires_a_program() {
        let generator: Generator =
            serde_json::from_str(r#"{"argv": ["tool", "completion", "zsh"], "env": {"A": "b"}}"#)
                .unwrap();
        assert_eq!(generator.program(), Some("tool"));
        assert_eq!(generator.args(), ["completion", "zsh"]);
        assert_eq!(
            serde_json::to_string(&generator).unwrap(),
            r#"{"argv":["tool","completion","zsh"],"env":{"A":"b"}}"#
        );

        let error = serde_json::from_str::<Generator>(r#"{"argv": []}"#)
            .unwrap_err()
            .to_string();
        assert!(error.contains("first argv element"), "{error}");
        let unchecked = Generator {
            argv: Vec::new(),
            env: BTreeMap::new(),
        };
        assert_eq!(unchecked.program(), None);
        assert!(unchecked.args().is_empty());
    }

    #[test]
    fn command_names_reject_unsafe_cache_file_names() {
        for name in ["pnpm", "a.b", "g++", "_x", "a@b", "a-b"] {
            assert!(valid_command_name(name), "{name}");
        }
        for name in ["", "-x", ".", "..", "a/b", "../x", "a b", "a\u{e9}"] {
            assert!(!valid_command_name(name), "{name:?}");
        }
    }

    fn layer(layer: Layer, path: &str, content: &str) -> LayerFile {
        LayerFile {
            layer,
            path: PathBuf::from(path),
            file: RegistryFile::parse(content).unwrap(),
        }
    }

    fn built_in() -> RegistryFile {
        RegistryFile::parse(include_str!("../registry.toml")).unwrap()
    }

    /// The error of applying `layers` to the built-in registry.
    fn layers_error(layers: &[LayerFile]) -> String {
        resolve_layers(built_in(), layers, built_in)
            .err()
            .expect("the layers should be rejected")
            .to_string()
    }

    const SHARED_PATTERN: &str = r#"schema_version = 2
[patterns]
shared = { zsh = ["{}", "c"] }
"#;

    #[test]
    fn resolve_layers_applies_each_layer_on_top() {
        let layers = [
            layer(Layer::Custom, "/custom.toml", SHARED_PATTERN),
            layer(
                Layer::Project,
                "/project.toml",
                "schema_version = 2\n[tools]\nmine = \"shared\"\n",
            ),
        ];
        let registry = resolve_layers(built_in(), &layers, built_in).unwrap();
        assert_eq!(
            registry.custom_paths,
            [Path::new("/custom.toml"), Path::new("/project.toml")]
        );
        assert_eq!(
            registry.describe_origin("mine").unwrap(),
            "project entry, custom pattern \"shared\""
        );
    }

    #[test]
    fn an_invalid_custom_layer_names_the_custom_file() {
        let layers = [layer(
            Layer::Custom,
            "/custom.toml",
            "schema_version = 2\n[tools]\nbad = \"nowhere\"\n",
        )];
        let error = layers_error(&layers);
        assert_eq!(error, "/custom.toml: bad: unknown pattern \"nowhere\"");
    }

    #[test]
    fn a_project_layer_introducing_an_error_names_the_project_file() {
        let layers = [
            layer(Layer::Custom, "/custom.toml", SHARED_PATTERN),
            layer(
                Layer::Project,
                "/project.toml",
                "schema_version = 2\n[tools]\nmine = \"nowhere\"\n",
            ),
        ];
        let error = layers_error(&layers);
        assert_eq!(error, "/project.toml: mine: unknown pattern \"nowhere\"");
    }

    #[test]
    fn a_project_tool_may_use_a_custom_pattern() {
        let layers = [
            layer(Layer::Custom, "/custom.toml", SHARED_PATTERN),
            layer(
                Layer::Project,
                "/project.toml",
                "schema_version = 2\n[tools]\nmine = \"shared\"\n",
            ),
        ];
        assert!(resolve_layers(built_in(), &layers, built_in).is_ok());
    }

    #[test]
    fn a_project_pattern_that_breaks_a_custom_tool_names_the_project_file() {
        // The custom tool is valid alone. The project pattern replaces the one
        // it uses with one whose completion name is rejected for that tool.
        let layers = [
            layer(
                Layer::Custom,
                "/custom.toml",
                "schema_version = 2\n[patterns]\nshared = { zsh = [\"{}\", \"c\"] }\n\
                 [tools]\nuser = \"shared\"\n",
            ),
            layer(
                Layer::Project,
                "/project.toml",
                "schema_version = 2\n[patterns]\nshared = { zsh = [\"{}\", \"p\"], completion_name = \"a/b\" }\n",
            ),
        ];
        let error = layers_error(&layers);
        assert!(error.starts_with("/project.toml: user:"), "{error}");
        assert!(resolve_layers(built_in(), &layers[..1], built_in).is_ok());
    }

    #[test]
    fn an_error_in_the_built_in_registry_is_not_attributed() {
        let broken =
            || RegistryFile::parse("schema_version = 2\n[tools]\nbroken = \"nowhere\"\n").unwrap();
        let expected = "broken: unknown pattern \"nowhere\"";
        let layers = [layer(Layer::Custom, "/custom.toml", "schema_version = 2\n")];
        for layers in [&layers[..], &[]] {
            let error = resolve_layers(broken(), layers, broken)
                .err()
                .expect("the built-in registry is invalid");
            assert_eq!(error.to_string(), expected);
        }
    }

    fn candidates(cwd: &str, home: Option<&str>) -> Vec<String> {
        project_candidates(Path::new(cwd), home.map(Path::new))
            .into_iter()
            .map(|path| path.to_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn the_walk_stops_at_the_home_directory() {
        assert_eq!(
            candidates("/home/a/src/app", Some("/home/a")),
            [
                "/home/a/src/app/.mise-auto-completions.toml",
                "/home/a/src/.mise-auto-completions.toml",
                "/home/a/.mise-auto-completions.toml",
            ]
        );
    }

    #[test]
    fn the_walk_includes_the_home_directory_itself() {
        let expected = ["/home/a/.mise-auto-completions.toml"];
        assert_eq!(candidates("/home/a", Some("/home/a")), expected);
        assert_eq!(candidates("/home/a", Some("/home/a/")), expected);
    }

    #[test]
    fn the_walk_reaches_the_root_outside_the_home_directory() {
        assert_eq!(
            candidates("/srv/app", Some("/home/a")),
            [
                "/srv/app/.mise-auto-completions.toml",
                "/srv/.mise-auto-completions.toml",
                "/.mise-auto-completions.toml",
            ]
        );
        // A home directory below the working directory does not contain it.
        assert_eq!(candidates("/home", Some("/home/a")).len(), 2);
    }

    #[test]
    fn home_directories_are_compared_by_component() {
        assert_eq!(
            candidates("/home/ab/app", Some("/home/a")),
            [
                "/home/ab/app/.mise-auto-completions.toml",
                "/home/ab/.mise-auto-completions.toml",
                "/home/.mise-auto-completions.toml",
                "/.mise-auto-completions.toml",
            ]
        );
    }

    #[test]
    fn an_unknown_home_walks_to_the_root() {
        assert_eq!(candidates("/a/b", None).len(), 3);
    }

    #[test]
    fn the_root_has_one_candidate() {
        assert_eq!(candidates("/", None), ["/.mise-auto-completions.toml"]);
        assert_eq!(
            candidates("/", Some("/home/a")),
            ["/.mise-auto-completions.toml"]
        );
        // A home directory of `/` contains everything and ends the walk there.
        assert_eq!(candidates("/a", Some("/")).len(), 2);
    }
}
