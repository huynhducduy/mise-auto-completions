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

#[test]
fn project_registry_layers_over_the_custom_registry_and_follows_the_directory() {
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
    for tool in ["project-tool", "shared-tool", "yq", "usage"] {
        let install = install(root, tool);
        paths.push(install.join("bin"));
        inventory.insert(tool.to_owned(), active(&install));
    }
    let inventory_path = root.join("inventory.json");
    fs::write(&inventory_path, Value::Object(inventory).to_string()).unwrap();
    let paths = std::env::join_paths(paths).unwrap();
    let data = root.join("data");
    let global = data.join("mise-auto-completions/registry.toml");
    fs::create_dir_all(global.parent().unwrap()).unwrap();
    fs::write(
        &global,
        r#"schema_version = 2
[patterns]
shared = { zsh = ["{}", "global-recipe"] }
[tools]
shared-tool = "shared"
usage = false
"#,
    )
    .unwrap();

    let project = root.canonicalize().unwrap().join("project");
    let nested = project.join("packages/app");
    let elsewhere = root.join("elsewhere");
    fs::create_dir_all(&nested).unwrap();
    fs::create_dir_all(&elsewhere).unwrap();
    let project_file = project.join(".mise-auto-completions.toml");
    fs::write(
        &project_file,
        r#"schema_version = 2
[patterns]
shared = { zsh = ["{}", "project-recipe"] }
[tools]
project-tool = "shared"
usage = { zsh = ["usage", "completion", "zsh"] }
"#,
    )
    .unwrap();

    let run = |args: &[&str], dir: &Path| {
        Command::new(&cli)
            .args(args)
            .current_dir(dir)
            .env("PATH", &paths)
            .env("HOME", root.join("home"))
            .env("XDG_DATA_HOME", &data)
            .env("XDG_STATE_HOME", root.join("state"))
            .env("FIXTURE_INVENTORY", &inventory_path)
            .output()
            .unwrap()
    };
    let explain = ["plan", "--explain", "zsh"];

    // An unapproved project file is skipped. It is reported only because it
    // would change completions here, and approving it changes the fingerprint
    // the shell hooks watch.
    let registry_state = |dir: &Path| {
        let state = output_text(run(&["path-state"], dir));
        state.split_whitespace().nth(1).unwrap().to_owned()
    };
    let untrusted_state = registry_state(&nested);
    let output = run(&explain, &nested);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    let report = String::from_utf8(output.stdout).unwrap();
    assert!(
        report.starts_with(&format!("registry: built-in + {}\n", global.display())),
        "{report}"
    );
    assert!(
        report.contains(&format!(
            "skip {}: not trusted; would change completions for project-tool, shared-tool, usage\n",
            project_file.display()
        )),
        "{report}"
    );
    assert!(report.contains("skip usage: disabled by custom registry"));
    assert!(report.contains(r#"[custom entry, custom pattern "shared"]"#));
    assert!(!report.contains("use project-tool"), "{report}");
    // The shell hook shows this notice once per session for each key.
    let notice_for = |dir: &Path| {
        let output = run(&["plan", "zsh"], dir);
        assert!(output.status.success());
        assert!(output.stderr.is_empty());
        let plan = String::from_utf8(output.stdout).unwrap();
        plan.lines()
            .find(|line| line.starts_with("__mise_auto_completions_untrusted "))
            .map(str::to_owned)
    };
    let notice = notice_for(&nested).expect("an affecting untrusted file is announced");
    assert!(
        notice.contains("would change completions for project-tool, shared-tool, usage."),
        "{notice}"
    );
    assert!(notice.contains(project_file.to_str().unwrap()), "{notice}");
    assert_eq!(notice_for(&project), Some(notice.clone()));
    let key = |notice: &str| notice.split(' ').nth(1).unwrap().to_owned();
    // A change in the commands the file would affect changes the key.
    fs::write(
        &project_file,
        "schema_version = 2\n[tools]\nusage = { zsh = [\"usage\", \"completion\", \"zsh\"] }\n",
    )
    .unwrap();
    let narrower = notice_for(&nested).expect("the narrower file still affects usage");
    assert!(narrower.contains("would change completions for usage."));
    assert_ne!(key(&notice), key(&narrower));
    fs::write(
        &project_file,
        r#"schema_version = 2
[patterns]
shared = { zsh = ["{}", "project-recipe"] }
[tools]
project-tool = "shared"
usage = { zsh = ["usage", "completion", "zsh"] }
"#,
    )
    .unwrap();
    assert_eq!(key(&notice), key(&notice_for(&nested).unwrap()));
    let check = run(&["registry", "check"], &nested);
    assert_eq!(
        output_text(check).trim(),
        format!(
            "Registry valid ({})\nSkipped {}: not trusted",
            global.display(),
            project_file.display()
        )
    );
    // Trust applies to the file, so nothing is reported elsewhere.
    let elsewhere_output = run(&explain, &elsewhere);
    assert!(elsewhere_output.status.success());
    assert!(elsewhere_output.stderr.is_empty());
    let trusted = output_text(run(&["trust"], &nested));
    assert_eq!(
        trusted.trim(),
        format!("Trusted {}", project_file.display())
    );
    assert_ne!(untrusted_state, registry_state(&nested));
    let trusted_run = run(&explain, &nested);
    assert!(trusted_run.status.success());
    assert!(trusted_run.stderr.is_empty());

    // The nearest ancestor's file applies on top of the user-wide registry.
    let report = output_text(run(&explain, &nested));
    assert!(
        report.starts_with(&format!(
            "registry: built-in + {} + {}\n",
            global.display(),
            project_file.display()
        )),
        "{report}"
    );
    for (tool, origin) in [
        (
            "project-tool",
            r#"[project entry, project pattern "shared"]"#,
        ),
        ("shared-tool", r#"[custom entry, project pattern "shared"]"#),
        ("usage", "[project entry]"),
    ] {
        let offer = format!("use {tool} ({tool}@1.0.0): generator");
        assert!(
            report
                .lines()
                .any(|line| line.starts_with(&offer) && line.ends_with(origin)),
            "missing {offer:?} with {origin}\n{report}"
        );
    }
    assert!(!report.contains("skip usage"), "{report}");
    let check = output_text(run(&["registry", "check"], &nested));
    assert_eq!(
        check.trim(),
        format!(
            "Registry valid ({}, {})",
            global.display(),
            project_file.display()
        )
    );

    // Outside the project only the user-wide registry applies.
    let report = output_text(run(&explain, &elsewhere));
    assert!(
        report.starts_with(&format!("registry: built-in + {}\n", global.display())),
        "{report}"
    );
    assert!(report.contains("skip usage: disabled by custom registry"));
    assert!(report.contains("skip project-tool: no registry entry"));

    // The fingerprint follows the project file in and out of existence.
    let elsewhere2 = root.join("elsewhere2");
    let deeper = elsewhere.join("deeper");
    fs::create_dir_all(&elsewhere2).unwrap();
    fs::create_dir_all(&deeper).unwrap();
    // Directories without any project file above them share one value.
    assert_eq!(registry_state(&elsewhere), registry_state(&elsewhere2));
    assert_eq!(registry_state(&elsewhere), registry_state(&deeper));
    // Directories under the project file share another, whatever their depth.
    assert_eq!(registry_state(&project), registry_state(&nested));
    assert_ne!(registry_state(&nested), registry_state(&elsewhere));
    let before = registry_state(&nested);
    fs::write(&project_file, "schema_version = 2\n").unwrap();
    assert_ne!(before, registry_state(&nested));

    // Editing the file revokes trust until it is approved again.
    fs::write(&project_file, "schema_version = 2\n# edited\n").unwrap();
    let output = run(&explain, &nested);
    assert!(output.status.success());
    assert!(String::from_utf8(output.stdout)
        .unwrap()
        .contains("changed since you trusted it"));
    // An unapproved file that changes nothing here is skipped without a warning.
    assert!(output.stderr.is_empty());
    // A revocation is announced again even when it affects the same commands
    // as an earlier notice for this path.
    fs::write(
        &project_file,
        "schema_version = 2\n[tools]\nusage = { zsh = [\"usage\", \"completion\", \"zsh\"] }\n",
    )
    .unwrap();
    let revoked = notice_for(&nested).expect("a changed file that affects usage is announced");
    assert!(
        revoked.contains("changed since you trusted it"),
        "{revoked}"
    );
    assert!(revoked.contains("would change completions for usage."));
    assert_ne!(key(&narrower), key(&revoked));
    fs::write(
        &project_file,
        "schema_version = 2\n[tools]\nunrelated = \"standard\"\n",
    )
    .unwrap();
    let output = run(&explain, &nested);
    assert!(output.status.success());
    assert!(output.stderr.is_empty(), "{:?}", output.stderr);

    // An invalid approved file names itself and keeps the invalid-registry exit code.
    fs::write(
        &project_file,
        "schema_version = 2\n[tools]\nx = \"shared\"\n",
    )
    .unwrap();
    output_text(run(&["trust"], &nested));
    fs::write(&global, "schema_version = 2\n").unwrap();
    let output = run(&explain, &nested);
    assert_eq!(output.status.code(), Some(3));
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(error.contains(project_file.to_str().unwrap()), "{error}");
    assert!(error.contains("unknown pattern"), "{error}");
    assert_eq!(
        output_text(run(&["untrust"], &nested)).trim(),
        format!("Untrusted {}", project_file.display())
    );
    assert!(run(&explain, &nested).status.success());
    let missing = run(&["trust"], &elsewhere);
    assert_eq!(missing.status.code(), Some(1));
    assert!(String::from_utf8(missing.stderr)
        .unwrap()
        .contains(".mise-auto-completions.toml"));
}
