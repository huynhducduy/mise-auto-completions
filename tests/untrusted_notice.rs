//! The plan line that reports a skipped, untrusted project registry must be
//! safe to evaluate and print whatever the project directory is called, and a
//! hook that predates the line must ignore it quietly.

use serde_json::{json, Value};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const CLI: &str = env!("CARGO_BIN_EXE_mise-auto-completions");
const SHELLS: [&str; 3] = ["zsh", "bash", "fish"];
const FUNCTION: &str = "__mise_auto_completions_untrusted";

/// A newline starts a second fish command, the quote ends the quoted message,
/// the escape sequence reaches a terminal, and the substitutions run in an
/// unquoted shell. Each command would create a file in the shell's directory.
const HOSTILE: &str = "x\ntouch PWNED1 #'\"\x1b[31m$(touch PWNED2)`touch PWNED3`\u{e9}\\n";
const HOSTILE_ESCAPED: &str =
    "x\\ntouch PWNED1 #'\"\\u{1b}[31m$(touch PWNED2)`touch PWNED3`\u{e9}\\\\n";

struct Fixture {
    _work: tempfile::TempDir,
    cli: PathBuf,
    paths: std::ffi::OsString,
    data: PathBuf,
    home: PathBuf,
    state: PathBuf,
    inventory: PathBuf,
    project: PathBuf,
    install: PathBuf,
}

