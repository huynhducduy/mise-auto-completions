use serde_json::{json, Value};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
};

const CLI: &str = env!("CARGO_BIN_EXE_mise-auto-completions");

fn executable(path: &Path, contents: &str) {
    fs::write(path, contents).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn active(path: &Path) -> Value {
    json!([{ "version": "1.0.0", "install_path": path }])
}

fn install(root: &Path, tool: &str) -> PathBuf {
    let bin = root.join(tool).join("bin");
    fs::create_dir_all(&bin).unwrap();
    executable(&bin.join(tool), "#!/bin/sh\nexit 1\n");
    bin.parent().unwrap().to_owned()
}

fn output_text(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn explains_failures_and_prefers_an_exact_bundled_path() {
    let work = tempfile::tempdir().unwrap();
    let root = work.path();
    let bin = root.join("bin");
    fs::create_dir(&bin).unwrap();
    executable(
        &bin.join("mise"),
        "#!/bin/sh\nexec /bin/cat \"$FIXTURE_INVENTORY\"\n",
    );
    executable(&bin.join("pnpm"), "#!/bin/sh\nexit 1\n");

    let hyperfine = install(root, "hyperfine");
    let ipython = install(root, "ipython");
    let pnpm = install(root, "pnpm");
    let npm = install(root, "npm");
    let zoxide = install(root, "zoxide");
    let exact = zoxide.join("completions/_zoxide");
    let fallback = zoxide.join("aaa/_zoxide");
    for path in [&exact, &fallback] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "# valid fixture\n").unwrap();
    }
    let inventory = root.join("inventory.json");
    fs::write(
        &inventory,
        json!({
            "hyperfine": active(&hyperfine),
            "ipython": active(&ipython),
            "pnpm": active(&pnpm),
            "npm": active(&npm),
            "zoxide": active(&zoxide),
            "unknown": active(&root.join("unknown")),
        })
        .to_string(),
    )
    .unwrap();
    let paths = std::env::join_paths(
        [bin].into_iter().chain(
            [&hyperfine, &ipython, &pnpm, &npm, &zoxide]
                .into_iter()
                .map(|root| root.join("bin")),
        ),
    )
    .unwrap();
    let plan = |args: &[&str]| {
        output_text(
            Command::new(CLI)
                .args(["plan", "zsh"])
                .args(args)
                .env("FIXTURE_INVENTORY", &inventory)
                .env("PATH", &paths)
                .env("XDG_DATA_HOME", root.join("data"))
                .output()
                .unwrap(),
        )
    };
    let report = plan(&["--explain"]);
    assert_eq!(
        report.lines().next(),
        Some("registry: built-in"),
        "{report}"
    );
    for message in [
        "skip hyperfine (hyperfine): bundled completion missing",
        "skip ipython (ipython): required helper 'register-python-argcomplete' unavailable",
        "skip npm (npm): no recipe for zsh",
        "skip pn (pnpm): no executable on PATH",
        "skip pnpm (pnpm): PATH resolves to",
        "skip unknown: no registry entry",
        "use zoxide (zoxide@1.0.0): bundled completion",
    ] {
        assert!(report.contains(message), "missing {message:?}\n{report}");
    }
    assert!(report.contains(exact.to_str().unwrap()), "{report}");
    assert!(!report.contains(fallback.to_str().unwrap()), "{report}");
    assert!(
        !report.contains("__mise_auto_completions_offer"),
        "{report}"
    );

    let shell_plan = plan(&[]);
    assert!(shell_plan.starts_with("__mise_auto_completions_offer 'zoxide' 'zoxide' "));
    assert_eq!(shell_plan.lines().count(), 1, "{shell_plan}");
    fs::remove_file(exact).unwrap();
    let report = plan(&["--explain"]);
    assert!(report.contains(fallback.to_str().unwrap()), "{report}");
}

