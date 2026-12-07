"""Exercise the installed shell hooks against isolated, linked mise installations."""
import json
import shlex
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

HERE = Path(__file__).parent.resolve()


def executable(path, body):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("#!/bin/sh\nset -eu\n" + body + "\n")
    path.chmod(0o755)


def mise_fixture(root, cli):
    for path in ("home", "config/mise", "one", "two", "outside", "tools", "shadow", "bin"):
        (root / path).mkdir(parents=True)
    mise = shutil.which("mise")
    if not mise:
        raise RuntimeError("The integration tests require mise on PATH")
    (root / "bin/mise").symlink_to(mise)
    env = {
        "HOME": str(root / "home"), "FIXTURE": str(root), "CLI": str(cli),
        "PATH": f"{root}/bin:/usr/bin:/bin:/usr/sbin:/sbin", "TERM": "xterm",
        "XDG_CONFIG_HOME": str(root / "config"), "XDG_DATA_HOME": str(root / "data"),
        "XDG_STATE_HOME": str(root / "state"), "XDG_CACHE_HOME": str(root / "cache"),
        "MISE_CONFIG_DIR": str(root / "config/mise"), "MISE_DATA_DIR": str(root / "data/mise"),
        "MISE_GLOBAL_CONFIG_FILE": str(root / "config/mise/config.toml"),
        "MISE_SYSTEM_CONFIG_FILE": str(root / "system.toml"),
        "MISE_STATE_DIR": str(root / "state/mise"), "MISE_CACHE_DIR": str(root / "cache/mise"),
        "MISE_TRUSTED_CONFIG_PATHS": str(root), "MISE_CEILING_PATHS": str(root),
        "MISE_AUTO_INSTALL": "0", "MISE_DISABLE_UPDATE_WARNING": "1",
        "MISE_NOT_FOUND_AUTO_INSTALL": "0", "MISE_COLOR": "0",
    }
    (root / "config/mise/config.toml").touch()
    (root / "system.toml").touch()
    (root / "outside/mise.toml").touch()
    return mise, env


def run_shell(shell, root, cli):
    binary = shutil.which(shell)
    if not binary:
        raise RuntimeError(f"The integration tests require {shell} on PATH")
    mise, env = mise_fixture(root, cli)
    for project, version in (("one", "1.0.0"), ("two", "2.0.0")):
        (root / project / "mise.toml").write_text(
            f'[tools]\npnpm = "{version}"\nuv = "{version}"\nhyperfine = "{version}"\n'
        )
        for tool in ("pnpm", "uv", "hyperfine"):
            install = root / "tools" / tool / version
            names = [tool, "uvx"] if tool == "uv" else [tool]
            for name in names:
                # The canonical script deliberately registers pnpm only, exercising the alias adapter.
                generate = f"""if test -f "$FIXTURE/fail"; then echo partial; exit 17; fi
if test "$*" = "candidate"; then
    echo "{name}-{project}"
    exit
fi
echo "{name} {project} $*" >> "$FIXTURE/generations"
case "$*" in
  'completion bash'|'generate-shell-completion bash'|'--generate-shell-completion bash')
    cat <<'SCRIPT'
_fixture_shared() {{ COMPREPLY=("$(command {name} candidate)"); }}
complete -F _fixture_shared {name}
SCRIPT
    ;;
  'completion fish'|'generate-shell-completion fish'|'--generate-shell-completion fish')
    echo 'complete -c {name} -fa "(command {name} candidate)"' ;;
  'completion zsh'|'generate-shell-completion zsh'|'--generate-shell-completion zsh')
    cat <<'SCRIPT'
#compdef {name}
_fixture_shared() {{ command {name} candidate; }}
compdef _fixture_shared {name}
SCRIPT
    ;;
  *) exit 19 ;;
esac"""
                executable(install / "bin" / name, generate if tool != "hyperfine" else "exit 25")
            if tool == "pnpm":
                (install / "bin/pn").symlink_to("pnpm")
            if tool == "hyperfine":
                (install / "_hyperfine").write_text(f"#compdef hyperfine\nprint -r -- static-{project}\n")
                (install / "hyperfine.bash").write_text(f"complete -W 'static-{project}' hyperfine\n")
                (install / "hyperfine.fish").write_text(f"complete -c hyperfine -fa static-{project}\n")
            subprocess.run([mise, "link", f"{tool}@{version}", install], cwd=root / "outside",
                           env=env, capture_output=True, check=True)
    executable(root / "shadow/pn", 'echo "external generator ran" >> "$FIXTURE/error"; exit 3')
    if shell == "bash":
        check_resolver(root, env, cli)
    options = {"bash": ["--noprofile", "--norc"], "zsh": ["-f"], "fish": ["--no-config"]}
    result = subprocess.run([binary, *options[shell], HERE / f"lifecycle.{shell}"],
                            cwd=root / "outside", env=env, capture_output=True, text=True)
    if result.returncode or result.stderr:
        raise AssertionError(f"{shell} exited {result.returncode}\n{result.stdout}\n{result.stderr}")
    assert not (root / "error").exists()
    print(f"{shell}: passed", flush=True)


def check_resolver(root, env, cli):
    both = root / "both"
    both.mkdir()
    (both / "mise.toml").write_text('[tools]\npnpm = ["1.0.0", "2.0.0"]\n')
    # Select the second active version on PATH. An inactive, installed uv must
    # be ignored, and an external pn must not suppress the pnpm binding.
    paths = [root / "shadow", root / "tools/pnpm/2.0.0/bin",
             root / "tools/pnpm/1.0.0/bin", root / "tools/uv/1.0.0/bin"]
    run_env = dict(env, PATH=":".join(map(str, paths)) + ":" + env["PATH"])
    output = subprocess.check_output([cli, "plan", "bash"], cwd=both, env=run_env, text=True)
    offers = [shlex.split(line) for line in output.splitlines()]
    assert [o[1] for o in offers] == ["pnpm"], offers
    assert json.loads(offers[0][3])["version"] == "2.0.0"
    # Check the reverse shadow too. Only the alias is eligible, and its
    # generator must be the sibling pnpm, even with a different pnpm on PATH.
    (root / "shadow/pn").rename(root / "shadow/pnpm")
    output = subprocess.check_output([cli, "plan", "bash"], cwd=both, env=run_env, text=True)
    offer, = [shlex.split(line) for line in output.splitlines()]
    assert offer[1:3] == ["pn", "pnpm"]
    assert Path(json.loads(offer[3])["source"]).samefile(paths[1] / "pnpm")
    (root / "shadow/pnpm").rename(root / "shadow/pn")


if __name__ == "__main__":
    cli = Path(sys.argv[1]).resolve()
    for target in ("bash", "fish", "zsh"):
        with tempfile.TemporaryDirectory(prefix=f"mise completions {target} ") as directory:
            run_shell(target, Path(directory), cli)
