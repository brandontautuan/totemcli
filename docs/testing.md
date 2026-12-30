# Test TotemCLI with and without routing

Use the same checkout for all runs. The local suite runs without a router, weights or provider credentials. It rehearses the comparison with a temporary fake Codex executable and a loopback HTTP server.

```sh
git rev-parse HEAD
cargo build --release --locked
cargo test --locked --all-targets
TC_BUILD=release python3 tests/terminal.py -v
python3 tests/latency.py -n 50 target/release/totemcli
```

For the slow-response and hard-stop checks, use `TC_BUILD=release TC_SLOW_TESTS=1 python3 tests/terminal.py -v` on macOS. This holds a local stream open until the waiting notice appears, then interrupts it mid-answer. A separate test kills only its own temporary CLI process after observing the first file replacement, recovers the group and reopens the session. If the OS schedules the signal after the entire apply, that test reports a skip. The regular tests also construct a partially written group so finish, undo, changed inputs and conflicts are deterministic.

The latency test measures startup, a saved session's `/status` command and a synthetic stream of 6,000 small events with and without session storage. It also creates a proposed edit to a 120 KiB file and verifies that `--resume --diff` returns an identical patch. Saving includes process startup, a loopback model response, validating the edit and writing the checkpoint. Resuming includes process startup, loading the checkpoint, checking the base and printing the diff. To compare two binaries, give the script both paths. It alternates the order and discards three warm-ups.

## Integration and compatibility checks

Run `python3 tests/client_configs.py` after a release build with Python 3.11+. It parses all eight snippet variants from the [config helper](../examples/client_config.py), starts each selected command from another directory and requests context or local help. The check also requires five invalid selections to exit with no configuration. Launching an entry directly does not test the editor itself.

Start with `make check`. The terminal suite exercises the [JSON, MCP, ACP and provider interfaces](integrations.md) through real subprocesses, loopback providers and temporary projects. Tests include old MCP clients, malformed requests, cancellation, out-of-scope file references, private guards, partial streams and disjoint changes in one file. A Node.js 24+ installation enables the native Node cases.

```sh
cargo build --locked --release
TC_BUILD=release python3 tests/terminal.py -k bridge -k json_ -k wire_ -k node_ -v
python3 tests/polyglot.py
python3 tests/validation_cases.py --cli target/release/totemcli
```

To include Docker, first choose an existing trusted image with `/usr/bin/timeout`, Python 3 and Node.js 24+. Set `TC_TEST_IMAGE` to its full local `sha256:` image ID for `TC_BUILD=release python3 tests/terminal.py -k container_check -v`. The fixture creates new files, verifies the failures, checks a proposed change with a loopback model, then confirms the corrected originals pass. The CLI receives a deliberately invalid remote Docker host to check that it stays local.

The optional [client test](../tests/clients.mjs) runs the MCP and ACP SDKs. Keep the SDK packages outside this checkout. The following commands require npm registry access and use a local fixture for model output.

```sh
scratch=$(mktemp -d)
cp tests/clients.mjs "$scratch/"
npm install --prefix "$scratch" --ignore-scripts --no-audit --no-fund --no-save \
  @modelcontextprotocol/client@2.3.0 @agentclientprotocol/sdk@2.16.1
node "$scratch/clients.mjs" "$PWD/target/release/totemcli"
python3 tests/hosts.py --host opencode
python3 tests/hosts.py --host gemini
python3 tests/hosts.py --host opencode --scripted
python3 tests/hosts.py --host gemini --scripted
```

The host checks run installed CLIs using empty temporary homes and isolated configuration. Without `--scripted`, OpenCode lists tools and Gemini CLI checks the connection. With `--scripted`, real clients dispatch the selected MCP calls under the direction of [scripted loopback responses](../tests/host_model.py). The fixture uses synthetic credentials, no paid model and only a disposable workspace. The relay records actual handshake, list, read and verification events independently of a model's answer. This tests tool dispatch and protocol compatibility. Use the live checks below for model decisions.

**Live opt-in.** The following tests use signed-in accounts and may consume quota or incur charges. Replace model IDs with versions supported by your account. The host runs use only the disposable fixture. No server is added to your normal configuration.

