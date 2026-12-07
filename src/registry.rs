use super::{Result, Shell};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fmt, fs, io,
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

#[derive(Clone, Debug, Deserialize)]
#[serde(from = "RecipeForm")]
pub enum Recipe {
    Generate(Generator),
    Bundled(Bundled),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RecipeForm {
    Argv(Vec<String>),
    Generate(GeneratorForm),
    Bundled(Bundled),
}

impl From<RecipeForm> for Recipe {
    fn from(form: RecipeForm) -> Self {
        match form {
            RecipeForm::Argv(argv) => Self::Generate(Generator {
                argv,
                env: BTreeMap::new(),
            }),
            RecipeForm::Generate(generator) => Self::Generate(generator.unchecked()),
            RecipeForm::Bundled(bundled) => Self::Bundled(bundled),
        }
    }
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
                fn relative_path(path: &Path) -> bool {
                    !path.as_os_str().is_empty()
                        && path
                            .components()
                            .all(|part| matches!(part, Component::Normal(_)))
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
            _ => Ok(()),
        }
    }
}

#[derive(Clone, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Entry {
    zsh: Option<Recipe>,
    bash: Option<Recipe>,
    fish: Option<Recipe>,
    pub completion_name: Option<String>,
    pub aliases: Vec<String>,
    pub provided_by: Option<String>,
    pub requires: Option<String>,
    #[serde(skip)]
    origin: EntryOrigin,
}

#[derive(Clone, Default)]
struct EntryOrigin {
    custom: bool,
    pattern: Option<(String, bool)>,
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

#[derive(Deserialize)]
#[serde(untagged)]
enum Definition {
    Pattern(String),
    Entry(Box<Entry>),
    Enabled(bool),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RegistryFile {
    schema_version: u32,
    #[serde(default)]
    patterns: BTreeMap<String, Entry>,
    #[serde(default)]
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

    fn resolve(mut self, custom: Option<Self>) -> Result<Registry> {
        let mut registry = Registry::default();
        let mut custom_tools = BTreeSet::new();
        let mut custom_patterns = BTreeSet::new();
        if let Some(custom) = custom {
            custom_tools.extend(custom.tools.keys().cloned());
            custom_patterns.extend(custom.patterns.keys().cloned());
            self.tools.extend(custom.tools);
            self.patterns.extend(custom.patterns);
        }

        for (tool, definition) in self.tools {
            let mut origin = EntryOrigin {
                custom: custom_tools.contains(&tool),
                pattern: None,
            };
            let mut entry = match definition {
                Definition::Entry(entry) => *entry,
                Definition::Pattern(pattern) => {
                    let entry = self
                        .patterns
                        .get(&pattern)
                        .ok_or_else(|| format!("{tool}: unknown pattern {pattern:?}"))?;
                    let is_custom = custom_patterns.contains(&pattern);
                    origin.pattern = Some((pattern, is_custom));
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

#[derive(Default)]
pub struct Registry {
    pub entries: BTreeMap<String, Entry>,
    pub disabled: BTreeSet<String>,
    pub custom_path: Option<PathBuf>,
}

impl Registry {
    pub fn describe_origin(&self, tool: &str) -> Option<String> {
        let origin = &self.entries.get(tool)?.origin;
        let layer = if origin.custom { "custom" } else { "built-in" };
        Some(match &origin.pattern {
            Some((name, custom)) => {
                let pattern_layer = if *custom { "custom" } else { "built-in" };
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

pub fn custom_paths() -> impl Iterator<Item = PathBuf> {
    let alongside = env::current_exe()
        .ok()
        .and_then(|binary| binary.parent().map(|dir| dir.join("registry.toml")));
    let data_home = env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| dirs::home_dir().map(|path| path.join(".local/share")));
    alongside
        .into_iter()
        .chain(data_home.map(|path| path.join("mise-auto-completions/registry.toml")))
}

pub fn load() -> Result<Registry> {
    let embedded = RegistryFile::parse(include_str!("../registry.toml"))?;
    for path in custom_paths() {
        let result = match fs::read_to_string(&path) {
            Ok(content) => {
                RegistryFile::parse(&content).and_then(|custom| embedded.resolve(Some(custom)))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => Err(error.into()),
        };
        return match result {
            Ok(mut registry) => {
                registry.custom_path = Some(path);
                Ok(registry)
            }
            Err(source) => Err(CustomRegistryError { path, source }.into()),
        };
    }
    embedded.resolve(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_retains_arguments_environments_and_bundled_paths() {
        let entries = RegistryFile::parse(include_str!("../registry.toml"))
            .unwrap()
            .resolve(None)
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
}
