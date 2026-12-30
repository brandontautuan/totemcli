# Connect TotemCLI to your tools

These interfaces require TotemCLI 0.6.0 or later. For an [installed release](../README.md#quick-start), set `TC="$(command -v totemcli)"`. To use a source checkout, build with `cargo build --locked --release` and set `TC="$PWD/target/release/totemcli"`. The examples below default to the source build. Run `"$TC" --capabilities` to inspect available executables and compiled features. It does not test logins, optional runtimes, or server access.

| If you want to… | Use | What reaches a model |
| --- | --- | --- |
| Validate a patch from your own program | `--json --preview` | Nothing |
| Run the selected checks | `--json --check` | Nothing |
| Ask for a repair from shell or CI | `--json --model ID --solve` | The task, selected files and visible checks |
| Let another coding client use Totem's verifier | `--mcp` | The host chooses what it shares with its model |
| Connect an editor to a Totem worker | `--acp --model ID` | The task, selected context and recent chat for questions |

**These interfaces leave your workspace unchanged.** A successful preview is a diff for you to review. The normal interactive terminal has its own [write settings](../README.md#choose-when-to-write). Only use trusted runtimes and check files. Verification executes code in a temporary copy.

## Try it without an account

The following example requires Python 3 with the macOS or [Linux](#native-checks-on-linux) verifier, or the [optional container](#use-a-local-container). Use the installed command or set `TC` to the absolute path of your build. The new directory contains only this example.

```sh
TC="${TC:-$(command -v totemcli)}"
(
  set -eu
  example=$(mktemp -d)
  trap 'rm -rf "$example"' EXIT
  cd "$example"
  printf 'def add(x, y):\n    return x - y\n' > maths.py
  printf 'from maths import add\nassert add(2, 3) == 5\n' > checks.py
  printf 'from maths import add\nassert add(-1, 4) == 3\n' > extra.py
  printf '%s\n' '{"edits":[{"file":1,"before":"x - y","after":"x + y"}]}' |
    "$TC" --json --preview --file maths.py --test checks.py --guard extra.py
  cat maths.py
)
```

Expect `"status":"passed"`, `"verified":true` and `"applied":false`. The diff proposes addition. The file printed by `cat` still subtracts.

Each edit uses the 1-based file number in the selection. All targets must match exactly once in the **original** text. Up to 64 replacements can share a proposal, including several in one file. The order does not matter. An overlap or a replacement that depends on an earlier edit rejects the proposal. Empty or explicitly created files use one empty `before` and the complete new file in `after`.

### Check an existing Git diff

Use the **original** working tree. If another agent generated a patch against this version, pipe the patch directly into preview. For a project with `maths.py` and `checks.py`, try the following.

```sh
"$TC" --json --preview --file maths.py --test checks.py < proposed.patch
```

Use `--add PATH` to include more source files and `--create PATH` for a new file. Preview accepts UTF-8 text patches with `--- a/path` and `+++ b/path` headers, optional Git metadata and up to 64 hunks in total. New files require `--- /dev/null`. Each path must exactly match your selection. A patch cannot select additional files. Context, deleted lines and both hunk positions must match. There is no offset search. Mode changes, renames, deletions, quoted paths, binary patches and email wrappers are unsupported. The returned diff can combine hunks or normalize new lines to an existing file's CRLF style. Review that diff before applying it.

## JSON for scripts

```sh
"$TC" --json --check --file maths.py --test checks.py
"$TC" --json --model codex --file maths.py "Explain the failure"
"$TC" --json --model cli:claude --file maths.py --edit "Document the arguments"
"$TC" --json --model codex --file maths.py --test checks.py --solve "Fix addition"
```

Each command takes one operation. Pass a task as arguments or pipe UTF-8 text of up to 32,000 bytes to stdin. Preview accepts an edits object or a Git diff on stdin up to 2 MiB. Use `--add PATH` for additional sources, `--with PATH` for supporting test files and `--guard PATH` for local checks. Guard contents and runtime output stay out of the prompt. A guard failure can block a repair. A guard must be a separate file from all public inputs.

Read the exit code and one JSON line from stdout. Usage errors, incompatible flags and interruptions can exit early without a result. Keep stderr local. It may contain paths or test diagnostics.

| Field | Meaning |
| --- | --- |
| `version`, `operation` | Schema 1 and one of `ask`, `check`, `preview`, `edit`, `solve` |
| `ok`, `applied` | Whether the request succeeded. `applied` is always false |
| `status` | `answered`, `untested`, `passed`, `failed` or `error` |
| `verified` | The selected checks ran successfully on the returned proposal or on the original for `check` |
| `answer` or `diff` | Available for a completed question or successful proposal |
| `attempts`, `baselinePassed` | For generated edits. A null baseline means no checks. A true baseline means the checks already passed |
| `stage` | `setup` or `execution` for a request error. This channel omits diagnostic bodies |

`--solve` requires a failing visible check and allows at most two generation attempts. `--json --edit` tests the candidate when checks are attached. `--preview` checks the supplied change without first requiring a failing baseline. An untested change may still return `ok: true`. For an automated quality gate require `verified: true` and review the diff separately. No routing, backup, session, tool or agent flags are needed.

If a provider explicitly stops a repair at its output limit, Totem discards the fragment. A verified repair can use its remaining attempt to ask for a shorter answer. A refusal or an interrupted stream does not count as a completed proposal. A failing candidate can get feedback from a visible assertion. For a simple Python function with a reproduced regression, Totem can also retry a visible test that exceeds its 30-second deadline. This exception excludes pytest, baseline timeouts and private guard timeouts. Guard failures stop the repair without a new model request.

## Workers and HTTP providers

Native workers keep their own accounts. Verify the executable and its login before selecting it. These commands can use your provider quota.

```sh
"$TC" --model codex "Summarize this question"
"$TC" --model cli:claude:sonnet "Explain this algorithm"
"$TC" --model cli:pi "Check this assumption"
"$TC" --model cli:pi-bolt:provider/model "Explain the example"
```

[Pi](https://github.com/earendil-works/pi/tree/main/packages/coding-agent) and [Pi-Bolt](https://github.com/opensec-git/Pi-Bolt) run in text print mode, with tools, context files, MCP, extensions and session persistence disabled. Use a version with the corresponding flags. Pi-Bolt can also be installed as `pi`. Use `cli:pi` for the executable named `pi` and `cli:pi-bolt` for `pi-bolt`. They are opt-in and excluded from the normal Codex and Claude automatic backup pair. Configure access in the native client. Totem removes unrelated credentials including the OpenAI and Anthropic environment variables from these two children. Their own model providers can still require network access.

For HTTP, set `TOTEMCLI_BASE_URL` to the trusted API root, including its version segment. Set `TOTEMCLI_API_KEY` through your secret manager if needed. Use HTTPS outside loopback. The model prefix chooses the wire format on that exact root. There is no path probing. A model ID can contain other colons. Use `chat-completions:` to escape an ID beginning with a reserved prefix.

| `--model` value | POST path | Authentication with a supplied key |
| --- | --- | --- |
| `ID` or `chat-completions:ID` | `/chat/completions` | Bearer |
| `responses:ID` | `/responses` | Bearer. Requests specify `store: false` |
| `messages:ID` | `/messages` | `x-api-key` and `anthropic-version: 2023-06-01` |

```sh
export TOTEMCLI_BASE_URL=http://127.0.0.1:11434/v1
"$TC" --model qwen3:4b-instruct "Reply READY"
"$TC" --model responses:qwen3:4b-instruct "Reply READY"
"$TC" --model messages:qwen3:4b-instruct "Reply READY"
```

The example assumes an existing local model and a server supporting all three routes. See [Ollama's OpenAI API](https://docs.ollama.com/api/openai-compatibility) and [Anthropic API](https://docs.ollama.com/api/anthropic-compatibility). The adapters cover plain assistant text, image inputs for capable HTTP models, and streamed responses. Totem expects a completed response and excludes hidden reasoning from the answer. There is no automatic replay as another protocol. Provider-hosted tools, server-side conversations and arbitrary third-party extensions are outside this interface.

## Generate a client config

The [config helper](../examples/client_config.py) prints a scoped snippet after confirming the CLI can open the selected files and answer over stdio. Use a trusted build. Run the first two assignments in this checkout and then move to the project you want to share.

```sh
TC="${TC:-$PWD/target/release/totemcli}"
helper="$PWD/examples/client_config.py"
cd /path/to/project
python3 "$helper" codex --cli "$TC" --file maths.py --test checks.py --guard extra.py
python3 "$helper" zed-acp --cli "$TC" --model codex --file maths.py --test checks.py
```

| Argument | Printed format |
| --- | --- |
| `codex` | [Codex TOML](https://developers.openai.com/codex/mcp/) |
| `claude`, `gemini`, `mcp` | `mcpServers` JSON for [Claude Code](https://code.claude.com/docs/en/mcp), [Gemini CLI](https://geminicli.com/docs/tools/mcp-server/) and compatible hosts |
| `opencode` | [OpenCode](https://opencode.ai/docs/mcp-servers/) local command array |
| `vscode` | [VS Code](https://code.visualstudio.com/docs/agents/reference/mcp-configuration) `servers` entry for `.vscode/mcp.json` |
| `zed` / `zed-acp` | Zed [context server](https://zed.dev/docs/ai/mcp) or [external agent](https://zed.dev/docs/ai/external-agents) |

Review and merge just the new entry in your trusted project settings. Keep the snippet private. It contains absolute local paths, including names of selected guard files, and pins the server to this project even if the host launches elsewhere. Use `--add` for another source or `--with` for a test helper. The launcher requires `/usr/bin/env -C` on macOS or Linux. The helper prints to stdout without editing settings. It checks a local tool list or an ACP session. It never starts the editor, verifies a login, executes tests or calls a model. Editor support and permissions vary. An ACP editor must support sessions without external MCP servers.

## MCP server

Launch this command from the selected workspace. The existing `/mcp` command connects **to** another server. The new `--mcp` flag **serves** three tools to a host.

```json
{
  "mcpServers": {
    "totem": {
      "command": "/absolute/path/to/totemcli",
      "args": ["--mcp", "--file", "maths.py", "--test", "checks.py", "--guard", "extra.py"]
    }
  }
}
```

This is the `mcpServers` form. For [Codex](https://developers.openai.com/codex/mcp/), use the equivalent settings in your own trusted configuration. Replace both absolute paths.

```toml
[mcp_servers.totem]
command = "/absolute/path/to/totemcli"
cwd = "/absolute/path/to/project"
args = ["--mcp", "--file", "maths.py", "--test", "checks.py"]
```

[OpenCode](https://opencode.ai/docs/mcp-servers/) takes `{"mcp":{"totem":{"type":"local","command":["/absolute/path/to/totemcli","--mcp","--file","maths.py","--test","checks.py"]}}}`. Confirm the launch directory in your client. Avoid registering project-specific scope globally across unrelated repositories.

- `totem_context` returns numbered implementation files and the visible checks, including helpers. Pass `{}`.
- `totem_check` runs the original checks. It appears only when a check is selected. Pass `{}`.
- `totem_preview` accepts the same edits array as JSON preview. It returns the unified diff and a verdict. A failed check sets `isError`. Treat that result as a rejection.

The host receives JSON as text plus [structured content](https://modelcontextprotocol.io/specification/2025-11-25/server/tools) on protocol versions 2025-06-18 and 2025-11-25. Older supported versions receive text. No model is required by the server. A client cannot choose extra paths, apply changes or supply shell commands. Restart after a selected input changes. A running host may retain earlier responses.

## ACP editor sessions

Configure the editor's stdio agent with this command, from the project directory.

```sh
"$TC" --acp --model codex --file maths.py --test checks.py --guard extra.py
```

The [ACP v1](https://agentclientprotocol.com/protocol/v1/prompt-turn) client initializes, creates a session with an absolute `cwd` and an empty `mcpServers` list, then sends prompts. With selected files, the directory must resolve to the launch directory. Up to 32 sessions share the frozen file selection. Each has separate in-memory history of at most six turns and 64,000 bytes. Requests run one at a time. `session/cancel` cancels a pending prompt and `session/close` drops its history.

Use text or [resource links](https://agentclientprotocol.com/protocol/v1/content) to the already selected source, visible checks or helpers. Links outside that scope are rejected without opening their targets. Images, audio, embedded files, terminal access, client filesystem access, extra roots and saved editor sessions are unsupported.

| Prompt | Result |
| --- | --- |
| `/help` | Local command list |
| `/check` | Local verdict for the original files |
| `/edit TASK` | Proposed diff, checked when a test is selected |
| `/solve TASK` | Diff only after reproducing a regression and passing checks |
| Question | Answer about the current selection and recent conversation |

The worker returns its full answer before the bridge emits text chunks. Edit commands use the explicit task and selected files. Include important requirements directly in the edit command. There is no remote apply operation.

## JavaScript and TypeScript

Use Node.js 24 or newer and import `test` from `node:test`. Pick an entry such as `src/price.test.ts` and use explicit relative extensions where possible.

```sh
"$TC" --json --check --test src/price.test.ts --file src/price.ts --with src/scale.ts
"$TC" --json --project --test src/price.test.ts --check
```

The static scanner follows simple relative imports, re-exports, literal `import()` and literal `require()`. It can miss dependencies. Review the plan and supply any missing files. Tracing covers JS, MJS, CJS, TS, MTS, CTS, JSX and TSX. The runner uses [Node's test API](https://nodejs.org/docs/latest-v24.x/api/test.html) and [erasable TypeScript](https://nodejs.org/docs/latest-v24.x/api/typescript.html). It requires a completed test and ignores skip-only suites as evidence. JSX and TSX can be traced and edited but need a separate transform to execute. No package installation, tsconfig processing, type checking, Jest, Vitest or custom loader runs here.

## Native checks on Linux

Install [bubblewrap](https://github.com/containers/bubblewrap) from your distribution, for example with `sudo apt install bubblewrap`. Then run `totemcli doctor` to confirm that this host can start a sandbox. Native checks cover Python, unittest, pytest, `node:test`, Rust test roots and offline Cargo packages. Rust checks also need a C compiler at `/usr/bin/cc`.

Ubuntu 24.04 and newer can refuse the user namespaces that bubblewrap needs. If `doctor` reports this, enable the AppArmor profile that Ubuntu ships for it.

```sh
sudo apt install apparmor-profiles
sudo ln -s /usr/share/apparmor/extra-profiles/bwrap-userns-restrict /etc/apparmor.d/
sudo apparmor_parser -r /etc/apparmor.d/bwrap-userns-restrict
```

Checked code sees a read-only copy of the selected files, `/usr` and the selected runtime. It gets no home directory, host network, `/proc` or new processes. A missing file or a refused connection can therefore mean that the sandbox blocked it. Rust sources that use `exec` are refused because such a program could print its own passing result. If bubblewrap is missing or cannot start, the check fails. There is no unrestricted fallback.

## Use a local container

On macOS and Linux, point `TOTEMCLI_VERIFY_IMAGE` to a trusted local Linux Docker image by its full `sha256:` image ID. Use a local Docker socket. The image needs `/usr/bin/timeout` and the selected `python3` or `node` (24+) runtime. The example assumes the image is already present.

```sh
image=$(docker image inspect node:24-bookworm --format '{{.Id}}') || exit 1
TOTEMCLI_VERIFY_IMAGE="$image" "$TC" --json --check --file maths.py --test checks.py
```

This opt-in verifier supports standalone Python checks, unittest and `node:test`. It starts with no network, a read-only filesystem, a non-root UID, bounded resources and a read-only mount of the selected temporary copy. It never pulls images or mounts the working tree. The host must trust Docker, its local daemon and the image. The container path does not cover pytest or Rust. If the requested verifier is unavailable, the check fails. There is no unrestricted fallback.

## Compare saved proposals

Use a named session when requesting competing proposals. If two workers produce different valid diffs, the run leaves them available for review. For example, with two existing [profiles](../README.md#personal-profiles), supply their IDs to `--team`.

```sh
"$TC" --session compare1 --file maths.py --test checks.py --team first,second --solve "Fix addition"
"$TC" --resume compare1 --candidates
"$TC" --resume compare1 --pick first > first.patch
```

Divergent results deliberately exit without choosing a winner. `--candidates` returns rows with `agentId`, `verified`, `stale` and `diff`. `--pick` exports a current diff without selecting it for automatic application. In a terminal, `/pick` lists choices, `/pick NAME` selects a proposal and `/apply` writes it after checking the original inputs. Private checkpoints are local plaintext. They can contain source, tests and guards. Keep them private and use this build to resume saved alternatives.

See [the testing guide](testing.md#integration-and-compatibility-checks) to reproduce client and provider checks.
