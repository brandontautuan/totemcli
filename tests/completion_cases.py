"""Exercise the generated completion scripts in the shells that load them."""
import os
import pty
import select
import shutil
import subprocess
import sys
import termios
import time
from pathlib import Path


SHELLS = ("bash", "zsh", "fish")

# Each driver prints the candidates for every line passed to it, then "--end--".
# A shell calls these functions itself on Tab. Calling them directly gives an
# exact list to compare. The Tab key has its own test below.
DRIVERS = {
    "bash": r"""
source "$1"; shift
for line; do
    COMP_LINE=$line COMP_POINT=${#line} COMP_WORDS=($line) COMPREPLY=()
    [[ $line == *' ' ]] && COMP_WORDS+=('')
    COMP_CWORD=$((${#COMP_WORDS[@]} - 1))
    _totemcli
    printf '%s\n' "${COMPREPLY[@]}" --end--
done
""",
    # Outside a widget, stand in for the builtins that add matches.
    "zsh": r"""
compdef() { : }
_describe() {
    shift
    for name; do [[ $name == -- ]] || print -rl -- ${${(P)name}%%:*}; done
}
compadd() { shift; print -rl -- "$@" }
_files() { : }
source "$1"; shift
for line; do
    words=("${(@s: :)line}") CURRENT=${#words}
    _totemcli
    print -r -- --end--
done
""",
    "fish": r"""
source $argv[1]
for line in $argv[2..-1]
    complete -C $line | string split -f1 \t
    echo -- --end--
end
""",
}