#[test]
fn custom_registry_overlays_entries_and_patterns() {
    let work = tempfile::tempdir().unwrap();
    let root = work.path();
    let bin = root.join("bin");
    fs::create_dir(&bin).unwrap();
    let cli = bin.join("mise-auto-completions");
    fs::copy(CLI, &cli).unwrap();
    executable(
        &bin.join("mise"),
        "#!/bin/sh\nexec /bin/cat \"$FIXTURE_INVENTORY\"\n",
    );
    let mut paths = vec![bin.clone()];
    let mut inventory = serde_json::Map::new();
    for tool in ["custom-tool", "pattern-tool", "yq", "usage", "gh", "helm"] {
        let install = install(root, tool);
        paths.push(install.join("bin"));
        inventory.insert(tool.to_owned(), active(&install));
    }
    let inventory_path = root.join("inventory.json");
    fs::write(&inventory_path, Value::Object(inventory).to_string()).unwrap();
    let paths = std::env::join_paths(paths).unwrap();
    let home = root.join("home");
    let data = root.join("data");
    let run = |args: &[&str], data_home: Option<&Path>| {
        let mut command = Command::new(&cli);
        command
            .args(args)
            .env("PATH", &paths)
            .env("HOME", &home)
            .env("FIXTURE_INVENTORY", &inventory_path);
        match data_home {
            Some(path) => command.env("XDG_DATA_HOME", path),
            None => command.env_remove("XDG_DATA_HOME"),
        };
        command.output().unwrap()
    };
    let registry_path = data.join("mise-auto-completions/registry.toml");
    fs::create_dir_all(registry_path.parent().unwrap()).unwrap();
    fs::write(
        &registry_path,
        r#"schema_version = 2
[patterns]
custom = { zsh = { argv = ["{}", "complete", "two words"], env = { TARGET = "{}" } } }
standard = { zsh = ["{}", "custom-standard"] }
[tools]
custom-tool = "custom"
pattern-tool = "gh_style"
yq = { zsh = ["yq", "shell-completion", "zsh"] }
usage = false
"#,
    )
    .unwrap();

    let explain = ["plan", "--explain", "zsh"];
    let report = output_text(run(&explain, Some(&data)));
    assert!(
        report.starts_with(&format!(
            "registry: built-in + {}\n",
            registry_path.display()
        )),
        "{report}"
    );
    for (tool, origin) in [
        ("custom-tool", r#"[custom entry, custom pattern "custom"]"#),
        (
            "pattern-tool",
            r#"[custom entry, built-in pattern "gh_style"]"#,
        ),
        ("yq", "[custom entry]"),
        ("gh", r#"[built-in entry, built-in pattern "gh_style"]"#),
        ("helm", r#"[built-in entry, custom pattern "standard"]"#),
    ] {
        let offer = format!("use {tool} ({tool}@1.0.0): generator");
        assert!(
            report
                .lines()
                .any(|line| line.starts_with(&offer) && line.ends_with(origin)),
            "missing {offer:?} with {origin}\n{report}"
        );
    }
    assert!(
        report.contains("skip usage: disabled by custom registry"),
        "{report}"
    );
    let report = output_text(run(&["plan", "--explain", "fish"], Some(&data)));
    assert!(
        report.contains("skip yq (yq): no recipe for fish"),
        "{report}"
    );
    assert!(report.contains("use gh (gh@1.0.0): generator"), "{report}");
    let report = output_text(run(&["diagnose", "zsh", "custom-tool"], Some(&data)));
    assert!(report.contains(r#"["complete", "two words"]"#), "{report}");
    assert!(report.contains(r#"{"TARGET": "custom-tool"}"#), "{report}");
    let report = output_text(run(&["diagnose", "zsh", "helm"], Some(&data)));
    assert!(report.contains(r#"["custom-standard"]"#), "{report}");

    let alongside = bin.join("registry.toml");
    fs::write(&alongside, "schema_version = 2\n[tools]\ngh = false\n").unwrap();
    let report = output_text(run(&explain, Some(&data)));
    assert!(
        report.starts_with(&format!("registry: built-in + {}\n", alongside.display())),
        "{report}"
    );
    assert!(
        report.contains("skip gh: disabled by custom registry"),
        "{report}"
    );
    assert!(
        report.contains("use usage (usage@1.0.0): generator"),
        "{report}"
    );
    assert!(
        report.contains("skip custom-tool: no registry entry"),
        "{report}"
    );
    fs::remove_file(alongside).unwrap();

    let fallback = home.join(".local/share/mise-auto-completions/registry.toml");
    fs::create_dir_all(fallback.parent().unwrap()).unwrap();
    fs::rename(&registry_path, &fallback).unwrap();
    let report = output_text(run(&explain, None));
    assert!(
        report.contains("skip usage: disabled by custom registry"),
        "{report}"
    );

    for (contents, expected) in [
        ("[tools]\nusage = false", "schema_version"),
        ("schema_version = 1", "expected 2"),
        ("schema_version = 2\n[tools]\nusage = true", "use false"),
        (
            "schema_version = 2\n[tools]\nusage = 'missing'",
            "unknown pattern",
        ),
    ] {
        fs::write(&fallback, contents).unwrap();
        let output = run(&explain, None);
        let error = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(3), "{error}");
        assert!(error.contains(fallback.to_str().unwrap()), "{error}");
        assert!(error.contains(expected), "{error}");
        assert!(output.stdout.is_empty());
    }
}

#[test]
fn registry_check_validates_the_selected_registry_without_mise() {
    let work = tempfile::tempdir().unwrap();
    let root = work.path();
    let bin = root.join("bin");
    fs::create_dir(&bin).unwrap();
    let cli = bin.join("mise-auto-completions");
    fs::copy(CLI, &cli).unwrap();
    let data = root.join("data");
    let check = || {
        Command::new(&cli)
            .args(["registry", "check"])
            .current_dir(root)
            .env("PATH", &bin)
            .env("XDG_DATA_HOME", &data)
            .output()
            .unwrap()
    };
    assert_eq!(output_text(check()).trim(), "Registry valid (built-in)");

    let fallback = data.join("mise-auto-completions/registry.toml");
    fs::create_dir_all(fallback.parent().unwrap()).unwrap();
    fs::write(
        &fallback,
        "schema_version = 2\n[patterns]\n'unused pattern' = { zsh = [] }\n",
    )
    .unwrap();
    let alongside = bin.join("registry.toml");
    fs::write(
        &alongside,
        r#"schema_version = 2
[patterns]
"my pattern" = { zsh = ["{}", "completion", "zsh"] }
[tools]
example = "my pattern"
"#,
    )
    .unwrap();
    assert_eq!(
        output_text(check()).trim(),
        format!("Registry valid ({})", alongside.display())
    );
    fs::remove_file(alongside).unwrap();

    let output = check();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(error.contains(fallback.to_str().unwrap()), "{error}");
    assert!(
        error.contains("pattern \"unused pattern\": zsh:"),
        "{error}"
    );
    assert!(error.contains("first argv element"), "{error}");
}
