use clap::{Args, Parser, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{env, io, io::Write, path::PathBuf, process::ExitCode};

mod attempt;
mod path_state;
mod registry;
mod resolve;
mod script;
mod trust;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// Why `run` stopped: `Silent` exits nonzero without a message (cancelled generation).
enum Failure {
    Silent,
    Error(Box<dyn std::error::Error>),
}

impl<E: Into<Box<dyn std::error::Error>>> From<E> for Failure {
    fn from(error: E) -> Self {
        Self::Error(error.into())
    }
}

/// Name the failed operation, since an I/O error alone omits the path. This
/// flattens the error to text, so do not use it where callers inspect the kind.
fn ctx<T, E: std::fmt::Display>(
    result: std::result::Result<T, E>,
    what: impl FnOnce() -> String,
) -> Result<T> {
    result.map_err(|error| format!("{}: {error}", what()).into())
}

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    action: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Print the hook to evaluate in your interactive shell after mise activate.
    Activate { shell: Shell },
    /// Fingerprint PATH directories and custom registry files for the shell hooks.
    #[command(hide = true)]
    PathState,
    /// Print the shell registrations selected for the current directory and PATH.
    Plan {
        shell: Shell,
        /// Describe resolver selections and skips instead of printing shell code.
        #[arg(long)]
        explain: bool,
    },
    /// Show a completion recipe and its last failure, or inspect a recorded attempt.
    Diagnose(DiagnoseArgs),
    /// Retry generating the selected completion immediately.
    Retry { shell: Shell, name: String },
    /// Inspect the completion registry.
    Registry {
        #[command(subcommand)]
        command: RegistryAction,
    },
    /// Allow the nearest project registry file, `.mise-auto-completions.toml`, as it is now.
    Trust,
    /// Withdraw approval for the nearest project registry file.
    Untrust,
    /// Locate or generate the script for a registration from the current shell.
    #[command(hide = true)]
    Script {
        name: String,
        visible: PathBuf,
        selection: String,
    },
}

#[derive(Args)]
struct DiagnoseArgs {
    #[arg(required_unless_present = "attempt")]
    shell: Option<Shell>,
    #[arg(required_unless_present = "attempt")]
    name: Option<String>,
    #[arg(long, value_name = "ID", conflicts_with_all = ["shell", "name"])]
    attempt: Option<String>,
}

enum DiagnoseTarget {
    Attempt(String),
    Completion { shell: Shell, name: String },
}

impl DiagnoseArgs {
    fn target(self) -> Result<DiagnoseTarget> {
        match self {
            Self {
                attempt: Some(id),
                shell: None,
                name: None,
            } => Ok(DiagnoseTarget::Attempt(id)),
            Self {
                attempt: None,
                shell: Some(shell),
                name: Some(name),
            } => Ok(DiagnoseTarget::Completion { shell, name }),
            _ => Err("diagnose needs --attempt ID or a shell and command name".into()),
        }
    }
}

#[derive(Subcommand)]
enum RegistryAction {
    /// Validate the built-in, custom, and project registries and report skipped files.
    Check,
}

#[derive(Clone, Copy, Debug, ValueEnum, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Shell {
    Bash,
    Fish,
    Zsh,
}

impl Shell {
    fn quote(self, s: &str) -> String {
        let s = match self {
            Self::Fish => s.replace('\\', "\\\\").replace('\'', "\\'"),
            _ => s.replace('\'', "'\\''"),
        };
        format!("'{s}'")
    }
}

impl std::fmt::Display for Shell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Bash => "bash",
            Self::Fish => "fish",
            Self::Zsh => "zsh",
        })
    }
}

fn project_file_missing() -> String {
    format!(
        "no {} in the current directory or its parents",
        registry::PROJECT_FILE
    )
}

