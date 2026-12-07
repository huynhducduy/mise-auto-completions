use serde_json::json;
use std::{
    env, fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
};

const CLI: &str = env!("CARGO_BIN_EXE_mise-auto-completions");
const AQUA_YQ: &str = "aqua:mikefarah/yq";
const GITHUB_YQ: &str = "github:mikefarah/yq";
const AQUA_UV: &str = "aqua:astral-sh/uv";

fn executable(path: &Path, contents: &str) {
    fs::write(path, contents).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn install(root: &Path, name: &str, commands: &[&str]) -> PathBuf {
    let install = root.join(name);
    let bin = install.join("bin");
    fs::create_dir_all(&bin).unwrap();
    for command in commands {
        executable(&bin.join(command), "#!/bin/sh\nexit 1\n");
    }
    install
}

#[test]
fn qualified_custom_entries_replace_only_their_exact_installation() {
    let work = tempfile::tempdir().unwrap();
    let root = work.path();
    let bin = root.join("bin");
    fs::create_dir(&bin).unwrap();
    executable(
        &bin.join("mise"),
        "#!/bin/sh\nexec /bin/cat \"$FIXTURE_INVENTORY\"\n",
    );
    let aqua_yq = install(root, "aqua-yq", &["yq"]);
    let github_yq = install(root, "github-yq", &["yq"]);
    let aqua_uv = install(root, "aqua-uv", &["uv", "uvx"]);
    let inventory_path = root.join("inventory.json");
    fs::write(
        &inventory_path,
        json!({
            AQUA_YQ: [{ "version": "1.0", "install_path": aqua_yq }],
            GITHUB_YQ: [{ "version": "2.0", "install_path": github_yq }],
            AQUA_UV: [{ "version": "3.0", "install_path": aqua_uv }],
        })
        .to_string(),
    )
    .unwrap();

    let data = root.join("data");
    let registry = data.join("mise-auto-completions/registry.toml");
    fs::create_dir_all(registry.parent().unwrap()).unwrap();
    let write_registry = |yq: &str, generic: &str| {
        fs::write(
            &registry,
            format!(
                "schema_version = 2\n[tools]\n\"{AQUA_YQ}\" = {yq}\n\"{AQUA_UV}\" = false\n{generic}"
            ),
        )
        .unwrap();
    };
    let run = |args: &[&str], first: &Path, second: &Path| {
        let path = env::join_paths([
            bin.clone(),
            first.join("bin"),
            second.join("bin"),
            aqua_uv.join("bin"),
        ])
        .unwrap();
        let output = Command::new(CLI)
            .args(args)
            .env("PATH", path)
            .env("XDG_CACHE_HOME", root.join("cache"))
            .env("XDG_DATA_HOME", &data)
            .env("FIXTURE_INVENTORY", &inventory_path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    let explain = ["plan", "--explain", "zsh"];
    let custom = r#"{ completion_name = "yq", zsh = ["yq", "custom-zsh"] }"#;

    write_registry(custom, "");
    let report = run(&explain, &aqua_yq, &github_yq);
    assert!(
        report.contains("use yq (aqua:mikefarah/yq@1.0)"),
        "{report}"
    );
    assert!(
        report.contains("skip aqua:astral-sh/uv: disabled by custom registry"),
        "{report}"
    );
    assert!(!report.contains("use uv ("), "{report}");
    assert!(report.contains("use uvx (uvx@3.0)"), "{report}");
    let report = run(&["diagnose", "zsh", "yq"], &aqua_yq, &github_yq);
    assert!(report.contains(r#"["custom-zsh"]"#), "{report}");

    let report = run(&["plan", "--explain", "fish"], &aqua_yq, &github_yq);
    assert!(
        report.contains("skip yq (aqua:mikefarah/yq): no recipe for fish"),
        "{report}"
    );
    assert!(!report.contains("use yq ("), "{report}");
    let report = run(&explain, &github_yq, &aqua_yq);
    assert!(report.contains("use yq (yq@2.0)"), "{report}");

    write_registry("false", "");
    let report = run(&explain, &aqua_yq, &github_yq);
    assert!(
        report.contains("skip aqua:mikefarah/yq: disabled by custom registry"),
        "{report}"
    );
    assert!(!report.contains("use yq ("), "{report}");
    let report = run(&explain, &github_yq, &aqua_yq);
    assert!(report.contains("use yq (yq@2.0)"), "{report}");
    assert!(
        !report.contains("skip github:mikefarah/yq: disabled"),
        "{report}"
    );

    write_registry(custom, "yq = false\n");
    let report = run(&explain, &aqua_yq, &github_yq);
    assert!(
        report.contains("use yq (aqua:mikefarah/yq@1.0)"),
        "{report}"
    );
    assert!(
        !report.contains("skip aqua:mikefarah/yq: disabled"),
        "{report}"
    );
    let report = run(&explain, &github_yq, &aqua_yq);
    assert!(
        report.contains("skip github:mikefarah/yq: disabled by custom registry"),
        "{report}"
    );
    assert!(!report.contains("use yq ("), "{report}");
}
