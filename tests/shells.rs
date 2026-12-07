use std::process::Command;

fn run_python(script: &str) {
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
