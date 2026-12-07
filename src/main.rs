use clap::{Args, Parser, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{env, io, path::PathBuf, process::ExitCode};

mod attempt;
mod path_state;
mod registry;
mod resolve;
mod script;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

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
    /// Validate the built-in registry and the selected custom registry.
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

fn run(action: Action) -> Result<()> {
    match action {
        Action::Activate { shell } => {
            let binary = env::current_exe()?;
            let quoted = shell.quote(binary.to_str().ok_or("non UTF-8 executable path")?);
            match shell {
                Shell::Fish => println!(
                    "set -g __mac_bin {quoted}\n{}",
                    include_str!("../shells/activate.fish")
                ),
                Shell::Zsh => println!(
                    "typeset -g __mac_bin={quoted}\n{}",
                    include_str!("../shells/activate.zsh")
                ),
                Shell::Bash => println!(
                    "__mac_bin={quoted}\n{}",
                    include_str!("../shells/activate.bash")
                ),
            }
        }
        Action::PathState => println!(
            "{:016x} {:016x}",
            path_state::fingerprint(),
            path_state::registry_fingerprint()
        ),
        Action::Plan { shell, explain } => resolve::plan(shell, explain)?,
        Action::Diagnose(args) => match args.target()? {
            DiagnoseTarget::Attempt(id) => attempt::diagnose(&id)?,
            DiagnoseTarget::Completion { shell, name } => {
                let (tool, selection) = resolve::completion(shell, &name)?;
                println!(
                    "Completion for {name} ({tool}@{}, {shell})",
                    selection.version
                );
                script::diagnose(&selection)?;
            }
        },
        Action::Retry { shell, name } => {
            let (_, selection) = resolve::completion(shell, &name)?;
            println!("{}", script::retry(&selection)?.display());
        }
        Action::Registry {
            command: RegistryAction::Check,
        } => match registry::load()?.custom_path {
            Some(path) => println!("Registry valid ({})", path.display()),
            None => println!("Registry valid (built-in)"),
        },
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
                Err(error) if error.is::<script::Cooldown>() => return Err(error),
                Err(error) if error.is::<script::GenerationCancelled>() => return Err(error),
                Err(error) => {
                    // Aliases share a selection. The shell uses its hash to show
                    // at most one notice for this recipe during the session.
                    let key = Sha256::digest(selection_json.as_bytes());
                    let outcome = if error
                        .downcast_ref::<io::Error>()
                        .is_some_and(|error| error.kind() == io::ErrorKind::TimedOut)
                    {
                        "timed out"
                    } else {
                        "failed"
                    };
                    match attempt::record(&name, &visible, selection, error.to_string()) {
                        Ok(id) => println!(
                            "notice {key:x}\n{name} completion {outcome}. See mise-auto-completions diagnose --attempt {id}"
                        ),
                        Err(_) => println!(
                            "notice {key:x}\n{name} completion {outcome} (details could not be saved)."
                        ),
                    }
                    return Err(error);
                }
            };
            let runtime_dir = if selection.source.ends_with(&selection.canonical) {
                selection.source.parent()
            } else {
                visible.parent().filter(|p| !p.as_os_str().is_empty())
            };
            println!("{}", path.to_str().ok_or("non UTF-8 completion path")?);
            if let Some(dir) = runtime_dir {
                println!("{}", dir.to_str().ok_or("non UTF-8 runtime path")?);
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
        Err(error) if error.is::<script::GenerationCancelled>() => ExitCode::FAILURE,
        Err(e) => {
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