```sh
python3 tests/hosts.py --host codex --live --model "$CODEX_MODEL"
python3 tests/hosts.py --host claude --live --model "$CLAUDE_MODEL"
node "$scratch/clients.mjs" "$PWD/target/release/totemcli" --live "cli:claude:$CLAUDE_MODEL"
```

## Compare one-shot CLI overhead

Build the release binary first. The optional comparison accepts paths to local
executables. It never installs a CLI or needs a provider key. Run it on macOS
or Linux. Omit any optional binary to skip it.

```sh
python3 tests/harness.py -n 30 --pi /path/to/pi --pi-bolt /path/to/pi-bolt --dsh /path/to/dsh > /tmp/turns.jsonl
python3 tests/harness.py -n 100 --baseline /path/to/previous/totemcli > /tmp/revisions.jsonl
```

Use the native [Pi-Bolt](https://github.com/opensec-git/Pi-Bolt) binary and put
a supported Node version on PATH for [DeepSeek Harness](https://github.com/deepseek-ai/deepseek-harness).
An optional second path targets the [Pi coding agent](https://github.com/earendil-works/pi/tree/main/packages/coding-agent).
The current fixtures ran with Pi 1.12.0, Pi-Bolt 1.7.3, DSH 0.4.0-rc.1 and Node 24.22.3.
Pi runs in offline print mode without session storage. DSH runs its headless
profile with the title call and tools disabled. It still persists a session.
Each CLI gets a temporary home and an empty project. The runner rejects extra
requests, tool schemas, missing prompts, nonzero exits and changed replies.

Each trial starts a fresh process. The runner rotates launch order and skips
two warmups per stream size. Each JSON line gives cumulative milliseconds from
launch to receipt of the request body (`request_ms`), the first stdout bytes
(`first_ms`) and process exit (`wall_ms`). Group by client and event count.
Subtract request time from wall time per trial to isolate response handling
and shutdown. These loopback replays measure CLI overhead. Report live model
latency, correctness and file-edit workflows separately.

## Compare local workers

Use a local inference service already serving the specified model. The first script expects an Ollama-compatible server with Chat Completions, Responses and Messages. It checks a streamed answer and a repair with independent grading on each route. The second needs only Chat Completions. Prefer a dedicated loopback server with cloud features disabled and a preloaded model. These commands run actual inference.

```sh
python3 tests/local_http.py --model qwen3:4b-instruct --port 11434
python3 tests/local_workers.py --model qwen3:4b-instruct --port 11434 --suite both \
  --pi /path/to/pi --pi-bolt /path/to/pi-bolt --dsh /path/to/dsh
```

Use `--arms totem totem-solve` for a smaller comparison. The default runs seven workflows on each case. The original six tasks and six additional [validation cases](../tests/validation_cases.py) have separate suite labels. Clients use their own system instructions. A loopback relay forwards only messages and stream preference, pinning the upstream model, temperature 0, seed 43 and 2,048 output tokens. A server can ignore sampling arguments. The relay rejects tool schemas and never forwards the clients' authorization headers.

Compare one-response generation separately from verified repairs with up to two model calls. The direct arms receive the same request for a complete Python file. A single Python code fence can be stripped. The verified arms run Totem's `--solve` against the visible regression using HTTP, Pi or Pi-Bolt as the worker. Their time includes patch application to the disposable copy. Every answer must pass the same newly staged checks, including held-out cases. A model error, timeout or broken patch counts as a failure. The JSON lines distinguish failures caught by the verifier from failures that only show up on independent checks. Prompt bytes measure serialized message arrays before server tokenization. They are not token counts or prices.

### Compare an editor on the same local engine

On macOS the optional [Aider](https://aider.chat/docs/config/options.html) comparison edits `solution.py` in each disposable folder. It uses [whole-file editing](https://aider.chat/docs/more/edit-formats.html), the same local Chat Completions relay and a read-only `checks.py`. The relay allows up to two model calls. Git integration, automatic lint and tests, shell suggestions and analytics are disabled. The editor runs with writes restricted to its temporary home and network limited to the loopback relay. The independent grader runs after editing. This is an editor workflow with no built-in test feedback. Keep it separate from single-response generation and verified repair scores.

```sh
scratch=$(mktemp -d)
uv venv --python 3.12 "$scratch/editor"
uv pip install --python "$scratch/editor/bin/python" 'aider-chat==0.86.2'
export TIKTOKEN_CACHE_DIR="$scratch/tokenizers"
"$scratch/editor/bin/python" -c 'import tiktoken; [tiktoken.get_encoding(n) for n in ("cl100k_base", "o200k_base")]'
python3 tests/local_workers.py --model qwen3:4b-instruct --port 11434 --suite both \
  --arms totem-solve aider --aider "$scratch/editor/bin/aider"
```

### Run the adapted MBPP comparison

Use the [sanitized MBPP dataset](https://github.com/google-research/google-research/tree/f46ca8374b4cddef97ca4208ad986049d74d296a/mbpp) from Austin et al. The loader pins the file digest, keeps the public signature, replaces the body with a failing stub and shows the first assertion. It derives an extra `sys` import from the visible check when needed. All remaining assertions and the reference implementation stay out of prompts. This changes the original synthesis task. Results cannot be compared to leaderboard scores. Models may have seen this public dataset in training.

```sh
scratch=$(mktemp -d)
data="$scratch/mbpp.json"
python3 tests/mbpp.py --dataset "$data" --fetch --split validation
python3 tests/mbpp.py --dataset "$data" --split test
python3 tests/local_workers.py --model qwen3:4b-instruct --port 11434 \
  --suite mbpp --dataset "$data" --split test --baseline /path/to/previous/totemcli \
  --pi /path/to/pi --pi-bolt /path/to/pi-bolt --dsh /path/to/dsh \
  --arms totem baseline pi pi-bolt dsh totem-solve baseline-solve \
  > "$scratch/results.jsonl"
```

Run the controls first. Every stub must fail its visible test and every reference must pass the complete check. Only `--fetch` downloads the public dataset. Use `--split validation` (43 problems) when selecting settings. Freeze those settings before running `--split test` (257 problems). The seven workflows above produce 1,799 rows before summaries. For smaller runs use `--start 1 --stop 5`. The range is inclusive, uses position in the chosen split and preserves the rotation of clients across chunks.

Recompute scores from the individual rows. Pass multiple JSONL files to combine disjoint chunks. The [scorer](../tests/score.py) checks the expected arms, matching cases and rounds, duplicate records, control failures, inconsistent model IDs within an arm and malformed measurements. The paired time statistics only include tasks where both workflows passed.

```sh
python3 tests/score.py "$scratch/results.jsonl" --expected 257 \
  --arms totem baseline pi pi-bolt dsh totem-solve baseline-solve \
  --pair totem-solve baseline-solve --pair totem baseline --pair totem pi
```

### Challenge passing answers with extra inputs

The [EvalPlus MBPP+ v0.2.0 release](https://github.com/evalplus/mbppplus_release/releases/tag/v0.2.0) includes additional inputs. This optional, bounded comparison uses a subset of them. It cannot reproduce an official MBPP+ score. Use the same pinned sanitized MBPP test data as above.

```sh
extra="$scratch/MbppPlus.jsonl.gz"
controls="$scratch/extra-controls.jsonl"
curl --fail --location --proto '=https' \
  https://github.com/evalplus/mbppplus_release/releases/download/v0.2.0/MbppPlus.jsonl.gz \
  --output "$extra"
python3 tests/extra_inputs.py --dataset "$data" --extra-inputs "$extra" > "$controls"
```

Run this before scoring. Pass `--extra-inputs "$extra" "$controls"` to `tests/local_workers.py` with `--suite mbpp --split test`. Keep the same controls file across all arms and chunks. The scorer reports how many eligible tasks passed the standard checks and how many also passed the extra checks. The original score always uses the complete split.

The [preflight](../tests/extra_inputs.py) verifies the archive digest and matches task IDs, entry points and literal examples. It excludes special comparisons and complex input types, deduplicates extra arguments and takes the first 32 bounded examples in archive order, with a minimum of eight. The Google and EvalPlus implementations must agree in the verifier and the stub must fail. Exclusions have a reason in the controls file. Results use ordinary Python equality with a tolerance for floating-point values. The extra check runs in a fresh directory on an unchanged answer after the main check passes. No extra model calls are made. Agreement with a reference can still reward a shared mistake.

## Public regression replays and mixed-language repairs

The [comparison runner](../tests/polyglot.py) uses six original cases across JavaScript, TypeScript, Rust and Python by default. Use `--public-source DIR` instead to replay four real changes from [pretty-bytes](https://github.com/sindresorhus/pretty-bytes/commit/059c979e92cd24fa5836ef8eb8a07006700ab53a), [yocto-queue](https://github.com/sindresorhus/yocto-queue/commit/ee91589f82f7682902c848927a4d1f64558f2bcd), [p-map](https://github.com/sindresorhus/p-map/commit/1dc1d1f97512f69daabfcd917dc5802a5d79914e) and [p-timeout](https://github.com/sindresorhus/p-timeout/commit/d3892c6215a43b04c1ba1d976c37d73f9a94b648).

```sh
sources=$(mktemp -d)
python3 tests/polyglot.py --public-source "$sources" --fetch
python3 tests/polyglot.py --public-source "$sources"
python3 tests/patches.py --public-source "$sources"
```

The [patch replay](../tests/patches.py) generates a real `git diff` for each of the six mixed-language reference edits and four public fixes. It verifies the patch with `--json --preview`, checks the project did not change, applies the returned diff to the disposable copy and compares the result byte-for-byte to the reference. It then reruns the checks. This measures patch compatibility without calling a model.

Only `--fetch` downloads missing public source files. [Pinned commits and SHA-256 digests](../tests/public_history.py) identify both versions. Each implementation is staged byte-for-byte as `index.mjs` so it needs no package metadata. These are single-module replays using original, independent regression tests. They exclude upstream project setup and the full upstream test suites. A model may have seen public code in training. The worker receives the pre-change source and visible check. The fixed source is a grading control only.

**The next commands are billable.** Each run alternates or rotates the order of the workflows. Run a single `--case` first to verify setup. Normal invocations without `--live` only validate the positive and negative controls for `polyglot.py`.

```sh
python3 tests/polyglot.py --live --codex-model "$CODEX_MODEL" --claude-model "$CLAUDE_MODEL"
python3 tests/polyglot.py --live --public-source "$sources" \
  --codex-model "$CODEX_MODEL" --claude-model "$CLAUDE_MODEL"
python3 tests/compare.py --live --model "$CODEX_MODEL" --baseline /path/to/previous/totemcli
```

Each live mixed-language run starts 24 client tasks. Each public-history run starts 16. Totem supplies the selected sources, verifies the baseline and candidate and returns a diff. The benchmark applies this diff only to the disposable project. Direct Codex uses a workspace-write sandbox. Direct Claude gets Read, Edit and Write. They inspect and edit the named files themselves. The test runner checks scope and copies just the implementations to a fresh directory for grading against the same visible and held-out tests. Timing ends before that grading step. Different workflow budgets, startup costs and upstream latencies limit generalization. Report pass rates, elapsed times, attempt counts and failures separately.

Append `--inline-context` to either `polyglot.py` run to also give the direct clients the source files, visible test and fact that the test failed in their initial prompt. This helps separate the effect of selecting files up front from other differences in the workflows. Native clients may still need to read files before editing them. Keep this run separate from the default.

The paired `--baseline` mode runs 12 client tasks on the original six Python repairs and grades both revisions with the current CLI. It requires a distinct executable and an explicit model. This comparison keeps the worker and repair workflow fixed.

## Multi-provider routing

```sh
cargo build --locked
TC_BUILD=debug python3 tests/terminal.py -v -k pool -k test_auto_
```

The pool suite launches independent loopback servers with the same model ID and separate synthetic keys. It covers parallel workers, API and CLI routing, rate limits, account isolation, cost and latency ranking, context estimates, transcript separation, saved selections and an edit through `/apply`. On macOS add `TC_TEST_KEYSTORE=1` to include a disposable Keychain with two saved credentials.

The Auto cases check both router HTTP formats, local continuations, returning to a previous topic, a builder and reviewer across 120 follow-ups, quota and context handoffs, and recovery after restart. They inspect the actual requests sent to each fixture. The fixtures exercise the router protocol without loading model weights. Use `/route keep going` and `/context` in a live Auto session to compare the choice and available room before the next turn.

Regression cases cover negated requests, review failover with a third worker, an explicit pool backup, escaped file contents and one-call limits. The MCP fixture compares the backup’s actual input before and after approval. The native verifier tests also change the selected guard after applying a patch and require a new check before reporting a pass.

To test a personal model's routing decisions, use a fresh session with the Rust and Python profiles, no named pool and no external router. Select `/agent auto`. Preview `/route How would you handle an empty input?` before any work, after a Python debugging question and after a Rust compiler question. Check for an abstention on the first preview, then `@python` and `@rust`. Repeat in reverse order. A new question with an explicit language should still change specialists. Live previews can incur usage and replies can vary.

For a manual test with no API calls, start a fresh terminal session with Codex and Claude Code installed and no external router configured. Add `/connect codex @builder` and `/connect claude @review`. Decline saving both. `/route implement pagination` should choose `@builder` and `/route review this diff` should choose `@review`. Use `/pool list` to inspect the two entries. Exit with Ctrl+C twice. Sending an actual task instead of a route preview can incur usage.

## Connections, delegation and cancellation

For Auto routing, run `TC_BUILD=release python3 tests/terminal.py -v -k test_auto_` after a release build. The feedback tests compare the preview with the worker that actually receives the request at several remaining token counts. They also check that the router and backup receive no reviewer text or topic labels.

```sh
TC_BUILD=debug python3 tests/terminal.py -v -k connect -k summon -k ctrl_c -k slash -k mcp
```

The default suite uses local HTTP fixtures and temporary Codex and Claude executables. It checks the hidden paste prompt, rejected credentials, manual model selection, key isolation, two concurrent requests, partial failure, cancellation, draft preservation, and one-shot editing and repair. The HTTP concurrency test synchronizes the first two requests with a barrier so sequential calls cannot pass.

The slash-menu tests press `/` without Enter, scroll through the commands, filter and complete a command and check a fresh prompt. The MCP tests use temporary personal configuration files, a local Python server and loopback HTTP. They check that discovery starts nothing, disabled tools stay hidden, redirects are rejected and cancellations cannot replay a call. They also check the tool picker, Codex app-server protocol, CLI and streaming model approvals and isolation from backups and checkpoints. These tests use synthetic accounts and do not verify third-party OAuth sessions.

For a manual check with a trusted test server, type `/` and select `/mcp`, choose the server and check the destination. Use `/tools` to select a read-only tool. Decline the first request and verify the server received no call. Approve the second one, then run `/mcp off` and confirm that `/tools` asks you to reconnect.

On macOS, add `TC_TEST_KEYSTORE=1` to include a disposable login keychain under a temporary home directory. This checks save, relaunch, endpoint overrides and removal with a synthetic key. The optional test also works on Linux with an unlocked Secret Service and `/usr/bin/secret-tool`, where it creates and removes a temporary entry for a unique loopback URL.

## Desktop and image checks

`python3 tests/desktop.py` is an optional macOS test for the debug build. Set `TC_BUILD=release` for the optimized binary. It compiles a disposable window with Swift and binds to its PID. A loopback worker and simulated Codex and Claude executables propose actions against that window. The test needs Accessibility and checks screenshots only if Screen Recording is already available. It covers scope, secure fields, stale snapshots, manual approval, single-use actions and blocking automatic handoff of desktop data. Normal CI tests the read-only MCP boundary without touching any real window.

The desktop test submits normal chat prompts and direct desktop tasks through each adapter. It checks tool selection, approval for inferred targets, an automatic search, an approved click and a fresh observation. Negative cases cover refusal, a changed window during approval, a repeated ineffective click, interrupted inference and a quota error. The model replies are fixtures. These checks exercise macOS controls and the task loop without evaluating a live model’s decisions.

For a vision adapter, paste a synthetic image with Ctrl+V. Confirm its label, clear it with Esc twice, paste again and submit a question. Use only synthetic images with live providers. A successful transport test alone does not establish the chosen model’s vision capabilities.

On macOS, type a draft, press Ctrl+S and cancel with Esc. Check that the draft survives. Press Ctrl+S again, select part of a disposable test window and verify that one image label appears at the cursor. Backspace should remove just that label. Never point the selector at personal material during a test. The automated capture fixture uses a private temporary file and leaves the system clipboard untouched.

Launch in a 99×41 terminal and expand to 487×98. Confirm the prompt stays near the bottom and the mark stays centered. Leave it idle for 30 seconds. Look for a spin, flip, wobble, orbit, bounce and scatter in the first cycle, each returning to the original pose. Type mid-spin, shrink the terminal and verify the draft is intact. Clear it with Esc twice. Type `?` or `@` and check that the guide appears above the draft. Submit a task to a slow local fixture. The logo and lettering should break into particles for under half a second. Repeat in a fresh session with a fast stream. The first token should clear any remaining particles and stay visible. Check Ctrl+C and resizing during the burst, then send a second message. The effect should only run on the welcome screen. Repeat with `TOTEMCLI_MOTION=off` to verify the still logo.

## Repair acceptance checks

Test the same faulty change with a weak visible check and a stronger private guard. Add an inherited test case next to a passing assertion, then verify that both the visible and guard paths reject the fault. Compare two different passing patches in both orders and with a delayed response. Require empty script stdout on disagreement, a manual `/pick` in an interactive session, and no write before `/apply`.

For a long run, introduce a formatting rule midway, advance beyond the configured history budget, resume the session and inspect the next repair. Change the rule with `/replace` and verify that the old text disappears. Force a rate limit using a loopback service. Check that the backup sees the rule and current task without the intervening chat or guard data.

## Live multi-module repair without a router

Use `python3 tests/project.py --live` on macOS or [Linux with bubblewrap](integrations.md#native-checks-on-linux) with a signed-in Codex CLI. This can incur up to two worker requests. It creates a disposable Rust project and asks for changes in the parser and formatter. The timer covers the failing baseline, worker attempts and verification. The runner then checks that the project is untouched, applies the reviewed patch to the fixture and grades boundary cases and 10,003 round trips in the isolated verifier. The worker never receives the held-out checks. No Cargo build script runs.

## Check project workflows

Use the [terminal suite](../tests/terminal.py) to exercise planning, import tracing, coordinated file creation, stale reviews, goals across restarts, missing dependencies and isolated comparison checks. The pytest case requires an installed pytest command and a matching Python installation. It skips if pytest is absent. The Cargo case uses a disposable package with an integration test and an empty Cargo home.

For an independent comparison, keep prompts, initial files, model ID, visible checks and hidden grading identical. Record each change to the invocation. Use an empty directory per trial and a different directory for the independent grader. Before calling a worker, confirm that the check fails for the intended reason. Keep missing-dependency results separate from failed assertions.

| Workflow | Invocation or measurement |
| --- | --- |
| Trace imports | Add `--trace` to the question with the same starting file. Require the exact answer and zero file changes. |
| Guided feature | Keep helper modules under `--with`. Select the document with `--add README.md` and the new module with `--create threshold.py`. Check all review paths and grade the combined diff. |
| Whole project | Start again from the broken files. Combine the requirements, use `--project --test checks.py` and add any document and new paths. Report this separately from guided stages. |
| Continuity | Send 100 messages. After every 25, inspect a fixture worker's repair input for the first goal and latest instruction. Kill the temporary CLI after a proposal and confirm that resume makes zero new requests. |
| Routing | Record abstention separately from worker quality. Compare the default with an explicit `--fallback-solo` run and count fallback requests separately. |
| AWS startup | Time the prompt, first route including connection, and warm route separately. The offline connector fixture checks that Solo never starts the tunnel. |

Use `--guard` to reject weak candidates during development. Keep independent evaluation cases out of all worker and guard inputs. An unsupported worker model or a failed workflow makes the comparison command exit unsuccessfully.

## Decide when to use two workers

Use `python3 tests/compare.py --live --delegation --case median` for one case or omit `--case median` to run all six. This uses the same Codex model for solo, a pinned Python specialist, a Python and review pair, and a race between those profiles. It skips the external router and direct native baseline. The same 90-second limit applies per workflow. Each candidate can try twice, so budget up to 12 worker requests per case or 72 for all six.

The summaries include worker attempts and held-out regressions. Attempts count launches, including losing racers. They do not measure billed tokens. Compare passing runs and latency alongside the extra attempts. The automated terminal fixture rehearses the four paths offline with a fake adapter.

## Live router evaluation

**Live runs may incur charges.** Use a running, authorized router. Set `TOTEMCLI_ROUTER_URL` to its origin or supported API path in the current shell. For a private service, run the commands inside the existing tunnel. Supply any required `TOTEMCLI_ROUTER_KEY` via a secret manager. Keep account details and credentials out of logs and source control.

```sh
python3 tests/compare.py --live --routing-only
```

This scores 12 specialist decisions from [the fixture set](../eval/router-cases.jsonl) without invoking Codex. Six cases repeat with the candidate order reversed. Correct abstentions and equivalent reviewers count toward accuracy. `stable_pairs` counts identical decisions across orders, so two valid interchangeable reviewers can score correctly while differing on stability. Selection errors count as failures. The four orchestrator rows are outside the CLI's single-specialist contract.

## Live coding comparison

Use macOS or [Linux with bubblewrap](integrations.md#native-checks-on-linux), a signed-in Codex CLI, Git, Python 3 and the same router endpoint. Start with one synthetic task. If the connection and results look right, run the full six-task set separately. The full run includes the smoke task.

```sh
python3 tests/compare.py --live --router --case median
python3 tests/compare.py --live --router
```

For exact model control, append `--model MODEL_ID` to pin the same Codex worker in every path. Otherwise all paths use the installed CLI's default. The comparison clears personal profiles and worker endpoint overrides, and only passes router settings to the routed run.

| Output label | What runs |
| --- | --- |
| `routed` | TotemCLI `--solve` with `@auto`, one external decision and one selected specialist |
| `totemcli` | TotemCLI `--solve` with one direct Codex worker |
| `codex` | Direct `codex exec` with workspace tools in a fresh temporary project |

Each task starts with the same failing source and visible checks. TotemCLI gives the worker the file, tests and baseline failure, verifies its proposal and permits one retry. The runner applies a passing patch to the disposable project. Direct Codex can inspect, edit and test with its own tools. All paths use low reasoning effort. The order rotates across cases and rounds. The first run uses the router, and a missing routing decision stops the comparison. A valid abstention counts as an unsolved task.

The full comparison runs 18 workflows, including six routing decisions. A worker can make multiple requests. Adding `--rounds 3` triples the workload. To use just the two controls, omit `--router`. Router flags require an explicit router URL, so a missing connection cannot silently turn into personal-model routing.

## Reading the results

The runner emits one JSON object per result followed by summaries. Keep generated logs outside the repo. Record the commit, worker model, router model and version, hardware, run order and whether the model was warm.

- Compare passed tasks first. A fresh grader runs both visible and held-out assertions outside the timed interval. The worker never receives the held-out checks.
- Compare `median_pass_seconds` alongside overall `median_seconds`, failures and retries. A quick failure can lower the overall median. Execution has a 90-second timeout per worker workflow. Final grading is separate.
- Inspect `selected`, `route_ms` and `attempts` on routed repairs. Routing time includes the local HTTP request and decision parsing. It is already part of end-to-end time. All six coding tasks are Python repairs, so `matched_role` reports whether the Python profile was chosen. Use the separate routing set for more varied assignments.
- Compare routed and solo TotemCLI to see the effect of selection and specialist instructions. Compare either to direct Codex as a workflow test. The harnesses use different tools and context. A small sample cannot establish general superiority or cost savings.