fn run(action: Action) -> std::result::Result<(), Failure> {
    let mut out = io::stdout().lock();
    let out = &mut out;
    match action {
        Action::Activate { shell } => {
            let binary = env::current_exe()?;
            let quoted = shell.quote(binary.to_str().ok_or("non UTF-8 executable path")?);
            match shell {
                Shell::Fish => writeln!(
                    out,
                    "set -g __mise_auto_completions_bin {quoted}\n{}",
                    include_str!("../shells/activate.fish")
                )?,
                Shell::Zsh => writeln!(
                    out,
                    "typeset -g __mise_auto_completions_bin={quoted}\n{}",
                    include_str!("../shells/activate.zsh")
                )?,
                Shell::Bash => writeln!(
                    out,
                    "__mise_auto_completions_bin={quoted}\n{}",
                    include_str!("../shells/activate.bash")
                )?,
            }
        }
        Action::PathState => writeln!(
            out,
            "{:016x} {:016x}",
            path_state::fingerprint(),
            path_state::registry_fingerprint()
        )?,
        Action::Plan { shell, explain } => resolve::plan(out, shell, explain)?,
        Action::Diagnose(args) => match args.target()? {
            DiagnoseTarget::Attempt(id) => attempt::diagnose(out, &id)?,
            DiagnoseTarget::Completion { shell, name } => {
                let (tool, selection) = resolve::completion(shell, &name)?;
                writeln!(
                    out,
                    "Completion for {name} ({tool}@{}, {shell})",
                    selection.version
                )?;
                script::diagnose(out, &selection)?;
            }
        },
        Action::Retry { shell, name } => {
            let (_, selection) = resolve::completion(shell, &name)?;
            let path = script::retry(&selection).map_err(|error| match error {
                script::ScriptError::Cancelled => Failure::Silent,
                error => error.into(),
            })?;
            writeln!(out, "{}", path.display())?;
        }
        Action::Registry {
            command: RegistryAction::Check,
        } => {
            let registry = registry::load()?;
            if registry.custom_paths.is_empty() {
                writeln!(out, "Registry valid (built-in)")?;
            } else {
                let files: Vec<_> = registry
                    .custom_paths
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect();
                writeln!(out, "Registry valid ({})", files.join(", "))?;
            }
            if let Some(untrusted) = registry.untrusted {
                writeln!(out, "Skipped {}: not trusted", untrusted.path.display())?;
            }
            if let Some((path, reason)) = registry.unreadable_project {
                writeln!(out, "Skipped {}: {reason}", path.display())?;
            }
        }
        Action::Trust => {
            let file = registry::find_project_file().ok_or_else(project_file_missing)?;
            let digest = trust::trust(&file)?;
            eprintln!("sha256 {digest}");
            writeln!(out, "Trusted {}", file.display())?;
        }
        Action::Untrust => {
            let file = registry::find_project_file().ok_or_else(project_file_missing)?;
            trust::untrust(&file)?;
            writeln!(out, "Untrusted {}", file.display())?;
        }
        Action::Script {
            name,
            visible,
            selection: selection_json,
        } => {
            let selection: resolve::Selection = serde_json::from_str(&selection_json)?;
            if !resolve::still_selected(&name, &visible, &selection.root) {
                return Err(format!("{name} is outside the selected installation").into());
            }
            let path = match script::materialize(&selection) {
                Ok(path) => path,
                Err(script::ScriptError::Cancelled) => return Err(Failure::Silent),
                Err(error @ script::ScriptError::Cooldown) => return Err(error.into()),
                Err(error) => {
                    // Aliases share a selection. The shell uses its hash to show
                    // at most one notice for this recipe during the session.
                    let key = Sha256::digest(selection_json.as_bytes());
                    let outcome = if matches!(error, script::ScriptError::TimedOut { .. }) {
                        "timed out"
                    } else {
                        "failed"
                    };
                    // A failed notice write must not hide the generation error.
                    let _ = match attempt::record(&name, &visible, selection, error.to_string()) {
                        Ok(id) => writeln!(
                            out,
                            "notice {key:x}\n{name} completion {outcome}. See mise-auto-completions diagnose --attempt {id}"
                        ),
                        Err(_) => writeln!(
                            out,
                            "notice {key:x}\n{name} completion {outcome} (details could not be saved)."
                        ),
                    };
                    return Err(error.into());
                }
            };
            let runtime_dir = if selection.source.ends_with(&selection.canonical) {
                selection.source.parent()
            } else {
                visible.parent().filter(|p| !p.as_os_str().is_empty())
            };
            writeln!(out, "{}", path.to_str().ok_or("non UTF-8 completion path")?)?;
            if let Some(dir) = runtime_dir {
                writeln!(out, "{}", dir.to_str().ok_or("non UTF-8 runtime path")?)?;
            }
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    let action = Cli::parse().action;
    let is_plan = matches!(action, Action::Plan { .. });
    match run(action) {
        Ok(()) => ExitCode::SUCCESS,
        Err(Failure::Silent) => ExitCode::FAILURE,
        // The reader of our output went away (for example `| head`).
        Err(Failure::Error(e))
            if e.downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::BrokenPipe) =>
        {
            ExitCode::SUCCESS
        }
        Err(Failure::Error(e)) => {
            eprintln!("mise-auto-completions: {e}");
            if is_plan && e.is::<registry::CustomRegistryError>() {
                // Shell hooks distinguish an invalid registry from an inventory failure.
                ExitCode::from(3)
            } else {
                ExitCode::FAILURE
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn posix_quote_wraps_plain_text_in_single_quotes() {
        assert_eq!(Shell::Bash.quote("/usr/bin/mise"), "'/usr/bin/mise'");
        assert_eq!(Shell::Zsh.quote("/usr/bin/mise"), "'/usr/bin/mise'");
    }

    #[test]
    fn posix_quote_closes_and_reopens_around_single_quote() {
        assert_eq!(Shell::Bash.quote("a'b"), r"'a'\''b'");
        assert_eq!(Shell::Zsh.quote("a'b"), r"'a'\''b'");
    }

    #[test]
    fn posix_quote_escapes_every_single_quote() {
        assert_eq!(Shell::Bash.quote("''"), r"''\'''\'''");
    }

    #[test]
    fn posix_quote_keeps_backslashes_literal() {
        assert_eq!(Shell::Bash.quote(r"a\b"), r"'a\b'");
        assert_eq!(Shell::Zsh.quote(r"a\'b"), r"'a\'\''b'");
    }

    #[test]
    fn posix_quote_of_empty_string_is_empty_quotes() {
        assert_eq!(Shell::Bash.quote(""), "''");
        assert_eq!(Shell::Zsh.quote(""), "''");
    }

    #[test]
    fn posix_quote_keeps_spaces_inside_the_quotes() {
        assert_eq!(Shell::Bash.quote("/My Apps/mise"), "'/My Apps/mise'");
    }

    #[test]
    fn posix_quote_keeps_newline_literal() {
        assert_eq!(Shell::Zsh.quote("a\nb"), "'a\nb'");
    }

    #[test]
    fn posix_quote_does_not_expand_shell_metacharacters() {
        assert_eq!(Shell::Bash.quote("$(id) `id` $HOME"), "'$(id) `id` $HOME'");
    }

    #[test]
    fn fish_quote_wraps_plain_text_in_single_quotes() {
        assert_eq!(Shell::Fish.quote("/usr/bin/mise"), "'/usr/bin/mise'");
    }

    #[test]
    fn fish_quote_escapes_single_quote_with_backslash() {
        assert_eq!(Shell::Fish.quote("a'b"), r"'a\'b'");
    }

    #[test]
    fn fish_quote_doubles_backslashes() {
        assert_eq!(Shell::Fish.quote(r"a\b"), r"'a\\b'");
    }

    #[test]
    fn fish_quote_escapes_backslash_before_quote_in_order() {
        assert_eq!(Shell::Fish.quote(r"\'"), r"'\\\''");
    }

    #[test]
    fn fish_quote_of_empty_string_is_empty_quotes() {
        assert_eq!(Shell::Fish.quote(""), "''");
    }

    #[test]
    fn fish_quote_keeps_spaces_inside_the_quotes() {
        assert_eq!(Shell::Fish.quote("/My Apps/mise"), "'/My Apps/mise'");
    }

    #[test]
    fn fish_quote_keeps_newline_literal() {
        assert_eq!(Shell::Fish.quote("a\nb"), "'a\nb'");
    }
}