class CompletionTests:
    def script(self, shell):
        if not shutil.which(shell):
            self.skipTest(f"{shell} is not installed")
        path = self.root.parent / f"completion.{shell}"
        path.write_text(self.run_cli("--completions", shell))
        return path

    def shell_env(self):
        # Use an empty home so personal shell settings cannot change the result.
        home = self.root.parent / "home"
        home.mkdir(exist_ok=True)
        # Stand in for the CLI and log each start, which Tab must never cause.
        bins = self.root.parent / "bin"
        bins.mkdir(exist_ok=True)
        for name in ("totem", "totemcli"):
            stub = bins / name
            stub.write_text(f"#!/bin/sh\n{{ echo \"$0\"; printf '%s\\n' \"$@\"; echo end; }} >> '{self.log}'\n")
            stub.chmod(0o755)
        # Fish 4 waits for a reply that this terminal never sends.
        return dict(PATH=f"{bins}:{self.env['PATH']}", HOME=str(home), TERM="xterm-256color",
                    LC_ALL="C.UTF-8", fish_features="no-query-term")

    @property
    def log(self):
        return self.root.parent / "ran"

    def offers(self, shell, script, *lines):
        flags = {"bash": ["--noprofile", "--norc"], "zsh": ["-f"], "fish": ["--no-config"]}[shell]
        proc = subprocess.run(
            [shell, *flags, "-c", DRIVERS[shell], *([shell] if shell != "fish" else []), script, *lines],
            cwd=self.root, env=self.shell_env(), capture_output=True, text=True, timeout=20,
        )
        self.assertEqual((proc.returncode, proc.stderr), (0, ""))
        self.assertFalse(self.log.exists(), "Tab started the CLI")
        groups = proc.stdout.split("--end--\n")
        self.assertEqual(groups.pop(), "")
        self.assertEqual(len(groups), len(lines))
        # Zsh leaves matching the typed prefix to the builtins replaced above.
        return [{word for word in group.split() if word.startswith(line.rsplit(" ", 1)[1])}
                for line, group in zip(lines, groups)]

    def test_completion_scripts_parse_in_their_shell(self):
        for shell in SHELLS:
            with self.subTest(shell=shell):
                script = self.script(shell)
                proc = subprocess.run([shell, "-n", script], capture_output=True, text=True, timeout=10)
                self.assertEqual((proc.returncode, proc.stderr), (0, ""))
                text = script.read_text()
                self.assertNotIn("internal-router", text)
                self.assertNotIn("@", text.replace('"$@"', ""), "unfilled template")

    def test_completions_need_one_known_shell(self):
        for args, message in [
            ((), "bash, zsh or fish"),
            (("",), "bash, zsh or fish"),
            (("power\x1bshell",), "bash, zsh or fish"),
            (("bash", "zsh"), "Use --completions on its own"),
            (("bash", "--json"), "Use --completions on its own"),
        ]:
            proc = subprocess.run([self.cli, "--completions", *args], cwd=self.root, env=self.env,
                                  capture_output=True, text=True, timeout=5)
            self.assertNotEqual(proc.returncode, 0, args)
            self.assertEqual(proc.stdout, "", args)
            self.assertIn(message, proc.stderr, args)
            self.assertNotIn("\x1b", proc.stderr)
        for before in ("--json", "--aws", "prompt"):
            proc = subprocess.run([self.cli, before, "--completions", "bash"], cwd=self.root, env=self.env,
                                  capture_output=True, text=True, timeout=5)
            self.assertIn("Use --completions on its own", proc.stderr, before)
        self.assertFalse(self.server.calls)

    def test_completions_need_no_home_or_settings(self):
        expected = self.run_cli("--completions", "bash")
        self.env = {"TOTEMCLI_BASE_URL": "invalid endpoint", "TOTEMCLI_AGENTS": "unavailable.json"}
        self.assertEqual(self.run_cli("--completions", "bash"), expected)
        self.assertFalse(self.server.calls)

    def test_completions_offer_values_where_they_apply(self):
        cases = {
            "totemcli do": {"doctor"},
            "totemcli --sess": {"--session", "--sessions"},
            "totemcli --json --sess": {"--session"},
            "totemcli --context ": {"lean", "balanced", "deep"},
            "totemcli --file add.rs --context b": {"balanced"},
            "totemcli --backup ": {"auto", "off"},
            "totemcli --agent ": {"auto", "solo"},
            "totemcli --recover ": {"status", "diff", "finish", "undo", "keep"},
            "totemcli --recover status ": set(),
            "totemcli --computer ": {"apps", "doctor", "mcp", "state"},
            "totemcli --computer mcp ": {"--app"},
            "totemcli --computer mcp --app Notes --": {"--allow-actions", "--allow-images"},
            "totemcli --computer apps ": set(),
            "totemcli --completions ": {"bash", "zsh", "fish"},
            "totemcli doctor --": {"--help"},
            "totemcli --sessions --": set(),
            # A flag name used as a value or prompt is not that flag.
            "totemcli --goal --context --bac": {"--backup"},
            "totemcli --model doctor --bac": {"--backup"},
            "totemcli --goal ": set(),
            "totemcli --session ": set(),
            "totemcli --json -- --": set(),
        }
        for shell in SHELLS:
            with self.subTest(shell=shell):
                script = self.script(shell)
                for line, found in zip(cases, self.offers(shell, script, *cases)):
                    self.assertEqual(found, cases[line], line)
                modes = {"doctor", "--capabilities", "--completions", "--computer", "--recover", "--sessions"}
                first, options, later = self.offers(
                    shell, script, "totemcli ", "totemcli --", "totemcli --json ")
                self.assertLessEqual(modes, first)
                self.assertLessEqual({"--file", "--help", "--recover"}, options)
                self.assertFalse(later & modes)

    def test_offered_options_match_the_real_parser(self):
        for shell in SHELLS:
            with self.subTest(shell=shell):
                script = self.script(shell)
                anywhere, first = self.offers(shell, script, "totemcli --json --", "totemcli --")
                self.assertLess(anywhere, first)
                for flag in sorted(first - anywhere):
                    # Hidden after another option, because the CLI refuses it there.
                    proc = subprocess.run([self.cli, "--json", flag], cwd=self.root, env=self.env,
                                          capture_output=True, text=True, timeout=5)
                    self.assertRegex(proc.stderr, f"Unknown option {flag}|Use {flag} on its own", flag)
                if shell == "fish":
                    continue  # Fish itself offers options after any dash, even as a value.
                flags = sorted(anywhere - {"--help", "--version"})
                following = self.offers(shell, script, *(f"totemcli {flag} --" for flag in flags))
                for flag, offered in zip(flags, following):
                    # The parser names the first unknown word. A flag that takes a
                    # value consumes it, so completion must not offer flags there.
                    proc = subprocess.run([self.cli, "--json", flag, "--zzz-a", "--zzz-b"], cwd=self.root,
                                          env=self.env, capture_output=True, text=True, timeout=5)
                    self.assertNotIn(flag, proc.stderr.replace("Use --pytest with", ""), flag)
                    self.assertEqual("Unknown option --zzz-a" in proc.stderr, bool(offered), flag)
        self.assertFalse(self.server.calls)

    def test_offered_values_are_accepted(self):
        self.env["HOME"] = str(self.root.parent)
        for shell in SHELLS:
            with self.subTest(shell=shell):
                script = self.script(shell)
                context, recover, shells, computer, agents = self.offers(
                    shell, script, "totemcli --context ", "totemcli --recover ", "totemcli --completions ",
                    "totemcli --computer ", "totemcli --agent ")
                for value in agents:
                    proc = subprocess.run([self.cli, "--agent", value, "hello"], cwd=self.root, env=self.env,
                                          capture_output=True, text=True, timeout=5)
                    self.assertNotIn("Unknown profile", proc.stderr, value)
                # On a Mac this would list the apps that are really open.
                for value in computer if sys.platform != "darwin" else ():
                    proc = subprocess.run([self.cli, "--computer", value], cwd=self.root, env=self.env,
                                          capture_output=True, text=True, timeout=5)
                    self.assertNotIn("Use --computer doctor", proc.stderr, value)
                for value in context:
                    proc = subprocess.run([self.cli, "--context", value, "--zzz"], cwd=self.root, env=self.env,
                                          capture_output=True, text=True, timeout=5)
                    self.assertIn("Unknown option --zzz", proc.stderr, value)
                for value in recover:
                    proc = subprocess.run([self.cli, "--recover", value], cwd=self.root, env=self.env,
                                          capture_output=True, text=True, timeout=5)
                    self.assertIn("No interrupted apply", proc.stdout + proc.stderr, value)
                for value in shells:
                    self.assertTrue(self.run_cli("--completions", value))

    def test_tab_key_completes_without_running_the_cli(self):
        (self.root / "my notes.py").touch()
        # Enter should be the only start.
        log = self.log
        cases = [
            ("totemcli --conte\tbal\t", ["--context", "balanced"]),
            ("totemcli --file my\t--edi\t", ["--file", "my notes.py", "--edit"]),
            ("totemcli --model cli:cl\t--js\t", ["--model", "cli:claude", "--json"]),
            ("totem --recover und\t", ["--recover", "undo"]),
            ("totem doc\t", ["doctor"]),
            # A redirect target is a file. The CLI does not see it.
            ("totemcli --json < my\t", ["--json"]),
            ("totemcli --goal my\t", ["--goal", "my"]),
        ]
        for shell in SHELLS:
            with self.subTest(shell=shell):
                script = self.script(shell)
                env = self.shell_env()
                home = Path(env["HOME"])
                env.update(INPUTRC="/dev/null", ZDOTDIR=str(home),
                           XDG_CONFIG_HOME=str(home / ".config"))
                # Install the script as the README describes.
                if shell == "bash":
                    (home / ".bashrc").write_text(f"PS1='ready> '\n. '{script}'\n")
                    args = ["bash", "--noprofile", "--rcfile", str(home / ".bashrc"), "-i"]
                elif shell == "zsh":
                    folder = home / ".zfunc"
                    folder.mkdir()
                    shutil.copy(script, folder / "_totemcli")
                    (home / ".zshrc").write_text(
                        f"PS1='ready> '\nfpath=('{folder}' $fpath)\nautoload -Uz compinit && compinit -u\n")
                    args = ["zsh", "-d", "-i"]
                else:
                    folder = home / ".config/fish/completions"
                    folder.mkdir(parents=True)
                    for name in ("totem", "totemcli"):
                        shutil.copy(script, folder / f"{name}.fish")
                    (folder.parent / "config.fish").write_text(
                        "function fish_prompt; echo -n 'ready> '; end\nset -g fish_greeting\n")
                    args = ["fish", "-i"]
                for typed, expected in cases:
                    if "--goal" in typed and shell == "bash" and subprocess.run(
                            ["bash", "-c", "((BASH_VERSINFO[0] < 4))"]).returncode == 0:
                        continue  # Bash 3.2 cannot turn file names off.
                    log.unlink(missing_ok=True)
                    screen = self.press(args, env, typed, log)
                    self.assertTrue(log.exists(), screen)
                    name, *rest = log.read_text().splitlines()
                    self.assertEqual((Path(name).name, rest), (typed.split()[0], [*expected, "end"]), screen)

    def press(self, args, env, typed, log):
        """Type into a real terminal, press Enter and return what it showed."""
        master, slave = pty.openpty()
        termios.tcsetwinsize(slave, (40, 100))
        # The first terminal a new session opens becomes its controlling one,
        # which interactive shells need for job control.
        proc = subprocess.Popen(
            ["/bin/sh", "-c", 'exec "$@" <>"$0" >&0 2>&1', os.ttyname(slave), *args],
            cwd=self.root, env=env, start_new_session=True,
        )
        screen = b""
        sent = False
        deadline = time.monotonic() + 20
        try:
            while time.monotonic() < deadline and proc.poll() is None:
                if select.select([master], [], [], 0.05)[0]:
                    screen += os.read(master, 8192)
                if not sent and b"ready> " in screen:
                    os.write(master, typed.encode() + b"\r")
                    sent = True
                if log.exists() and log.read_text().endswith("end\n"):
                    break
        finally:
            proc.kill()
            # macOS keeps the shell alive until its unread output is gone.
            os.close(slave)
            os.close(master)
            proc.wait(timeout=3)
        return screen.decode(errors="replace")
