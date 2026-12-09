"""Drive Tab at the interactive prompt with a real terminal and no shell profiles."""
import errno
import fcntl
import json
import os
from pathlib import Path
import pty
import re
import select
import shlex
import shutil
import signal
import struct
import subprocess
import sys
import tempfile
import termios
import time
from contextlib import contextmanager

from lifecycle import executable, mise_fixture


PROMPT = "__COMPLETION_TEST_READY__> "
SHELL_ARGS = {
    "bash": ["--noprofile", "--norc", "-i"],
    "zsh": ["-f", "-i"],
    "fish": ["--no-config", "-i"],
}
SETUP = {
    "bash": '''
        set -o emacs
        _completion_test_record() { printf '\\nCOMPLETION_TEST_RESULT %s\\n' "$*"; }
        complete -W original pn
        eval "$(mise activate bash)"
        eval "$("$CLI" activate bash)"
    ''',
    "zsh": '''
        bindkey -e
        autoload -Uz compinit
        compinit -u -D
        _completion_test_record() { printf '\\nCOMPLETION_TEST_RESULT %s\\n' "$*"; }
        _completion_test_original() { compadd original; }
        compdef _completion_test_original pn
        eval "$(mise activate zsh)"
        eval "$("$CLI" activate zsh)"
    ''',
    "fish": '''
        fish_default_key_bindings
        function _completion_test_record
            printf '\\nCOMPLETION_TEST_RESULT %s\\n' (string join ' ' -- $argv)
        end
        complete -c pn -fa original
        mise activate fish | source
        "$CLI" activate fish | source
    ''',
}
FIXTURE_COMPLETIONS = {
    "bash": '''
        _fixture_pnpm() { COMPREPLY=("$(command pnpm completion-server)"); }
        complete -F _fixture_pnpm pnpm
    ''',
    "zsh": '''
        #compdef pnpm
        _fixture_pnpm() { compadd -- "$(command pnpm completion-server)"; }
        compdef _fixture_pnpm pnpm
    ''',
    "fish": '''
        complete -c pnpm -fa '(command pnpm completion-server)'
    ''',
}


class Terminal:
    def __init__(self, fd):
        self.fd = fd
        self.output = bytearray()
        self.transcript = bytearray()

    def send(self, keys):
        os.write(self.fd, keys.encode())

    def expect(self, pattern):
        target = pattern.encode()
        deadline = time.monotonic() + 10
        while (end := self.output.find(target)) < 0:
            remaining = deadline - time.monotonic()
            if remaining <= 0 or not select.select([self.fd], [], [], remaining)[0]:
                raise AssertionError(f"Expected {pattern!r}\n{self.transcript.decode(errors='replace')}")
            try:
                chunk = os.read(self.fd, 4096)
            except OSError as err:
                if err.errno != errno.EIO:
                    raise
                chunk = b""
            if not chunk:
                raise AssertionError(f"Shell exited before {pattern!r}\n{self.transcript.decode(errors='replace')}")
            self.output.extend(chunk)
            self.transcript.extend(chunk)
        before = self.output[:end].decode(errors="replace")
        del self.output[:end + len(target)]
        return before

    def command(self, command, expected_line=None, notice=None):
        self.send(command + "\n")
        if expected_line is not None:
            self.expect(f"\r\n{expected_line}\r\n")
        attempt = None
        if notice is not None:
            self.expect(f"{notice}. See mise-auto-completions diagnose --attempt ")
            attempt = self.expect("\r\n")
            assert re.fullmatch(r"[0-9a-f]{24}", attempt), attempt
        self.expect(PROMPT)
        return attempt

    def complete(self, partial, expected, notice=None):
        # Tab runs the editor's normal completion. Ctrl-A then adds a recorder
        # in front of the completed line so Enter captures the words safely.
        return self.command(partial + "\t\x01_completion_test_record ", f"COMPLETION_TEST_RESULT {expected}", notice)


