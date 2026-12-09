use std::{env, os::unix::fs::PermissionsExt, path::Path, process::Command};

fn is_executable(path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

fn on_path(program: &str) -> bool {
    env::var_os("PATH")
        .is_some_and(|path| env::split_paths(&path).any(|dir| is_executable(&dir.join(program))))
}

/// Returns true when a required shell is missing and the test should be skipped.
/// Setting MISE_AUTO_COMPLETIONS_REQUIRE_SHELLS=1 turns a missing shell into a test failure.
fn skip_missing_shells() -> bool {
    let require = env::var("MISE_AUTO_COMPLETIONS_REQUIRE_SHELLS")
        .or_else(|_| env::var("MAC_REQUIRE_SHELLS"))
        .is_ok_and(|value| value == "1");
    let mut skip = false;
    for shell in ["zsh", "bash", "fish"] {
        if !on_path(shell) {
            assert!(
                !require,
                "{shell} not on PATH and the shell tests are required"
            );
            eprintln!("skipping: {shell} not on PATH");
            skip = true;
        }
    }
    skip
}

fn run_python(script: &str) {
    if skip_missing_shells() {
        return;
    }
    let status = Command::new("python3")
        .args(["-B", script, env!("CARGO_BIN_EXE_mise-auto-completions")])
        .status()
        .expect("shell integration tests require Python 3");
    assert!(status.success(), "{script} failed");
}

#[test]
fn activation_lifecycle() {
    run_python("tests/lifecycle.py");
}

#[test]
fn interactive_tab() {
    run_python("tests/interactive.py");
}

#[test]
fn interactive_cancellation() {
    run_python("tests/cancellation.py");
}
