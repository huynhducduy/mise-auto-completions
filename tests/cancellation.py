"""Interrupt completion in a real terminal and check its generator group."""
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import time

from interactive import SHELL_ARGS, interactive_shell, provision


def generator_is_running(group, child):
    statuses = subprocess.run(
        ["ps", "-o", "stat=", "-p", f"{group},{child}"], capture_output=True, text=True
    ).stdout.split()
    return any(not status.startswith("Z") for status in statuses)


def check_cancellation(root, cli, shell, binary):
    env = provision(root, cli, shell, [("1.0.0", None), ("2.0.0", None)])
    mode = root / "generator-mode"
    started = root / "generator-child"
    with interactive_shell(binary, SHELL_ARGS[shell], root / "outside", env) as terminal:
        terminal.command('source "$FIXTURE/startup"')
        terminal.command('cd "$FIXTURE/one"')
        mode.write_text("slow")
        terminal.send("pn ori\t")
        deadline = time.monotonic() + 2
        child = ""
        while not child:
            assert time.monotonic() < deadline, f"{shell}: generator did not start"
            if started.exists():
                child = started.read_text().strip()
            time.sleep(0.01)

        pid = int(child)
        group = os.getpgid(pid)
        assert group != os.getpgrp()
        try:
            terminal.send("\x03")
            deadline = time.monotonic() + 1
            while generator_is_running(group, pid):
                assert time.monotonic() < deadline, f"{shell}: Ctrl-C left generator group {group} running"
                time.sleep(0.01)
        finally:
            if generator_is_running(group, pid):
                try:
                    os.killpg(group, signal.SIGKILL)
                except ProcessLookupError:
                    pass

        # Bash 5.2 on macOS can drop the first character of the command
        # submitted after interrupted completion. Submit an empty line in Bash.
        clear_input = "\x15\n" if shell == "bash" else "\x15"
        terminal.command(f'{clear_input}"$CLI" diagnose {shell} pn', "Status: no recorded attempt")
        assert b"completion failed" not in terminal.transcript, terminal.transcript
        assert b"completion timed out" not in terminal.transcript, terminal.transcript
        assert b"Killed by signal" not in terminal.transcript, terminal.transcript

        mode.unlink()
        terminal.complete("pn run project-", "pn run project-one")


if __name__ == "__main__":
    cli = Path(sys.argv[1]).resolve()
    for shell in SHELL_ARGS:
        binary = shutil.which(shell)
        if not binary:
            raise RuntimeError(f"The integration tests require {shell} on PATH")
        with tempfile.TemporaryDirectory(prefix=f"mise cancel {shell} ") as directory:
            check_cancellation(Path(directory), cli, shell, binary)
        print(f"{shell} Ctrl-C: passed", flush=True)