@contextmanager
def interactive_shell(binary, args, cwd, env):
    pid, fd = pty.fork()
    if pid == 0:
        try:
            os.chdir(cwd)
            os.execve(binary, [binary, *args], env)
        finally:
            os._exit(127)
    try:
        fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 120, 0, 0))
        yield Terminal(fd)
    finally:
        try:
            os.kill(pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        os.close(fd)
        os.waitpid(pid, 0)


def load_releases():
    names = ("MISE_TEST_PNPM_ONE", "MISE_TEST_PNPM_TWO")
    paths = [os.environ.get(name) for name in names]
    if not any(paths):
        return None
    if not all(paths):
        raise ValueError(f"Set both {' and '.join(names)} to test standalone pnpm releases")
    releases = []
    for path in paths:
        binary = Path(path).resolve(strict=True)
        version = subprocess.check_output([binary, "--version"], text=True).strip()
        if not re.fullmatch(r"\d+\.\d+\.\d+(?:[-+][A-Za-z0-9.+-]+)?", version):
            raise ValueError(f"Expected a pnpm release version from {binary}, got {version!r}")
        releases.append((version, binary))
    if releases[0][0] == releases[1][0]:
        raise ValueError("The pnpm release binaries must report different versions")
    return releases


def provision(root, cli, shell, releases):
    mise, env = mise_fixture(root, cli)
    if shell == "fish":
        # The test PTY has no emulator to answer terminal capability queries.
        env["fish_features"] = "no-query-term,no-mark-prompt"
    for project, (version, release) in zip(("one", "two"), releases):
        location = root / project
        candidate = f"project-{project}"
        (location / "package.json").write_text(
            json.dumps({"name": project, "scripts": {candidate: "true"}})
        )
        (location / "mise.toml").write_text(f'[tools]\npnpm = "{version}"\n')
        install = root / "tools" / version
        log_runtime = f'printf "%s\\n" {shlex.quote(version)} >> "$FIXTURE/runtime"'
        if release is None:
            completion = FIXTURE_COMPLETIONS[shell]
            body = f'''case "$1" in
                --version) echo {version} ;;
                completion)
                    case "$(cat "$FIXTURE/generator-mode" 2>/dev/null || :)" in
                        fail) echo 'fixture generator error' >&2; exit 17 ;;
                        slow)
                            echo 'partial generator output'
                            sleep 20 &
                            printf '%s\\n' "$!" > "$FIXTURE/generator-child"
                            wait
                            ;;
                    esac
                    printf '%s\\n' {shlex.quote(completion)} ;;
                completion-server) {log_runtime}; echo {candidate} ;;
                *) exit 1 ;;
            esac'''
        else:
            body = f'''if [ "${{1-}}" = completion-server ]; then
                {log_runtime}
            fi
            exec {shlex.quote(str(release))} "$@"'''
        executable(install / "bin/pnpm", body)
        (install / "bin/pn").symlink_to("pnpm")
        subprocess.run([mise, "link", f"pnpm@{version}", install], cwd=root / "outside",
                       env=env, capture_output=True, check=True)
    executable(root / "bin/pn", "exit 19")
    prompt = (f"function fish_prompt; printf '%s' '{PROMPT}'; end"
              if shell == "fish" else f"PS1='{PROMPT}'")
    (root / "startup").write_text(SETUP[shell] + prompt + "\n")
    return env


def check_generator_failure(terminal, root, shell):
    diagnose = f'"$CLI" diagnose {shell} pn'
    mode = root / "generator-mode"
    terminal.command(diagnose, "Status: no recorded attempt")
    assert f'["completion", "{shell}"]'.encode() in terminal.transcript
    mode.write_text("fail")
    if shell == "bash":
        (root / "one/local file").touch()
        terminal.command('_completion_test_count() { printf "\\nCOMPLETION_TEST_RESULT %s:%s\\n" "$#" "$*"; }')
        failure = terminal.command(
            "pnpm local\t\x01_completion_test_count ",
            "COMPLETION_TEST_RESULT 2:pnpm local file",
            "pnpm completion failed",
        )
    else:
        failure = terminal.complete("pn ori", "pn original", "pn completion failed")
    assert b"fixture generator error" not in terminal.transcript
    terminal.complete("pn ori", "pn original")
    assert terminal.transcript.count(b"completion failed. See mise-auto-completions diagnose") == 1
    terminal.command(
        diagnose, "Last failure: generator failed with exit status: 17: fixture generator error"
    )

    terminal.command('cd "$FIXTURE/two"')
    mode.write_text("slow")
    # Clear the command line after Tab and switch projects before the notice.
    timeout = terminal.command(
        'pn ori\t\x15cd "$FIXTURE/one"', notice="pn completion timed out"
    )
    assert b"generator timed out" not in terminal.transcript
    report_start = len(terminal.transcript)
    terminal.command(
        f'"$CLI" diagnose --attempt {timeout}', "Failure: generator timed out after 2 seconds"
    )
    report = terminal.transcript[report_start:]
    assert f"Completion for pn (pnpm@2.0.0, {shell})".encode() in report, report
    assert f'Directory: "{(root / "two").resolve()}"'.encode() in report, report
    terminal.command('cd "$FIXTURE/two"')
    terminal.command(diagnose, "Last failure: generator timed out after 2 seconds")
    child = (root / "generator-child").read_text().strip()
    deadline = time.monotonic() + 1
    while True:
        status = subprocess.run(["ps", "-o", "stat=", "-p", child], capture_output=True, text=True)
        if not status.stdout.strip() or status.stdout.lstrip().startswith("Z"):
            break
        assert time.monotonic() < deadline, status.stdout
        time.sleep(0.02)

    terminal.complete("pn ori", "pn original")
    assert (root / "generator-child").read_text().strip() == child

    mode.unlink()
    terminal.command(f'"$CLI" retry {shell} pn')
    terminal.command(diagnose, "Status: cached")
    terminal.command('cd "$FIXTURE/one"')
    terminal.complete("pn run project-", "pn run project-one")
    terminal.command(diagnose, "Status: cached")
    terminal.command(
        f'"$CLI" diagnose --attempt {failure}',
        "Failure: generator failed with exit status: 17: fixture generator error",
    )


def check_custom_registry(terminal, root, shell, version):
    terminal.command('cd "$FIXTURE/one"')
    registry = root / "data/mise-auto-completions/registry.toml"
    registry.parent.mkdir(parents=True, exist_ok=True)
    filename = f"override.{shell}"
    script = {
        "bash": "complete -W registry-override pnpm\n",
        "fish": "complete -c pnpm -fa registry-override\n",
        "zsh": "#compdef pnpm\ncompadd -Q -- registry-override\n",
    }
    (root / "tools" / version / filename).write_text(script[shell])
    registry.write_text(
        f'schema_version = 2\n[tools]\n'
        f'pnpm = {{ aliases = ["pn"], {shell} = {{ path = "{filename}" }} }}\n'
    )
    terminal.command("true")
    terminal.complete("pn registry-", "pn registry-override")

    registry.write_text("schema_version = 2\n[tools]\npnpm = false\n")
    terminal.command("true")
    terminal.complete("pn ori", "pn original")

    registry.unlink()
    terminal.command("true")
    terminal.complete("pn run project-", "pn run project-one")
    terminal.command('cd "$FIXTURE/outside"')


def check_tab(cli, shell, releases):
    binary = shutil.which(shell)
    if not binary:
        raise RuntimeError(f"The integration tests require {shell} on PATH")
    with tempfile.TemporaryDirectory(prefix=f"mise interactive {shell} ") as directory:
        root = Path(directory)
        env = provision(root, cli, shell, releases)
        with interactive_shell(binary, SHELL_ARGS[shell], root / "outside", env) as terminal:
            terminal.command('source "$FIXTURE/startup"')
            for project, (version, _) in zip(("one", "two"), releases):
                terminal.command(f'cd "$FIXTURE/{project}"')
                terminal.command("echo; pnpm --version", version)
                if project == "one" and releases[0][1] is None:
                    check_generator_failure(terminal, root, shell)
                for name in ("pn", "pnpm"):
                    runtime = root / "runtime"
                    runtime.unlink(missing_ok=True)
                    terminal.complete(f"{name} run project-", f"{name} run project-{project}")
                    invocations = runtime.read_text().splitlines()
                    assert invocations == [version], (name, project, version, invocations)
            terminal.command('cd "$FIXTURE/outside"')
            terminal.complete("pn ori", "pn original")
            check_custom_registry(terminal, root, shell, releases[0][0])
            check_project_registry(terminal, root, shell, releases[0][0])
            if shell == "zsh" and releases[0][1] is None:
                check_zsh_hooks(terminal, root)
            if shell == "bash" and releases[0][1] is None:
                check_bash_packslip(terminal, root, binary)
        if shell == "bash" and releases[0][1] is None:
            check_bash_system_packslip(root, binary, env)


def check_project_registry(terminal, root, shell, version):
    terminal.command('cd "$FIXTURE/outside"')
    project = root / "one"
    registry = project / ".mise-auto-completions.toml"
    filename = f"project.{shell}"
    script = {
        "bash": "complete -W project-registry-override pnpm\n",
        "fish": "complete -c pnpm -fa project-registry-override\n",
        "zsh": "#compdef pnpm\ncompadd -Q -- project-registry-override\n",
    }
    (root / "tools" / version / filename).write_text(script[shell])
    content = (
        f'schema_version = 2\n[tools]\n'
        f'pnpm = {{ aliases = ["pn"], {shell} = {{ path = "{filename}" }} }}\n'
    )
    registry.write_text(content)

    # An unapproved file is skipped and reported once, and the other
    # completions keep working.
    start = len(terminal.transcript)
    terminal.command('cd "$FIXTURE/one"')
    terminal.command("true")
    report = terminal.transcript[start:]
    assert report.count(b"would change completions for pn, pnpm") == 1, report
    terminal.complete("pn run project-", "pn run project-one")

    # Approving it applies the file at the next prompt.
    start = len(terminal.transcript)
    terminal.command('"$CLI" trust')
    assert f"Trusted {registry.resolve()}".encode() in terminal.transcript[start:]
    terminal.command("true")
    terminal.complete("pn project-registry-", "pn project-registry-override")

    # The file applies only inside its project.
    terminal.command('cd "$FIXTURE/outside"')
    terminal.complete("pn ori", "pn original")
    terminal.command('cd "$FIXTURE/one"')
    terminal.complete("pn project-registry-", "pn project-registry-override")

    # An edit revokes approval until it is approved again. It is announced even
    # though the affected commands match an earlier notice, and only once.
    start = len(terminal.transcript)
    registry.write_text(content + "# edited\n")
    terminal.command("true")
    terminal.command("true")
    changed = terminal.transcript[start:]
    assert changed.count(b"changed since you trusted it") == 1, changed
    terminal.complete("pn run project-", "pn run project-one")
    start = len(terminal.transcript)
    terminal.command('"$CLI" untrust')
    assert f"Untrusted {registry.resolve()}".encode() in terminal.transcript[start:]
    registry.unlink()
    terminal.command("true")
    terminal.complete("pn run project-", "pn run project-one")
    terminal.command('cd "$FIXTURE/outside"')


def check_zsh_hooks(terminal, root):
    log = root / "refresh-log"
    executable(root / "logged-cli", 'echo "$1" >> "$FIXTURE/refresh-log"\nexec "$CLI" "$@"')
    terminal.command('__mise_auto_completions_bin="$FIXTURE/logged-cli"')
    terminal.command('cd "$FIXTURE/outside"')
    # The real preexec hook defers both directory changes to the precmd that follows.
    log.unlink(missing_ok=True)
    terminal.command('cd "$FIXTURE/one"; cd "$FIXTURE/two"')
    calls = log.read_text().splitlines()
    assert calls == ["path-state", "plan"], calls
    terminal.complete("pn run project-", "pn run project-two")
    # Without our precmd hook nothing would end the deferral, so cd refreshes at once.
    terminal.command("precmd_functions=()")
    for project in ("one", "two", "one"):
        terminal.command(f'cd "$FIXTURE/{project}"')
        terminal.complete("pn run project-", f"pn run project-{project}")
    log.unlink()
    terminal.command('cd "$FIXTURE/two"; cd "$FIXTURE/one"')
    calls = log.read_text().splitlines()
    assert calls.count("path-state") == 2, calls
    terminal.complete("pn run project-", "pn run project-one")
    terminal.command('cd "$FIXTURE/outside"')


def check_bash_packslip(terminal, root, binary):
    # Bash 3.2 has no default compspec. Use the bash-completion entry point
    # with a fixture so the suite needs no separate bash-completion install.
    if subprocess.run([binary, "--noprofile", "--norc", "-c", "complete -D -W test"],
                      capture_output=True).returncode:
        return
    directory = root / "data/bash-completion/completions"
    directory.mkdir(parents=True, exist_ok=True)
    (directory / "pnpm").write_text('''
__mise_complete_pnpm() { COMPREPLY=(packslip); }
complete -F __mise_complete_pnpm pnpm
touch "$FIXTURE/packslip-loaded"
''')
    (root / "bash-completion").write_text('''
        _comp_complete_load() {
            if [[ -f "$FIXTURE/enable-packslip" ]]; then
                source "$XDG_DATA_HOME/bash-completion/completions/$1"
            else
                complete -W fallback "$1"
            fi
            return 124
        }
        complete -D -F _comp_complete_load
    ''')
    terminal.command('cd "$FIXTURE/one"')
    terminal.command('source "$FIXTURE/bash-completion"')
    assert not (root / "packslip-loaded").exists()
    terminal.complete("pnpm run project-", "pnpm run project-one")
    explicit = "../tools/1.0.0/bin/pnpm"
    for _ in range(2):
        terminal.complete(f"{explicit} run project-", f"{explicit} run project-one")
    (root / "enable-packslip").touch()
    terminal.complete("pnpm pack", "pnpm packslip")
    assert (root / "packslip-loaded").exists()


def check_bash_system_packslip(root, binary, env):
    if subprocess.run([binary, "--noprofile", "--norc", "-c", "complete -D -W test"],
                      capture_output=True).returncode:
        return
    library = root / "completion library"
    system_root = root / "system share"
    system = system_root / "bash-completion/completions"
    (library / "completions").mkdir(parents=True)
    system.mkdir(parents=True)
    ordinary = library / "completions/pnpm"
    ordinary.write_text('touch "$FIXTURE/ordinary-loaded"\ncomplete -W ordinary pnpm\n')
    (system / "pnpm").write_text('''
__mise_complete_pnpm() { COMPREPLY=(system-packslip); }
complete -F __mise_complete_pnpm pnpm
touch "$FIXTURE/system-packslip-loaded"
''')
    (root / "system-bash-completion").write_text('''
        _comp__base_directory="$FIXTURE/completion library"
        _comp_complete_load() {
            local -a data_dirs
            local file
            IFS=: read -r -a data_dirs <<< "$XDG_DATA_DIRS"
            for file in "$_comp__base_directory/completions/$1" \
                        "${data_dirs[@]/%//bash-completion/completions/$1}"; do
                [[ -f $file ]] && source "$file" && return 124
            done
            return 1
        }
        complete -D -F _comp_complete_load
    ''')
    env = dict(env, BASH_COMPLETION_USER_DIR=str(root / "empty user root"),
               XDG_DATA_DIRS=f"{root / 'empty system root'}:{system_root}")
    with interactive_shell(binary, SHELL_ARGS["bash"], root / "outside", env) as terminal:
        terminal.command('source "$FIXTURE/startup"')
        terminal.command('source "$FIXTURE/system-bash-completion"')
        terminal.command('cd "$FIXTURE/one"')
        terminal.complete("pnpm run project-", "pnpm run project-one")
        assert not (root / "ordinary-loaded").exists()
        assert not (root / "system-packslip-loaded").exists()
        ordinary.unlink()
        terminal.complete("pnpm system-", "pnpm system-packslip")
        assert (root / "system-packslip-loaded").exists()


if __name__ == "__main__":
    cli = Path(sys.argv[1]).resolve()
    suites = [("fixtures", [("1.0.0", None), ("2.0.0", None)])]
    releases = load_releases()
    if releases:
        suites.append(("pnpm releases", releases))
    for label, releases in suites:
        for shell in SHELL_ARGS:
            check_tab(cli, shell, releases)
            print(f"{shell} Tab with {label}: passed", flush=True)