fn executable(path: &Path, contents: &str) {
    fs::write(path, contents).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn fixture() -> Fixture {
    let work = tempfile::tempdir().unwrap();
    let root = work.path().canonicalize().unwrap();
    let bin = root.join("bin");
    fs::create_dir(&bin).unwrap();
    let cli = bin.join("mise-auto-completions");
    fs::copy(CLI, &cli).unwrap();
    executable(
        &bin.join("mise"),
        "#!/bin/sh\nexec /bin/cat \"$FIXTURE_INVENTORY\"\n",
    );
    // The install path also holds a newline: it reaches the offer lines.
    let install = root.join("in\nstall").join("usage");
    fs::create_dir_all(install.join("bin")).unwrap();
    executable(&install.join("bin/usage"), "#!/bin/sh\nexit 1\n");
    let inventory = root.join("inventory.json");
    fs::write(
        &inventory,
        json!({ "usage": [{ "version": "1.0.0", "install_path": install }] }).to_string(),
    )
    .unwrap();
    let paths = std::env::join_paths([bin, install.join("bin")]).unwrap();

    let data = root.join("data");
    let global = data.join("mise-auto-completions/registry.toml");
    fs::create_dir_all(global.parent().unwrap()).unwrap();
    let recipe = r#"{ zsh = ["usage", "completion", "zsh"], bash = ["usage", "completion", "bash"], fish = ["usage", "completion", "fish"] }"#;
    fs::write(
        &global,
        format!("schema_version = 2\n[tools]\nusage = {recipe}\n"),
    )
    .unwrap();

    // The project file adds a command, so it matters, but it is not trusted.
    let project = root.join(HOSTILE);
    fs::create_dir(&project).unwrap();
    fs::write(
        project.join(".mise-auto-completions.toml"),
        format!("schema_version = 2\n[tools]\nusage = false\nproject-tool = {recipe}\n"),
    )
    .unwrap();
    Fixture {
        _work: work,
        cli,
        paths,
        data,
        home: root.join("home"),
        state: root.join("state"),
        inventory,
        project,
        install,
    }
}

impl Fixture {
    fn plan(&self, shell: &str) -> String {
        let output = Command::new(&self.cli)
            .args(["plan", shell])
            .current_dir(&self.project)
            .env("PATH", &self.paths)
            .env("HOME", &self.home)
            .env("XDG_DATA_HOME", &self.data)
            .env("XDG_STATE_HOME", &self.state)
            .env("FIXTURE_INVENTORY", &self.inventory)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    fn message(&self) -> String {
        format!(
            "mise-auto-completions: skipped {}/{HOSTILE_ESCAPED}/.mise-auto-completions.toml: not trusted. It would change completions for usage. Review it, then run `mise-auto-completions trust`.",
            self.project.parent().unwrap().display()
        )
    }
}

fn on_path(shell: &str) -> bool {
    Command::new(shell)
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// The lines of `plan` that call the notice function, as the hook sees them.
fn notice_lines<'a>(shell: &str, plan: &'a str) -> Vec<&'a str> {
    let marker = if shell == "fish" {
        "if functions -q __mise_auto_completions_untrusted; "
    } else {
        "__mise_auto_completions_untrusted "
    };
    plan.lines().filter(|l| l.starts_with(marker)).collect()
}

/// The call of the notice function: its key and quoted message.
fn call(shell: &str, line: &str) -> (String, String) {
    let call = if shell == "fish" {
        line.strip_prefix("if functions -q __mise_auto_completions_untrusted; ")
            .and_then(|l| l.strip_suffix("; end"))
            .unwrap()
    } else {
        line
    };
    let rest = call
        .strip_prefix("__mise_auto_completions_untrusted ")
        .unwrap();
    let (key, message) = rest.split_once(' ').unwrap();
    (key.to_owned(), message.to_owned())
}

/// The text of the top-level function `name` in a hook script.
fn hook_function(shell: &str, name: &str) -> String {
    let hook = fs::read_to_string(format!(
        "{}/shells/activate.{shell}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap();
    let (head, end) = if shell == "fish" {
        (format!("function {name} "), "end")
    } else {
        (format!("{name}() {{"), "}")
    };
    let mut lines = hook.lines().skip_while(|l| !l.starts_with(&head));
    let mut text = String::new();
    for line in lines.by_ref() {
        text.push_str(line);
        text.push('\n');
        if line == end {
            return text;
        }
    }
    panic!("no function {name} in the {shell} hook");
}

/// What a shell printed while evaluating a plan.
struct Run {
    /// The notice text, one entry for each printed line.
    printed: Vec<String>,
    /// The result of each evaluation: 0 when every line succeeded.
    evals: Vec<String>,
    stderr: String,
    /// Files the plan created in the shell's directory.
    created: Vec<String>,
    reached_the_end: bool,
}

/// An interactive bash that has no terminal says so on stderr. Bash 3.2 prints
/// only the second line below. Bash 5 on Linux prints both.
fn without_job_control_noise(stderr: &str) -> String {
    stderr
        .lines()
        .filter(|line| {
            !line.starts_with("bash: cannot set terminal process group")
                && !line.ends_with("no job control in this shell")
        })
        .map(|line| format!("{line}\n"))
        .collect()
}

#[test]
fn job_control_noise_from_an_interactive_bash_is_dropped_and_real_errors_are_kept() {
    let linux = "bash: cannot set terminal process group (2155): Inappropriate ioctl for device\n\
                 bash: no job control in this shell\n";
    assert_eq!(without_job_control_noise(linux), "");
    assert_eq!(
        without_job_control_noise("bash: no job control in this shell\n"),
        ""
    );
    assert_eq!(
        without_job_control_noise(&format!("{linux}real error\n")),
        "real error\n"
    );
}

/// Evaluate `plan` the way the hook for `shell` does, `evals` times and after
/// `setup`, in an empty directory. A shell is interactive, as the hook's notice
/// queue requires, and bash runs under `set -eu`.
fn evaluate(shell: &str, setup: &str, plan: &str, evals: usize) -> Run {
    let dir = tempfile::tempdir().unwrap();
    let plan_file = dir.path().join("plan");
    fs::write(&plan_file, plan).unwrap();
    let work = dir.path().join("work");
    fs::create_dir(&work).unwrap();
    let script = match shell {
        "zsh" => format!(
            "{setup}\nrefresh() {{ emulate -L zsh; local plan; plan=$(<\"$PLAN\"); {} }}\nrefresh\n\
             print -rn -- \"${{__mise_auto_completions_pending_notices-}}\"; echo reached",
            "eval \"$plan\"; echo \"eval=$?\";".repeat(evals),
        ),
        "bash" => format!(
            "set -eu\n{setup}\nrefresh() {{ local plan; plan=$(cat \"$PLAN\"); {} }}\nrefresh\n\
             printf '%s' \"${{__mise_auto_completions_pending_notices-}}\"; echo reached",
            "eval \"$plan\"; echo \"eval=$?\";".repeat(evals),
        ),
        _ => format!(
            "{setup}\nfunction refresh\n set -l plan (cat \"$PLAN\")\n{} end\nrefresh\n\
             set -q __mise_auto_completions_pending_notices[1]; and printf '%s\\n' $__mise_auto_completions_pending_notices; echo reached",
            "set -l failed 0\n for line in $plan\n eval \"$line\"; or set failed 1\n end\n echo eval=$failed\n"
                .repeat(evals),
        ),
    };
    let mut command = Command::new(shell);
    match shell {
        "zsh" => command.args(["-f", "-i", "-c", &script]),
        "bash" => command.args(["--norc", "--noprofile", "-i", "-c", &script]),
        _ => command.args(["--no-config", "-i", "-c", &script]),
    };
    let output = command
        .env("PLAN", &plan_file)
        .current_dir(&work)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        stdout.chars().all(|c| c == '\n' || !c.is_control()),
        "{shell}: control character in {stdout:?}"
    );
    let mut run = Run {
        printed: Vec::new(),
        evals: Vec::new(),
        stderr: without_job_control_noise(&String::from_utf8_lossy(&output.stderr)),
        created: fs::read_dir(&work)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect(),
        reached_the_end: false,
    };
    for line in stdout.lines() {
        if let Some(status) = line.strip_prefix("eval=") {
            run.evals.push(status.to_owned());
        } else if line == "reached" {
            run.reached_the_end = true;
        } else {
            run.printed.push(line.to_owned());
        }
    }
    run
}

/// Functions that stand in for the hook's offer function, which these tests
/// do not exercise except where they say so.
fn no_offers(shell: &str) -> &'static str {
    if shell == "fish" {
        "function __mise_auto_completions_offer\nend\n"
    } else {
        "__mise_auto_completions_offer() { :; }\n"
    }
}

#[test]
fn untrusted_line_is_one_safe_line_whatever_the_directory_is_called() {
    let fixture = fixture();
    for shell in SHELLS {
        let plan = fixture.plan(shell);
        let notices = notice_lines(shell, &plan);
        assert_eq!(notices.len(), 1, "{shell}: {plan:?}");
        // Nothing but our own lines, and no control character but the newline
        // that ends each of them.
        for line in plan.lines() {
            let known = line.starts_with("__mise_auto_completions_offer ")
                || notices.contains(&line)
                || (shell == "zsh" && line.starts_with("if (( $+functions["))
                || (shell == "bash" && line.starts_with("if declare -F "))
                || (shell != "fish" && line == "fi");
            assert!(known, "{shell}: stray line {line:?} in {plan:?}");
        }
        assert!(
            plan.chars().all(|c| c == '\n' || !c.is_control()),
            "{shell}: {plan:?}"
        );
        assert!(!plan.contains("\n\n"), "{shell}: {plan:?}");
        let (key, _) = call(shell, notices[0]);
        assert_eq!(key.len(), 64, "{shell}: {key}");
        assert!(key.bytes().all(|b| b.is_ascii_hexdigit()), "{shell}: {key}");
        let offers = plan
            .lines()
            .filter(|l| l.starts_with("__mise_auto_completions_offer "))
            .count();
        assert_eq!(offers, 1, "{shell}: {plan:?}");
        // The shell line count is fixed: a name cannot add lines.
        let lines = plan.lines().count();
        assert_eq!(lines, if shell == "fish" { 2 } else { 4 }, "{shell}");
    }
}

#[test]
fn the_hook_prints_the_escaped_path_once_and_runs_nothing() {
    let fixture = fixture();
    let expected = vec![fixture.message()];
    for shell in SHELLS.into_iter().filter(|s| on_path(s)) {
        let plan = fixture.plan(shell);
        let setup = [
            hook_function(shell, "__mise_auto_completions_queue_notice"),
            hook_function(shell, FUNCTION),
            no_offers(shell).to_owned(),
        ]
        .concat();
        // The second evaluation is the cached plan at the next prompt, which
        // must not queue the notice again.
        let run = evaluate(shell, &setup, &plan, 2);
        assert!(run.created.is_empty(), "{shell}: created {:?}", run.created);
        assert_eq!(run.stderr, "", "{shell}");
        assert!(run.reached_the_end, "{shell}");
        assert_eq!(run.printed, expected, "{shell}");
        // Fish's `set` keeps the status of the command before it, so the
        // hook's own function can leave a stale 1 there. The hook ignores it.
        if shell != "fish" {
            assert_eq!(run.evals, ["0", "0"], "{shell}");
        }
    }
}

#[test]
fn a_hook_without_the_function_ignores_the_line() {
    let fixture = fixture();
    for shell in SHELLS.into_iter().filter(|s| on_path(s)) {
        // A shell that sourced an older hook has the offer function only.
        let plan = fixture.plan(shell);
        let run = evaluate(shell, no_offers(shell), &plan, 2);
        assert_eq!(run.stderr, "", "{shell}");
        assert!(run.printed.is_empty(), "{shell}: {:?}", run.printed);
        assert!(run.reached_the_end, "{shell}");
        assert_eq!(run.evals, ["0", "0"], "{shell}");
        assert!(run.created.is_empty(), "{shell}: {:?}", run.created);
    }
}

#[test]
fn a_hook_with_the_function_gets_the_key_and_message() {
    let fixture = fixture();
    for shell in SHELLS.into_iter().filter(|s| on_path(s)) {
        let plan = fixture.plan(shell);
        let (key, _) = call(shell, notice_lines(shell, &plan)[0]);
        let stub = if shell == "fish" {
            format!("function {FUNCTION} -a key message\n printf 'key=%s\\nmsg=%s\\n' $key $message\nend\n")
        } else {
            format!("{FUNCTION}() {{ printf 'key=%s\\nmsg=%s\\n' \"$1\" \"$2\"; }}\n")
        };
        let run = evaluate(
            shell,
            &[stub, no_offers(shell).to_owned()].concat(),
            &plan,
            1,
        );
        assert_eq!(run.stderr, "", "{shell}");
        assert_eq!(
            run.printed,
            [format!("key={key}"), format!("msg={}", fixture.message())],
            "{shell}"
        );
        assert!(run.created.is_empty(), "{shell}: {:?}", run.created);
    }
}

#[test]
fn offer_lines_keep_install_paths_with_a_newline_on_one_line() {
    let fixture = fixture();
    for shell in SHELLS.into_iter().filter(|s| on_path(s)) {
        let plan = fixture.plan(shell);
        let stub = if shell == "fish" {
            "function __mise_auto_completions_offer\n printf 'offer=%s\\n' $argv[3]\nend\n"
        } else {
            "__mise_auto_completions_offer() { printf 'offer=%s\\n' \"$3\"; }\n"
        };
        let run = evaluate(shell, stub, &plan, 1);
        assert_eq!(run.stderr, "", "{shell}");
        assert!(run.created.is_empty(), "{shell}: {:?}", run.created);
        let [offer] = &run.printed[..] else {
            panic!("{shell}: {:?}", run.printed)
        };
        let selection: Value = serde_json::from_str(offer.strip_prefix("offer=").unwrap()).unwrap();
        assert_eq!(
            selection["root"].as_str().unwrap(),
            fixture.install.to_str().unwrap(),
            "{shell}"
        );
    }
}
